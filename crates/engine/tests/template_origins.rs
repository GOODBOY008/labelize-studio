//! Exercise the actual host and engine, including the unaccompanied printer file.
use anyhow::Result;
use labelize_printer_core::{
    approval::{Confirmation, Consent, TemplateBinding},
    design::{
        Background, DesignDocument, DesignObject, HorizontalAlign, ObjectKind, PrinterProfile,
        TemplateLanguage,
    },
    document::{
        preview_detailed, DocumentKind, PreviewRequest, TemplateRecord, TemplateReport, FILLED_JOB,
        TEMPLATE_REPORT,
    },
    engine::{self, protocol::*, Client},
    AppPaths, DocumentSubmission, HoldReason, JobState, OutputFormat, Settings, Store,
};
use std::{fs, path::Path};

fn design(second: bool, caption: bool, art: bool) -> Result<Vec<u8>> {
    let mut bar = DesignObject::new(ObjectKind::Code128);
    bar.x = 5.;
    bar.y = if caption { 3. } else { 10. };
    bar.width = 35.;
    bar.height = if caption { 16. } else { 10. };
    bar.font_mm = 4.;
    bar.variable = true;
    bar.style.human_readable = caption;
    bar.style.horizontal = HorizontalAlign::Center;
    bar.style.background = Background::White;
    bar.text = "{{code}}".into();
    let mut mark = DesignObject::new(ObjectKind::Rectangle);
    mark.x = 42.;
    mark.y = 8.;
    mark.width = 10.;
    mark.height = 14.;
    mark.style.background = Background::Transparent;
    mark.style.filled = true;
    mark.style.visible = art;
    let doc = DesignDocument {
        version: 5,
        width_mm: 100.,
        height_mm: 40.,
        objects: if second {
            vec![mark, bar]
        } else {
            vec![bar, mark]
        },
        samples: [("code".to_string(), "ABC123".to_string())].into(),
        printer_profiles: [(
            TemplateLanguage::Epl,
            PrinterProfile {
                epl_gap_dots: 24,
                ..Default::default()
            },
        )]
        .into(),
        ..Default::default()
    };
    Ok(serde_json::to_vec(&doc)?)
}

fn request(
    root: &Path,
    language: TemplateLanguage,
    kind: DocumentKind,
    input: &[u8],
    value: &str,
) -> Result<PreviewRequest> {
    let path = root.join("source");
    fs::write(&path, input)?;
    let mut settings = Settings {
        width_mm: 100.,
        height_mm: 40.,
        dpmm: 8,
        format: OutputFormat::Png,
        output_dir: root.join("exports"),
        ..Default::default()
    };
    settings.job_policy.paper = PaperMode::Fixed;
    settings.job_policy.clock_unix_ms = Some(0);
    Ok(PreviewRequest {
        input: path,
        kind,
        settings,
        template: Some(TemplateRecord {
            language,
            values: [("code".into(), value.into())].into(),
        }),
    })
}

#[test]
fn invalid_values_locate_fields_and_never_form_a_job() -> Result<()> {
    let root = tempfile::tempdir()?;
    let client = Client::new(&AppPaths::new(root.path().join("profile"))?)?;
    assert!(client.identity.supports_field_origins());
    let mut count = 0;
    for lang in TemplateLanguage::ALL {
        for (second, caption) in [(false, false), (true, false), (true, true)] {
            let bytes = design(second, caption, true)?;
            let file = client.export_template(&bytes, lang, 8)?;
            for (kind, data) in [
                (DocumentKind::Design, &bytes),
                (lang.document_kind(), &file),
            ] {
                let temp = tempfile::tempdir_in(root.path())?;
                let req = request(temp.path(), lang, kind, data, "")?;
                let out = temp.path().join("private");
                let result = preview_detailed(&client, &req, &out, None)?;
                assert!(result.pages.is_empty() && result.analysis.is_none());
                assert!(!out.join(FILLED_JOB).exists() && !out.join(TEMPLATE_MAP).exists());
                assert!(!req.settings.output_dir.exists());
                let report: TemplateReport =
                    serde_json::from_slice(&fs::read(out.join(TEMPLATE_REPORT))?)?;
                assert_eq!(report.fields, ["code"]);
                assert_eq!(report.problems.len(), 1 + usize::from(caption));
                for (idx, p) in report.problems.iter().enumerate() {
                    let expected = if kind == DocumentKind::Zpl {
                        None
                    } else {
                        Some(1 + usize::from(second))
                    };
                    assert_eq!(
                        (p.object, p.field),
                        (expected, Some(idx + 1)),
                        "{lang:?} {kind:?} {second} {caption}"
                    );
                    assert_eq!(
                        p.role,
                        Some(if idx == 0 {
                            FieldRole::Barcode
                        } else {
                            FieldRole::Caption
                        })
                    );
                    let interval = p.template_bytes.as_ref().unwrap();
                    assert!(interval.start < interval.end && interval.end <= file.len());
                }
                count += 1;
            }
        }
    }
    assert_eq!(count, 30);
    Ok(())
}

