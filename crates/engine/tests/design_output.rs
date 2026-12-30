//! Exercise actual design artifacts through a separately negotiated operation.
use anyhow::Result;
use labelize_printer_core::{
    design::{Background, DesignDocument, DesignObject, HorizontalAlign, ObjectKind},
    document::DocumentKind,
    engine::{protocol::*, Client},
    AppPaths, OutputFormat, RenderMode, Settings,
};
use std::{fs, path::Path};

fn design(layer: &str) -> DesignDocument {
    let mut code = DesignObject::new(ObjectKind::Code128);
    code.x = 5.;
    code.y = 3.;
    code.width = 35.;
    code.height = 16.;
    code.text = "ABC123".into();
    code.style.horizontal = HorizontalAlign::Center;
    code.style.background = Background::White;
    code.style.human_readable = false;
    code.style.visible = layer != "hidden";
    let mut mark = DesignObject::new(ObjectKind::Rectangle);
    mark.x = match layer {
        "clear" => 41.,
        "gone" | "hidden" => 5.,
        _ => 14.,
    };
    mark.y = 3.;
    mark.width = if matches!(layer, "gone" | "hidden") {
        35.
    } else {
        15.
    };
    mark.height = 16.;
    mark.style.filled = true;
    let objects = if layer == "behind" {
        vec![mark, code]
    } else {
        vec![code, mark]
    };
    DesignDocument {
        version: 3,
        width_mm: 100.,
        height_mm: 40.,
        objects,
        ..Default::default()
    }
}

fn request(root: &Path, format: OutputFormat, mode: RenderMode) -> JobRequestV2 {
    JobRequestV2 {
        kind: DocumentKind::Design,
        directory: root.join("out"),
        input: root.join("input"),
        output: if format == OutputFormat::Pdf && mode == RenderMode::Vector {
            JobOutput::VectorPdf
        } else {
            JobOutput::Render
        },
        expected_report_id: None,
        settings: Settings {
            format,
            render_mode: mode,
            width_mm: 60.,
            height_mm: 40.,
            output_dir: root.join("target"),
            job_policy: JobPolicy {
                paper: PaperMode::Fixed,
                clock_unix_ms: Some(0),
                declared_copies: false,
            },
            antialias: false,
            ..Default::default()
        },
    }
}

#[test]
fn each_direct_output_keeps_its_original_object_and_requires_the_reviewed_report() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let engine = Client::new(&AppPaths::new(temp.path().join("app"))?)?;
    let mut zpl = vec![];
    for (format, mode) in [
        (OutputFormat::Png, RenderMode::Raster),
        (OutputFormat::Png, RenderMode::Vector),
        (OutputFormat::Pdf, RenderMode::Raster),
        (OutputFormat::Pdf, RenderMode::Vector),
        (OutputFormat::Zpl, RenderMode::Raster),
    ] {
        for layer in ["clear", "behind", "cover", "gone", "hidden"] {
            let d = tempfile::tempdir_in(temp.path())?;
            let mut req = request(d.path(), format, mode);
            let input = serde_json::to_vec(&design(layer))?;
            fs::write(&req.input, &input)?;
            let risk = matches!(layer, "cover" | "gone");
            let result = engine.design_output(&req, None)?;
            let report = result.report()?;
            assert_eq!(report.version, 5);
            let coverage = report.coverage.as_ref().unwrap();
            assert_eq!(coverage.pages[0].len(), usize::from(layer != "hidden"));
            assert_eq!(
                report.damaged_barcodes(),
                usize::from(risk),
                "{layer} {format:?} {mode:?}"
            );
            if risk {
                assert!(!req.directory.exists());
                assert_eq!(
                    report.required_consent(),
                    labelize_printer_core::approval::Consent::DamagedBarcodes
                );
                let page = &report.quality.as_ref().unwrap().pages[0];
                let QualityFinding::Occluded(f) = &page.findings[0] else {
                    panic!("missing body loss")
                };
                assert_eq!(f.changed_dots, if layer == "gone" { 14080 } else { 8192 });
                assert_eq!(coverage.pages[0][0].source.object, 1);
                req.expected_report_id = Some("0".repeat(64));
                assert!(matches!(
                    engine.design_output(&req, None)?,
                    JobReplyV2::Analyzed {
                        reason: AnalysisReason::Changed,
                        ..
                    }
                ));
                assert!(!req.directory.exists());
                req.expected_report_id = Some(report.report_id.clone());
            }
            let rendered = if risk {
                engine.design_output(&req, None)?
            } else {
                result
            };
            let JobReplyV2::Ready {
                mut report,
                artifacts,
            } = rendered
            else {
                panic!("no output for {layer}")
            };
            assert_eq!(artifacts.len(), 1);
            let bytes = fs::read(req.directory.join(&artifacts[0]))?;
            if format == OutputFormat::Zpl {
                assert!(bytes.starts_with(b"^XA"));
                if matches!(layer, "gone" | "hidden") {
                    zpl.push((bytes, report.report_id.clone()));
                }
            }
            if layer != "hidden" {
                report.coverage.as_mut().unwrap().pages[0].clear();
                report.report_id = report.semantic_id()?;
                assert!(report
                    .validate_for(Diagnostics::V5, &req, &engine.identity, &input)
                    .is_err());
            }
        }
    }
    assert_eq!(zpl[0].0, zpl[1].0);
    assert_ne!(zpl[0].1, zpl[1].1);
    Ok(())
}

