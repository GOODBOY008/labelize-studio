//! Exercise real process boundaries. A decision must precede encoding, including
//! when only a subsequent page has a missing barcode.
use anyhow::Result;
use labelize_printer_core::{
    document::DocumentKind,
    engine::{self, protocol::*, Client},
    AppPaths, OutputFormat, RenderMode, Settings,
};
use std::{fs, path::Path, sync::atomic::AtomicBool};

const MIXED: &[u8] = b"N\nq640\nQ320,24\nLO10,10,80,24\nP1\nN\nQbad,24\nQ320,24\nLO10,10,80,24\nB520,30,0,1,2,2,50,N,\"ABC\"\nP1\n";
const CLEAN: &[u8] = b"N\nq640\nQ320,24\nLO10,10,80,24\nP1\n";

fn fixture(root: &Path, data: &[u8]) -> Result<(Client, JobRequestV2)> {
    let client = Client::new(&AppPaths::new(root.join("app"))?)?;
    let input = root.join("sheet.epl");
    fs::write(&input, data)?;
    let req = JobRequestV2 {
        input,
        directory: root.join("private"),
        output: JobOutput::Inspect,
        kind: DocumentKind::Epl,
        expected_report_id: None,
        settings: Settings {
            width_mm: 60.,
            height_mm: 40.,
            format: OutputFormat::Png,
            output_dir: root.join("out"),
            job_policy: JobPolicy {
                paper: PaperMode::Fixed,
                clock_unix_ms: Some(0),
                declared_copies: false,
            },
            ..Default::default()
        },
    };
    Ok((client, req))
}

#[test]
fn late_missing_code_requires_a_matching_report_before_encoding() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (client, mut req) = fixture(root.path(), MIXED)?;
    let inspect = client.job_v2(&req, None)?;
    let report = inspect.report()?;
    assert!(matches!(
        inspect,
        JobReplyV2::Analyzed {
            reason: AnalysisReason::Inspect,
            ..
        }
    ));
    assert!(report.complete);
    assert_eq!(
        (
            report.pages[0].summary.info,
            report.pages[1].summary.outside_barcodes
        ),
        (1, 1)
    );
    assert_eq!(
        report.pages[1].findings[0].declaration.as_deref(),
        Some("Qbad,24")
    );
    assert!(!req.directory.exists());
    req.output = JobOutput::Render;
    let deferred = client.job_v2(&req, None)?;
    assert!(matches!(
        deferred,
        JobReplyV2::Analyzed {
            reason: AnalysisReason::Findings,
            ..
        }
    ));
    assert_eq!(deferred.report()?, report);
    assert!(!req.directory.exists());
    req.expected_report_id = Some("0".repeat(64));
    assert!(matches!(
        client.job_v2(&req, None)?,
        JobReplyV2::Analyzed {
            reason: AnalysisReason::Changed,
            ..
        }
    ));
    assert!(!req.directory.exists());
    req.expected_report_id = Some(report.report_id.clone());
    let ready = client.job_v2(&req, None)?;
    assert!(matches!(ready, JobReplyV2::Ready { .. }));
    assert_eq!(ready.report()?, report);
    for n in 1..=2 {
        assert_eq!(
            image::image_dimensions(req.directory.join(format!("page-{n}.png")))?,
            (480, 320)
        );
    }
    assert!(!req.settings.output_dir.exists());
    assert!(
        client.job_v2(&req, None).is_err(),
        "must not accept stale artifacts"
    );
    Ok(())
}

#[test]
fn informational_difference_renders_but_mismatched_input_never_does() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (client, mut req) = fixture(root.path(), CLEAN)?;
    req.output = JobOutput::Render;
    let clean = client.job_v2(&req, None)?;
    assert!(matches!(clean, JobReplyV2::Ready { .. }));
    assert_eq!(clean.report()?.summary.info, 1);
    assert_eq!(clean.report()?.summary.warnings, 0);
    assert_eq!(
        image::image_dimensions(req.directory.join("page-1.png"))?,
        (480, 320)
    );
    req.directory = root.path().join("other");
    req.expected_report_id = Some(clean.report()?.report_id.clone());
    req.settings.antialias = true;
    assert!(matches!(
        client.job_v2(&req, None)?,
        JobReplyV2::Analyzed {
            reason: AnalysisReason::Changed,
            ..
        }
    ));
    assert!(!req.directory.exists());
    Ok(())
}