#[test]
fn frozen_template_uses_real_ink_without_promoting_plain_overflow() -> Result<()> {
    let root = tempfile::tempdir()?;
    let paths = AppPaths::new(root.path().join("profile"))?;
    let client = Client::new(&paths)?;
    for (value, art, right) in [
        ("ABC123", true, 281),
        ("ABCDEFGHIJKL", true, 413),
        ("ABCDEFGHIJKL", false, 413),
    ] {
        let temp = tempfile::tempdir_in(root.path())?;
        let data = design(true, false, art)?;
        let request = request(
            temp.path(),
            TemplateLanguage::Zpl,
            DocumentKind::Design,
            &data,
            value,
        )?;
        let dir = temp.path().join("preview");
        let result = preview_detailed(&client, &request, &dir, None)?;
        let report = result.analysis.unwrap();
        let map = dir.join(TEMPLATE_MAP);
        let digest = engine::hash(&map)?;
        let fields = TemplateMap::load(&map, &digest)?;
        assert_eq!(fields.fields[0].source.object, Some(2));
        let area = fields.fields[0].source.expected.as_ref().unwrap();
        assert_eq!((area.left, area.right), (40, 320));
        let measured = &report.pages[0].template.as_ref().unwrap().placements;
        assert_eq!(report.template_digest(), Some(digest.as_str()));
        assert_eq!(measured[0].object, Some(2));
        assert_eq!(measured.len(), 1);
        assert_eq!(measured[0].bounds_dots, [79, 80, right, 160]);
        assert_eq!(measured[0].exceeds_object, Some(right > 320));
        let q = report.quality.as_ref().unwrap();
        assert_eq!(q.damaged_barcodes, usize::from(art && right > 320));
        if !art {
            assert_eq!(report.required_consent(), Consent::NoWarnings)
        }
        let job = JobRequestV2 {
            input: dir.join(FILLED_JOB),
            directory: temp.path().join("inspect"),
            kind: DocumentKind::Zpl,
            settings: request.settings.clone(),
            output: JobOutput::Inspect,
            expected_report_id: None,
        };
        assert!(client.bound_job_v4(&job, &digest, None).is_err());
        let inspected = client.bound_output(&job, &digest, None)?;
        assert_eq!(inspected.report()?.report_id, report.report_id);
        assert_ne!(
            client.job_v4(&job, None)?.report()?.report_id,
            report.report_id
        );
        let mut changed = job.clone();
        changed.settings.dpmm = 12;
        assert!(client.bound_output(&changed, &digest, None).is_err());
        let values = serde_json::to_vec(&request.template.unwrap())?;
        let mut binding = TemplateBinding::new(&data, &values);
        binding.map_sha256 = Some(digest.clone());
        let id = format!("4adece11-ae12-4000-abcd-{}", &digest[..12]);
        let mut forged = binding.clone();
        forged.map_sha256 = Some("0".repeat(64));
        assert!(Confirmation::for_input(
            &id,
            0,
            &job.settings,
            &report,
            report.required_consent(),
            Some(forged)
        )
        .is_err());
        assert!(Confirmation::for_report(
            &id,
            0,
            &job.settings,
            &report,
            report.required_consent()
        )
        .is_err());
        let approval = Confirmation::for_input(
            &id,
            0,
            &job.settings,
            &report,
            report.required_consent(),
            Some(binding),
        )?;
        let mut submission = DocumentSubmission {
            bound_design: approval.template.clone(),
            id,
            title: "Variable job".into(),
            language: job.kind,
            settings: job.settings,
            engine: client.identity.clone(),
            input_sha256: report.input_sha256.clone(),
            approval: None,
            confirmation: Some(approval),
        };
        submission.stage(&paths, |file| {
            fs::copy(&job.input, file)?;
            TemplateMap::copy_checked(&map, &file.with_file_name(TEMPLATE_MAP), &digest)?;
            Ok(client.identity.clone())
        })?;
        let store = Store::open(paths.clone())?;
        assert!(store.accept_v4(&submission).is_err());
        let saved = store.accept_v5(&submission)?;
        assert_eq!(saved.lifecycle.version, 7);
        assert_eq!(store.accept_v5(&submission)?.id, saved.id);
        let masks = paths.job_dir(&saved.id)?.join(SYMBOL_MASKS);
        let original = fs::read(&masks)?;
        fs::write(&masks, b"")?;
        assert!(saved.verify_input(&paths).is_err());
        fs::write(&masks, &original)?;
        let mut downgraded = saved.clone();
        downgraded.lifecycle.version = 6;
        assert!(downgraded.verify_input(&paths).is_err());
        saved.verify_input(&paths)?;
        let frozen = paths.job_dir(&saved.id)?.join(TEMPLATE_MAP);
        let backup = fs::read(&frozen)?;
        fs::write(&frozen, b"{}")?;
        assert!(saved.verify_input(&paths).is_err());
        fs::write(&frozen, &backup)?;
        saved.verify_input(&paths)?;
        fs::remove_file(&frozen)?;
        assert!(saved.verify_input(&paths).is_err());
        let mut missing = saved.clone();
        missing.lifecycle.template = None;
        assert!(missing.verify_input(&paths).is_err());
        store.recover()?;
        let held = store.job(&saved.id)?;
        assert_eq!(held.state, JobState::Held);
        assert_eq!(held.lifecycle.hold, Some(HoldReason::Dependency));
        assert!(!request.settings.output_dir.exists());
        // Restoring the exact map re-enables this job. Simulate a crash
        // after publication, before the parent has saved the receipt.
        use labelize_printer_core::{delivery::JobLock, output, Decision};
        assert!(held.supports_report_confirmation());
        fs::write(&frozen, backup)?;
        let mut resumed =
            store.decide(&held.id, held.lifecycle.revision, Decision::ResumeOriginal)?;
        assert_eq!(resumed.state, JobState::Queued);
        store.claim(&mut resumed)?;
        let lock = JobLock::acquire(&paths, &resumed.id)?;
        output::prepare(&store, &lock, &mut resumed)?;
        let persisted = store.job_report(&resumed.id, resumed.lifecycle.revision)?;
        assert_eq!(persisted.report_id, report.report_id);
        assert_eq!(persisted.template_digest(), Some(digest.as_str()));
        lock.record_intent(&store, &mut resumed)?;
        lock.publish(&store, &resumed)?;
        drop(lock);
        store.recover()?;
        store.recover()?;
        let delivered = store.job(&saved.id)?;
        assert_eq!(delivered.state, JobState::Saved);
        assert_eq!(delivered.output_files.len(), 1);
        assert_eq!(fs::read_dir(&request.settings.output_dir)?.count(), 1);
    }
    Ok(())
}