#[test]
fn inverse_captions_and_rotations_are_measured_in_design_dots() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let engine = Client::new(&AppPaths::new(temp.path().join("app"))?)?;
    for (rotation, dpmm, scale, aa, bg) in [
        (0, 8, 2, true, Background::Black),
        (90, 8, 2, true, Background::Black),
        (180, 8, 2, true, Background::Black),
        (270, 8, 2, true, Background::Black),
        (0, 8, 1, false, Background::Black),
        (90, 12, 2, false, Background::White),
        (180, 8, 3, false, Background::White),
        (180, 12, 3, false, Background::Black),
        (270, 12, 4, false, Background::Transparent),
    ] {
        let mut doc = design("clear");
        doc.objects.truncate(1);
        let code = &mut doc.objects[0];
        code.style.rotation = rotation;
        code.style.background = bg;
        code.style.human_readable = true;
        code.font_mm = 4.;
        let mut req = request(temp.path(), OutputFormat::Png, RenderMode::Vector);
        req.settings.dpmm = dpmm;
        req.settings.antialias = aa;
        req.settings.png_scale = scale;
        req.output = JobOutput::Inspect;
        fs::write(&req.input, serde_json::to_vec(&doc)?)?;
        let check = engine.design_output(&req, None)?;
        let report = check.report()?;
        assert!(!report.has_warnings(), "{rotation}: {:?}", report.quality);
        assert!(!req.directory.exists());
    }
    Ok(())
}

#[test]
fn overprinting_only_the_readable_caption_needs_an_ordinary_review() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let engine = Client::new(&AppPaths::new(temp.path().join("app"))?)?;
    let mut doc = design("gone");
    doc.objects[0].style.human_readable = true;
    doc.objects[0].font_mm = 4.;
    doc.objects[1].y = 17.;
    doc.objects[1].height = 2.;
    for mode in [RenderMode::Raster, RenderMode::Vector] {
        let mut req = request(temp.path(), OutputFormat::Png, mode);
        req.output = JobOutput::Inspect;
        fs::write(&req.input, serde_json::to_vec(&doc)?)?;
        let checked = engine.design_output(&req, None)?;
        let report = checked.report()?;
        assert!(report.has_warnings());
        assert_eq!(report.damaged_barcodes(), 0);
        let findings = &report.quality.as_ref().unwrap().pages[0].findings;
        assert!(matches!(&findings[..], [QualityFinding::Caption(_)]));
        assert!(!req.directory.exists());
    }
    Ok(())
}