#[test]
fn preview_can_show_a_prefix_but_strict_delivery_rejects_the_whole_job() -> Result<()> {
    let root = tempfile::tempdir()?;
    let unfinished = [MIXED, b"N\nLO4,4,5,5\n"].concat();
    let (client, mut req) = fixture(root.path(), &unfinished)?;
    req.output = JobOutput::Preview;
    let preview = client.job_v2(&req, None)?;
    let report = preview.report()?;
    assert!(!report.complete);
    assert!(report.pages[2]
        .findings
        .iter()
        .any(|d| d.code == "job.incomplete"));
    req.directory = root.path().join("final");
    for output in [JobOutput::Inspect, JobOutput::Render] {
        req.output = output;
        let JobReplyV2::Rejected { failure } = client.job_v2(&req, None)? else {
            panic!("accepted truncated job")
        };
        assert_eq!(failure.code, "job.incomplete");
        assert_eq!(failure.page, Some(3));
        assert_eq!(failure.bytes, Some(unfinished.len()..unfinished.len()));
        assert!(!req.directory.exists());
    }
    Ok(())
}

#[test]
fn semantic_binding_covers_objects_and_output_but_excludes_presentation() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (client, mut req) = fixture(root.path(), MIXED)?;
    let inspect = client.job_v2(&req, None)?;
    let mut r = inspect.report()?.clone();
    r.pages[1].findings.reverse();
    r.pages[1].findings[0].message = "Translated warning".into();
    r.validate(&req, &client.identity, MIXED)?;
    req.settings.output_dir = root.path().join("destination");
    assert_eq!(r.semantic_id()?, r.report_id);
    let old = r.clone();
    r.pages[1].findings[0].element = Some(100);
    assert_ne!(r.semantic_id()?, r.report_id);
    let mut changed = old.clone();
    changed.profile.policy.clock_unix_ms = Some(42);
    assert_ne!(changed.semantic_id()?, old.report_id);
    for invalid in 0..8 {
        let mut broken = old.clone();
        let p = &mut broken.pages[1];
        match invalid {
            0 => p.findings[0].code = "unknown".into(),
            1 => p.findings[0].severity = FindingSeverity::Info,
            2 => p.summary.outside_barcodes = 0,
            3 => p.summary.omitted = usize::MAX,
            4 => p.findings[0].bytes = Some(0..MIXED.len() + 1),
            5 => p.findings[0].page = 1,
            6 => p.findings[1].declaration = Some("different".into()),
            _ => p.geometry.width_dots += 1,
        }
        broken.report_id = broken.semantic_id()?;
        assert!(
            broken.validate(&req, &client.identity, MIXED).is_err(),
            "case {invalid}"
        );
    }
    req.output = JobOutput::Render;
    let mut fake = JobReplyV2::Ready {
        report: old.clone(),
        artifacts: old.artifacts(req.output),
    };
    assert!(fake.validate(&req, &client.identity, MIXED).is_err());
    req.expected_report_id = Some(old.report_id.clone());
    fake.validate(&req, &client.identity, MIXED)?;
    if let JobReplyV2::Ready { artifacts, .. } = &mut fake {
        artifacts[0] = "../escape".into();
    }
    assert!(fake.validate(&req, &client.identity, MIXED).is_err());
    Ok(())
}

#[test]
fn partial_barcode_evidence_must_intersect_the_printable_area() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (client, req) = fixture(root.path(), MIXED)?;
    let mut report = client.job_v2(&req, None)?.report()?.clone();
    let page = &mut report.pages[1];
    let symbol = page
        .findings
        .iter_mut()
        .find(|f| f.kind == Some(ElementKind::Barcode))
        .unwrap();
    assert_eq!(symbol.visibility, Some(Visibility::Outside));
    // Simulate a broken adapter that changed the classification and all
    // the counts, but whose own ink bounds still lie beyond the page.
    symbol.visibility = Some(Visibility::Partial);
    symbol.code = "media.clipped".into();
    symbol.evidence = Some(Evidence::Ink);
    for counts in [&mut page.summary, &mut report.summary] {
        counts.outside -= 1;
        counts.outside_barcodes -= 1;
        counts.partial += 1;
        counts.partial_barcodes += 1;
    }
    report.report_id = report.semantic_id()?;
    assert!(report.validate(&req, &client.identity, MIXED).is_err());
    Ok(())
}