#[test]
fn template_map_read_and_copy_share_the_metadata_budget() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path();
    let client = Client::new(&AppPaths::new(dir.join("profile"))?)?;
    let request = request(
        dir,
        TemplateLanguage::Zpl,
        DocumentKind::Design,
        &design(true, true, true)?,
        "ABC123",
    )?;
    let preview = dir.join("preview");
    preview_detailed(&client, &request, &preview, None)?;
    let map = preview.join(TEMPLATE_MAP);
    let mut bytes = fs::read(&map)?;
    // Trailing JSON whitespace keeps both examples syntactically valid.
    bytes.resize(1024 * 1024, b' ');
    fs::write(&map, &bytes)?;
    let hash = engine::hash(&map)?;
    let at_limit = dir.join("verified.json");
    let original = TemplateMap::load(&map, &hash)?;
    TemplateMap::copy_checked(&map, &at_limit, &hash)?;
    assert_eq!(TemplateMap::load(&at_limit, &hash)?, original);

    bytes.push(b' ');
    fs::write(&map, &bytes)?;
    let oversize_hash = engine::hash(&map)?;
    let out = dir.join("oversized.json");
    assert!(TemplateMap::load(&map, &oversize_hash).is_err());
    assert!(TemplateMap::copy_checked(&map, &out, &oversize_hash).is_err());
    assert!(!out.exists() && !request.settings.output_dir.exists());
    Ok(())
}