#[test]
fn a_dense_design_stops_at_the_detail_limit_then_accepts_a_clean_job() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let engine = Client::new(&AppPaths::new(temp.path().join("app"))?)?;
    let req = request(temp.path(), OutputFormat::Png, RenderMode::Raster);
    let layers = design("cover");
    for count in [64, 65, 1] {
        let mut doc = layers.clone();
        doc.objects = vec![layers.objects[0].clone(); count];
        if count != 1 {
            doc.objects.push(layers.objects[1].clone());
        }
        fs::write(&req.input, serde_json::to_vec(&doc)?)?;
        let reply = engine.design_output(&req, None)?;
        if count == 65 {
            let JobReplyV2::Rejected { failure } = reply else {
                panic!("truncated or missing review");
            };
            assert_eq!(failure.code, "limit.exceeded");
            assert_eq!(failure.page, Some(1));
            assert!(!req.directory.exists());
        } else if count == 64 {
            assert_eq!(reply.report()?.damaged_barcodes(), 64);
            assert!(!req.directory.exists());
        } else {
            assert!(matches!(reply, JobReplyV2::Ready { .. }));
            assert_eq!(fs::read_dir(&req.directory)?.count(), 1);
        }
    }
    Ok(())
}

#[test]
fn every_design_symbology_is_checked_before_a_full_cover() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let engine = Client::new(&AppPaths::new(temp.path().join("app"))?)?;
    for (i, kind) in ObjectKind::BARCODES.into_iter().enumerate() {
        let mut doc = design("clear");
        doc.objects[0] = DesignObject::new(kind);
        doc.objects[0].style.human_readable = false;
        let mut mask = doc.objects[0].clone();
        mask.kind = ObjectKind::Rectangle;
        mask.style.filled = true;
        mask.style.visible = false;
        mask.text.clear();
        doc.objects[1] = mask;
        for visible in [false, true] {
            let mut req = request(
                temp.path(),
                OutputFormat::Png,
                if i % 2 == 0 {
                    RenderMode::Vector
                } else {
                    RenderMode::Raster
                },
            );
            req.output = JobOutput::Inspect;
            req.settings.dpmm = if i % 3 == 0 { 12 } else { 8 };
            req.settings.png_scale = (i % 4 + 1) as u32;
            doc.objects[1].style.visible = visible;
            fs::write(&req.input, serde_json::to_vec(&doc)?)?;
            let reply = engine.design_output(&req, None)?;
            let report = reply.report()?;
            assert_eq!(report.damaged_barcodes(), usize::from(visible), "{kind:?}");
            assert_eq!(report.has_warnings(), visible, "{kind:?}");
            assert_eq!(
                report.quality.as_ref().unwrap().pages[0].checked_barcodes,
                1
            );
        }
    }
    Ok(())
}