#[test]
fn actual_health_check_negotiates_the_additive_extension() -> Result<()> {
    let mut identity = engine::health_check(
        Path::new(env!("CARGO_BIN_EXE_labelize-studio-engine")),
        &AtomicBool::new(false),
    )?;
    assert!(identity.supports_diagnostics_v2());
    assert!(identity.supports_diagnostics_v3());
    assert!(identity.supports_template_binding());
    let mut broken = identity.clone();
    broken.capabilities.retain(|v| v != DIAGNOSTICS_V2);
    assert!(broken.validate().is_err());
    let mut broken = identity.clone();
    broken.capabilities.retain(|v| v != DIAGNOSTICS_V3);
    assert!(broken.validate().is_err());
    assert!(identity.supports_diagnostics_v4());
    assert!(identity.supports_field_origins());
    assert!(identity.supports_design_output());
    assert!(identity.supports_bound_output());
    assert!(identity.supports_template_export());
    assert!(identity.supports_device_feedback());
    for cap in [DEVICE_CAPABILITIES_V1, BOUND_OUTPUT] {
        let mut partial = identity.clone();
        partial.capabilities.retain(|c| c != cap);
        assert!(partial.validate().is_err());
    }
    identity.capabilities.retain(|c| c != DEVICE_FEEDBACK_V1);
    identity.validate()?;
    assert!(!identity.supports_device_feedback());
    identity
        .capabilities
        .retain(|v| !matches!(v.as_str(), DESIGN_OUTPUT | BOUND_OUTPUT | TEMPLATE_EXPORT));
    identity.validate()?;
    assert!(!identity.supports_design_output());
    identity.capabilities.retain(|v| v != DIAGNOSTICS_V4);
    assert!(identity.validate().is_err());
    assert!(!identity.supports_field_origins());
    identity.capabilities.retain(|v| v != BIND_TEMPLATE_V4);
    assert!(identity.validate().is_err());
    identity.capabilities.retain(|v| v != JOB_REASONS_V1);
    assert!(!identity.supports_diagnostics_v4());
    // A diagnostics-only v3 engine must still be usable without the new operation.
    identity.capabilities.retain(|v| v != BIND_TEMPLATE_V3);
    identity.validate()?;
    assert!(identity.supports_diagnostics_v3());
    assert!(!identity.supports_template_binding());
    assert!(identity.supports_declared_copies());
    identity.capabilities.retain(|v| v != DECLARED_COPIES);
    identity.validate()?;
    assert!(!identity.supports_declared_copies());
    identity.capabilities.retain(|v| v != DIAGNOSTICS_V3);
    identity.validate()?;
    assert!(!identity.supports_diagnostics_v3());
    identity.capabilities.retain(|v| v != DIAGNOSTICS_V2);
    identity.validate()?;
    assert!(identity.supports_jobs());
    assert!(!identity.supports_diagnostics_v2());
    identity.capabilities = CAPABILITIES
        .iter()
        .copied()
        .chain([DIAGNOSTICS_V2])
        .map(str::to_owned)
        .collect();
    assert!(identity.validate().is_err());
    Ok(())
}

#[test]
fn scaled_png_and_vector_pdf_keep_mixed_page_geometry() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (client, mut req) = fixture(
        root.path(),
        b"N\nq384\nQ256,24\nLO10,10,80,24\nP1\nN\nq640\nLO24,4,12,12\nP1\n",
    )?;
    req.settings.job_policy.paper = PaperMode::Follow;
    req.output = JobOutput::Render;
    req.settings.render_mode = RenderMode::Vector;
    req.settings.png_scale = 2;
    let png = client.job_v2(&req, None)?;
    let pages = &png.report()?.pages;
    assert_eq!(
        (pages[0].width, pages[1].width, pages[1].height),
        (768, 1280, 512)
    );
    req.settings.format = OutputFormat::Pdf;
    req.output = JobOutput::VectorPdf;
    req.directory = root.path().join("pdf");
    let pdf = client.job_v2(&req, None)?;
    assert_ne!(pdf.report()?.report_id, png.report()?.report_id);
    assert_eq!(
        pdf.report()?.pages[1].geometry.height_source,
        MediaSource::Inherited
    );
    let document = lopdf::Document::load(req.directory.join("output.pdf"))?;
    assert_eq!(document.get_pages().len(), 2);
    Ok(())
}