#[test]
fn dpl_fixed_alternatives_keep_the_mask_and_never_freeze_a_variable() -> Result<()> {
    let root = tempfile::tempdir()?;
    let client = Client::new(&AppPaths::new(root.path().join("profile"))?)?;
    let mut doc: DesignDocument = serde_json::from_slice(&design(false, false, false)?)?;
    let mut fixed = DesignObject::new(ObjectKind::DataMatrix);
    fixed.x = 50.;
    fixed.y = 3.;
    fixed.width = 30.;
    fixed.height = 30.;
    fixed.text = "FIXED".into();
    fixed.style.background = Background::Transparent;
    doc.objects.insert(0, fixed);
    let mut previous = None;
    for (pitch, variable, ok, artwork) in [
        (0., false, true, false),    // automatic pitch is on the native grid
        (0.25, false, true, false),  // three dots at 12 dots/mm
        (0.333, false, true, true),  // four dots need a verified bitmap
        (0.333, true, false, false), // the same pitch cannot freeze live data
        (0., true, true, false),
    ] {
        let fixed = &mut doc.objects[0];
        fixed.style.module_mm = pitch;
        fixed.variable = variable;
        fixed.text = if variable { "{{code}}" } else { "FIXED" }.into();
        let bytes = serde_json::to_vec(&doc)?;
        let tmp = tempfile::tempdir_in(root.path())?;
        let mut req = request(
            tmp.path(),
            TemplateLanguage::Dpl,
            DocumentKind::Design,
            &bytes,
            "ABC123",
        )?;
        req.settings.dpmm = 12;
        let out = tmp.path().join("out");
        let preview = preview_detailed(&client, &req, &out, None);
        if !ok {
            let err = preview
                .err()
                .expect("Manual variable pitch was silently changed");
            let failure = err
                .downcast_ref::<DeviceFailure>()
                .unwrap_or_else(|| panic!("{err:#}"));
            let problem = &failure.issues[0];
            assert_eq!(problem.issue.code, "barcode.module_unavailable");
            assert_eq!(
                (problem.object, problem.field, problem.issue.actual),
                (Some(1), Some(1), Some(4))
            );
            assert!(!out.join(FILLED_JOB).exists());
            continue;
        }
        let report = preview?.analysis.unwrap();
        let map = out.join(TEMPLATE_MAP);
        let bound = TemplateMap::load(&map, &engine::hash(&map)?)?;
        let labels = bound.symbols.unwrap();
        assert_eq!(labels.inventory.len(), 2);
        assert!(labels.native.iter().any(|x| x.object == 2));
        assert_eq!(labels.native.iter().any(|x| x.object == 1), !artwork);
        let page = &report.coverage.as_ref().unwrap().pages[0];
        let item = page.iter().find(|s| s.source.object == 1).unwrap();
        assert_eq!(item.body, BodyStatus::Intact);
        assert_eq!(item.element == Some(ARTWORK_BASE + 1), artwork);
        assert_eq!(
            item.inspection.as_ref().unwrap().status,
            MarginStatus::Checked
        );
        assert_eq!(bytes, serde_json::to_vec(&doc)?);
        if artwork {
            assert_eq!(item.inspection.as_ref().unwrap().widths_dots, Some([4; 4]));
            let mut changed = req;
            changed
                .template
                .as_mut()
                .unwrap()
                .values
                .insert("code".into(), "XYZ456".into());
            let dir = tmp.path().join("next");
            let second = preview_detailed(&client, &changed, &dir, None)?
                .analysis
                .unwrap();
            assert_ne!(report.input_sha256, second.input_sha256);
            assert_eq!(page[0], second.coverage.unwrap().pages[0][0]);
        }
        if let Some(hash) = previous.replace(report.input_sha256.clone()) {
            assert_ne!(hash, report.input_sha256);
        }
    }
    Ok(())
}