#[test]
fn bound_artwork_cannot_disappear_or_downgrade_to_an_unchecked_job() -> Result<()> {
    use serde_json::json;
    let tmp = tempfile::tempdir()?;
    let engine = Client::new(&AppPaths::new(tmp.path().join("app"))?)?;
    for (language, kind) in [
        ("zpl", DocumentKind::Zpl),
        ("epl", DocumentKind::Epl),
        ("tspl", DocumentKind::Tspl),
        ("cpcl", DocumentKind::Cpcl),
        ("dpl", DocumentKind::Dpl),
    ] {
        for layer in ["clear", "gone", "hidden"] {
            let root = tempfile::tempdir_in(tmp.path())?;
            let dir = root.path();
            let mut req = request(dir, OutputFormat::Png, RenderMode::Raster);
            req.settings.width_mm = 100.;
            req.output = JobOutput::Inspect;
            let mut doc = serde_json::to_value(design(layer))?;
            let mut var = doc["objects"][0].clone();
            var["x"] = json!(57.);
            var["style"]["visible"] = json!(true);
            var["text"] = json!("{{side}}");
            var["variable"] = json!(true);
            doc["objects"].as_array_mut().unwrap().push(var);
            doc["samples"] = json!({"side":"ABC123"});
            let source = serde_json::to_vec(&doc)?;
            fs::write(&req.input, &source)?;
            let binding = dir.join("binding");
            let manifest = dir.join("bind.json");
            fs::write(
                &manifest,
                serde_json::to_vec(&json!({"kind":"design","input":req.input,
                "settings":req.settings,"template":{"language":language,"values":{"side":"ABC123"}}}))?,
            )?;
            assert_eq!(
                engine.call(
                    Operation::BindDesignV1 {
                        request: manifest,
                        directory: binding.clone()
                    },
                    None
                )?,
                json!(true)
            );
            req.input = binding.join("filled.job");
            req.kind = kind;
            let file = binding.join(TEMPLATE_MAP);
            let digest = JobReportV2::input_digest(&fs::read(&file)?);
            let map = TemplateMap::load(&file, &digest)?;
            let symbols = map.symbols.as_ref().unwrap();
            assert_eq!(SourceSymbol::inventory(&source)?, symbols.inventory);
            assert_eq!(
                symbols.native.len(),
                1 + usize::from(layer != "hidden" && language == "dpl")
            );
            let reply = engine.bound_output(&req, &digest, None)?;
            let report = reply.report()?;
            let coverage = report.coverage.as_ref().unwrap();
            assert_eq!(coverage.pages[0].len(), 1 + usize::from(layer != "hidden"));
            assert_eq!(report.damaged_barcodes(), usize::from(layer == "gone"));
            if layer == "gone" {
                let mut other = coverage.clone();
                let a = other.pages[0][0].element;
                other.pages[0][0].element = other.pages[0][1].element;
                other.pages[0][1].element = a;
                assert!(other.check_bound(&map, report).is_err());
                assert!(engine.bound_job_v4(&req, &digest, None).is_err());
                req.expected_report_id = Some(report.report_id.clone());
                req.output = JobOutput::Render;
                let masks = binding.join(SYMBOL_MASKS);
                let mut packed = fs::read(&masks)?;
                packed[0] ^= 1;
                fs::write(&masks, &packed)?;
                assert!(engine.bound_output(&req, &digest, None).is_err());
                assert!(!req.directory.exists());
            }
        }
    }
    Ok(())
}