#[cfg(unix)]
#[test]
fn advertising_v2_without_implementing_it_cannot_pass_activation() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("adapter");
    let binary = env!("CARGO_BIN_EXE_labelize-studio-engine");
    std::os::unix::fs::symlink(binary, temp.path().join("engine"))?;
    // A parallel subprocess can briefly inherit a freshly written
    // executable before exec, causing ETXTBSY. Never open this fixture
    // for writing during the test run.
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/reject-v2.sh");
    std::os::unix::fs::symlink(fixture, &path)?;
    assert!(engine::inspect(&path)?.supports_diagnostics_v2());
    assert!(engine::health_check(&path, &AtomicBool::new(false)).is_err());
    Ok(())
}

#[test]
fn a_late_missing_symbol_and_all_ignored_declarations_survive_serialization() -> Result<()> {
    let root = tempfile::tempdir()?;
    let data = format!(
        "N\nq640\nQabc,24\nQbad,0\nQ320,24\n{}B520,30,0,1,2,2,50,N,\"A123\"\nP1\n",
        "LO470,1,20,4\n".repeat(64)
    );
    let (client, mut req) = fixture(root.path(), data.as_bytes())?;
    req.output = JobOutput::Render;
    let result = client.job_v2(&req, None)?;
    let r = result.report()?;
    let p = &r.pages[0];
    assert_eq!(p.findings.len(), 64);
    assert_eq!((p.summary.omitted, p.summary.outside_barcodes), (3, 1));
    assert_eq!(p.findings[0].declaration.as_deref(), Some("Qabc,24"));
    assert_eq!(p.findings[1].declaration.as_deref(), Some("Qbad,0"));
    assert!(!req.directory.exists());
    Ok(())
}

#[test]
fn host_and_adapter_preserve_both_physical_pdf_page_sizes() -> Result<()> {
    use labelize_printer_core::{output, Store};
    let root = tempfile::tempdir()?;
    let paths = AppPaths::new(root.path().join("profile"))?;
    let store = Store::open(paths.clone())?;
    let source = root.path().join("mixed.epl");
    fs::write(
        &source,
        b"N\nq384\nQ256,24\nLO10,10,80,24\nP1\nN\nq640\nLO24,4,12,12\nP1\n",
    )?;
    for mode in [RenderMode::Raster, RenderMode::Vector] {
        let mut settings = Settings {
            output_dir: root.path().join("out"),
            format: OutputFormat::Pdf,
            dpmm: 8,
            render_mode: mode,
            png_scale: 2,
            ..Default::default()
        };
        settings.job_policy.paper = PaperMode::Follow;
        let job = store.import_document(&source, "two sizes", DocumentKind::Epl, settings)?;
        let receipt = output::render_job(&paths, &job)?;
        assert_eq!((receipt.files.len(), receipt.page_count), (1, 2));
        let saved = store.job(&job.id)?;
        let report = store.job_report(&saved.id, saved.lifecycle.revision)?;
        let doc = lopdf::Document::load(&receipt.files[0])?;
        assert_eq!(doc.get_pages().len(), 2);
        for (n, id) in doc.get_pages() {
            let page = &report.pages[n as usize - 1];
            let mm = if n == 1 { 48. } else { 80. };
            assert_eq!((page.width, page.height), ((mm * 8.) as u32, 256));
            let media = doc.get_dictionary(id)?.get(b"MediaBox")?.as_array()?;
            for (axis, expected) in [(2, mm), (3, 32.)] {
                let actual = f64::from(media[axis].as_float()?) * 25.4 / 72.;
                assert!(
                    (actual - expected).abs() < 0.001,
                    "{mode:?} page {n} {actual}mm"
                );
            }
        }
    }
    Ok(())
}