#[test]
fn rejected_fields_keep_their_source_numbers_across_captions_and_reused_variables() -> Result<()> {
    let root = tempfile::tempdir()?;
    let client = Client::new(&AppPaths::new(root.path().join("profile"))?)?;
    let mut doc: DesignDocument = serde_json::from_slice(&design(false, true, false)?)?;
    let mut first = doc.objects[0].clone();
    first.style.background = Background::Transparent;
    first.width = 65.;
    first.height = 20.;
    let mut hidden = first.clone();
    hidden.style.visible = false;
    hidden.style.quiet_modules = 9;
    let mut last = first.clone();
    last.style.human_readable = false;
    last.y = 32.;
    last.style.quiet_modules = 9;
    doc.height_mm = 60.;
    doc.objects = vec![hidden, first, last];

    for lang in TemplateLanguage::ALL {
        // All three objects share {{code}}. A hidden object creates no
        // field. A visible caption still has a slot if its sample fails.
        for (caption, quiet, expected) in [
            (false, 0, &[(3, 2)][..]),
            (true, 0, &[(3, 3)][..]),
            (true, 9, &[(2, 1), (3, 3)][..]),
        ] {
            doc.objects[1].style.human_readable = caption;
            doc.objects[1].style.quiet_modules = quiet;
            let bytes = serde_json::to_vec(&doc)?;
            let tmp = tempfile::tempdir_in(root.path())?;
            let req = request(tmp.path(), lang, DocumentKind::Design, &bytes, "ABC123")?;
            let out = tmp.path().join("output");
            let preview = preview_detailed(&client, &req, &out, None)
                .err()
                .expect("invalid bound design accepted");
            let template = client.export_template(&bytes, lang, 8).unwrap_err();
            for err in [preview, template] {
                let failure = err
                    .downcast_ref::<DeviceFailure>()
                    .unwrap_or_else(|| panic!("{err:#}"));
                assert_eq!(
                    failure.issues.len(),
                    expected.len(),
                    "{lang:?}: {failure:?}"
                );
                for (item, &(object, field)) in failure.issues.iter().zip(expected) {
                    assert_eq!((item.object, item.field), (Some(object), Some(field)));
                    assert_eq!(item.role, Some(FieldRole::Barcode));
                    assert_eq!(item.source, DeviceSource::Template);
                    assert_eq!(item.issue.code, "barcode.quiet_too_small");
                }
            }
            assert!(!out.join(FILLED_JOB).exists());
        }
    }
    Ok(())
}

#[test]
fn invalid_fixed_ink_and_a_caption_that_leaves_no_room_stop_the_export() -> Result<()> {
    let root = tempfile::tempdir()?;
    let client = Client::new(&AppPaths::new(root.path().join("profile"))?)?;
    let mut doc: DesignDocument = serde_json::from_slice(&design(false, false, false)?)?;
    let mut fixed = doc.objects[0].clone();
    fixed.x = 50.;
    fixed.variable = false;
    fixed.text = "ABC123".into();
    doc.objects.insert(0, fixed);
    for (quiet, caption, code) in [
        (9, false, "barcode.quiet_too_small"),
        (0, true, "barcode.caption_height"),
    ] {
        doc.objects[0].style.quiet_modules = quiet;
        doc.objects[0].style.human_readable = caption;
        doc.objects[0].font_mm = 10.;
        let bytes = serde_json::to_vec(&doc)?;
        let tmp = tempfile::tempdir_in(root.path())?;
        let req = request(
            tmp.path(),
            TemplateLanguage::Dpl,
            DocumentKind::Design,
            &bytes,
            "ABC123",
        )?;
        let out = tmp.path().join("out");
        let err = preview_detailed(&client, &req, &out, None)
            .err()
            .expect("Invalid artwork accepted");
        let issue = &err
            .downcast_ref::<DeviceFailure>()
            .unwrap_or_else(|| panic!("{err:#}"))
            .issues[0];
        assert_eq!(
            (issue.object, issue.field, issue.issue.code.as_str()),
            (Some(1), None, code)
        );
        assert!(!out.join(FILLED_JOB).exists());
    }
    Ok(())
}