#[test]
fn a_design_hold_never_blocks_the_next_job_or_reuses_old_consent() -> Result<()> {
    use labelize_printer_core::{
        approval::{Confirmation, Consent},
        output::render_job,
        HoldReason, JobState, Store,
    };
    let tmp = tempfile::tempdir()?;
    let paths = AppPaths::new(tmp.path().join("profile"))?;
    let client = Client::new(&paths)?;
    let store = Store::open(paths.clone())?.with_engine(Some(client.identity.clone()));
    for (i, format) in [OutputFormat::Png, OutputFormat::Pdf, OutputFormat::Zpl]
        .into_iter()
        .enumerate()
    {
        let folder = tmp.path().join(i.to_string());
        fs::create_dir(&folder)?;
        let req = request(&folder, format, RenderMode::Raster);
        let enqueue = |layer: &str| -> Result<_> {
            fs::write(&req.input, serde_json::to_vec(&design(layer))?)?;
            store.import_document(&req.input, layer, req.kind, req.settings.clone())
        };
        let risk = enqueue("gone")?;
        assert_eq!(risk.lifecycle.version, 7);
        assert!(render_job(&paths, &risk).is_err());
        let held = store.job(&risk.id)?;
        assert_eq!(held.lifecycle.hold, Some(HoldReason::Approval));
        assert!(!req.settings.output_dir.exists());
        let good = enqueue("clear")?;
        assert_eq!(store.queued()?.unwrap().id, good.id);
        render_job(&paths, &good)?;
        assert_eq!(store.job(&good.id)?.state, JobState::Saved);
        let rev = held.lifecycle.revision;
        let report = store.job_report(&held.id, rev)?;
        assert_eq!(report.required_consent(), Consent::DamagedBarcodes);
        let id = &report.report_id;
        assert!(store
            .confirm_report(&held.id, rev, id, Consent::Warnings)
            .is_err());
        assert!(store
            .confirm_report(&held.id, rev, &"0".repeat(64), Consent::DamagedBarcodes)
            .is_err());
        held.review_preview(&paths, folder.join("review"))?;
        let confirmed = store.confirm_report(&held.id, rev, id, Consent::DamagedBarcodes)?;
        assert!(store
            .confirm_report(&held.id, rev, id, Consent::DamagedBarcodes)
            .is_err());
        let proof = confirmed.lifecycle.confirmation.as_ref().unwrap();
        assert_eq!(proof.policy_version, 5);
        let mut target = confirmed.settings.clone();
        target.output_dir = folder.join("elsewhere");
        let mut other = report.clone();
        other.engine.revision += 1;
        other.report_id = other.semantic_id()?;
        for (job, generation, settings, r) in [
            (&good.id, 0, &confirmed.settings, &report),
            (&held.id, 1, &confirmed.settings, &report),
            (&held.id, 0, &target, &report),
            (&held.id, 0, &confirmed.settings, &other),
        ] {
            let different =
                Confirmation::for_report(job, generation, settings, r, Consent::DamagedBarcodes)?;
            assert_ne!(proof.key, different.key);
        }
        render_job(&paths, &confirmed)?;
        render_job(&paths, &confirmed)?;
        let saved = store.job(&held.id)?;
        assert_eq!(saved.state, JobState::Saved);
        assert_eq!(saved.output_files.len(), 1);
        assert_eq!(fs::read_dir(&req.settings.output_dir)?.count(), 2);
    }
    Ok(())
}

#[test]
fn old_operations_cannot_turn_a_damaged_design_into_reusable_bytes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let paths = AppPaths::new(tmp.path().join("app"))?;
    let engine = Client::new(&paths)?;
    let req = request(tmp.path(), OutputFormat::Png, RenderMode::Raster);
    let mut data = design("gone");
    fs::write(&req.input, serde_json::to_vec(&data)?)?;
    let output = tmp.path().join("existing");
    fs::write(&output, b"original")?;
    for action in [
        Operation::Render {
            input: req.input.clone(),
            kind: req.kind,
            settings: req.settings.clone(),
            directory: req.directory.clone(),
        },
        Operation::VectorPdf {
            input: req.input.clone(),
            kind: req.kind,
            settings: Settings {
                format: OutputFormat::Pdf,
                render_mode: RenderMode::Vector,
                ..req.settings.clone()
            },
            output: output.clone(),
        },
        Operation::DesignZpl {
            input: req.input.clone(),
            dpmm: 8,
            output: output.clone(),
        },
    ] {
        assert!(engine.call(action, None).is_err());
        assert_eq!(fs::read(&output)?, b"original");
        assert!(!req.directory.exists());
    }
    let mut field = data.objects[0].clone();
    field.x = 57.;
    field.variable = true;
    field.text = "{{order}}".into();
    data.objects.push(field);
    data.samples.insert("order".into(), "D56789".into());
    let bytes = serde_json::to_vec(&data)?;
    fs::write(&req.input, &bytes)?;
    let request = tmp.path().join("binding.json");
    let binding = serde_json::json!({"input":req.input,"kind":"design","settings":Settings{width_mm:100.,..req.settings.clone()},
        "template":{"language":"zpl","values":{"order":"D56789"}}});
    fs::write(&request, serde_json::to_vec(&binding)?)?;
    for action in [
        Operation::BindTemplateV3 {
            request: request.clone(),
            directory: req.directory.clone(),
        },
        Operation::BindTemplateV4 {
            request: request.clone(),
            directory: req.directory.clone(),
        },
        Operation::Preview {
            request,
            directory: req.directory.clone(),
        },
        Operation::ExportTemplate {
            input: req.input,
            language: "zpl".into(),
            dpmm: 8,
            output: output.clone(),
        },
    ] {
        assert!(engine.call(action, None).is_err());
        assert_eq!(fs::read(&output)?, b"original");
        assert!(!req.directory.exists());
    }
    Ok(())
}

#[test]
fn save_permission_is_specific_to_one_template_and_not_an_order() -> Result<()> {
    use labelize_printer_core::{approval::Consent, design::TemplateLanguage, Store};
    let tmp = tempfile::tempdir()?;
    let paths = AppPaths::new(tmp.path().join("app"))?;
    let engine = Client::new(&paths)?;
    let output = tmp.path().join("order.tpl.zpl");
    let mut doc = design("gone");
    let mut var = doc.objects[0].clone();
    var.variable = true;
    var.x = 57.;
    var.text = "{{id}}".into();
    doc.objects.push(var);
    doc.samples.insert("id".into(), "XYZ".into());
    let candidate = |doc: &DesignDocument| {
        engine.prepare_template(&serde_json::to_vec(doc)?, TemplateLanguage::Zpl, 8)
    };
    fs::write(&output, b"existing")?;
    let canceled = candidate(&doc)?.select(&output, None)?;
    assert_eq!(canceled.required_consent(), Consent::DamagedBarcodes);
    assert_eq!(canceled.fixed().unwrap().damaged_barcodes(), 1);
    assert_eq!(canceled.sample().unwrap().damaged_barcodes(), 1);
    let token = canceled.review_id().to_owned();
    drop(canceled);
    assert_eq!(fs::read(&output)?, b"existing");
    let save = candidate(&doc)?.select(&output, None)?;
    assert_ne!(save.review_id(), token);
    let wrong = save.review_id().to_owned();
    assert!(save.save(&paths, &wrong, Consent::Warnings).is_err());
    assert!(candidate(&doc)?
        .select(&output, None)?
        .save(&paths, &token, Consent::DamagedBarcodes)
        .is_err());
    assert!(candidate(&doc)?.select(&output, Some(&output)).is_err());
    let ticket = candidate(&doc)?.select(&output, None)?.defer(&paths)?;
    let mut changed = doc.clone();
    changed.samples.insert("id".into(), "ABC".into());
    assert!(candidate(&changed)?
        .select(&output, None)?
        .resume(&paths, &ticket)
        .is_err());
    assert_eq!(fs::read(&output)?, b"existing");
    let stale = candidate(&doc)?
        .select(&output, None)?
        .resume(&paths, &ticket)?;
    assert!(candidate(&doc)?
        .select(&output, None)?
        .resume(&paths, &ticket)
        .is_err());
    fs::write(&output, b"new content")?;
    assert!(stale
        .save(&paths, &ticket, Consent::DamagedBarcodes)
        .is_err());
    assert_eq!(fs::read(&output)?, b"new content");
    let current = candidate(&doc)?.select(&output, None)?;
    let token = current.review_id().to_owned();
    current.save(&paths, &token, Consent::DamagedBarcodes)?;
    assert!(fs::read(&output)?.windows(6).any(|w| w == b"{{id}}"));
    assert!(Store::open(paths.clone())?.jobs(1)?.is_empty());
    // An order still requires its own check, even with the exact sample.
    let submission = labelize_printer_core::DocumentSubmission::bind_design(
        &paths,
        &serde_json::to_vec(&doc)?,
        labelize_printer_core::document::TemplateRecord {
            language: TemplateLanguage::Zpl,
            values: doc.samples,
        },
        proof_settings(100., 40., 8),
        "order".into(),
    )?;
    let store = Store::open(paths.clone())?;
    let job = store.accept_v5(&submission)?;
    assert!(job.lifecycle.confirmation.is_none());
    assert!(labelize_printer_core::output::render_job(&paths, &job).is_err());
    assert_eq!(
        store.job(&job.id)?.lifecycle.hold,
        Some(labelize_printer_core::HoldReason::Approval)
    );
    Ok(())
}
