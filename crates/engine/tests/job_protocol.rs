use anyhow::Result;
use labelize_printer_core::{
    document::DocumentKind,
    engine::{
        self,
        protocol::{
            JobFailure, JobOutput, JobPolicy, JobRequest, MediaSource, Operation, PaperMode,
            CAPABILITIES,
        },
        Client,
    },
    AppPaths, OutputFormat, RenderMode, Settings,
};
use std::{fs, path::Path, sync::atomic::AtomicBool};

fn job(base: &Path) -> Result<(Client, JobRequest)> {
    let paths = AppPaths::new(base.join("state"))?;
    let input = base.join("input.epl");
    fs::write(
        &input,
        b"N\nq384\nQ256,24\nLO16,16,80,24\nP1\nq640\nLO4,4,12,12\nP1\n",
    )?;
    let request = JobRequest {
        input,
        directory: base.join("result"),
        kind: DocumentKind::Epl,
        settings: Settings {
            output_dir: base.join("out"),
            format: OutputFormat::Png,
            width_mm: 60.,
            height_mm: 40.,
            ..Settings::default()
        },
        policy: JobPolicy {
            paper: PaperMode::Follow,
            clock_unix_ms: Some(0),
            declared_copies: false,
        },
        output: JobOutput::Inspect,
    };
    let client = Client::new(&paths)?;
    assert!(client.identity.supports_jobs());
    Ok((client, request))
}

#[test]
fn old_operations_and_explicit_job_policies_coexist() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (client, mut req) = job(temp.path())?;
    let old = client.call(
        Operation::Render {
            input: req.input.clone(),
            kind: req.kind,
            settings: req.settings.clone(),
            directory: temp.path().join("legacy"),
        },
        None,
    )?;
    assert_eq!(old[0]["width_mm"], 60.0);
    assert_eq!(old[0]["height_mm"], 40.0);

    let inspect = client.render_job(&req)?;
    assert!(!req.directory.exists());
    assert_eq!(inspect.pages.len(), 2);
    assert_eq!(inspect.pages[1].height_source, MediaSource::Inherited);
    for output in [JobOutput::Preview, JobOutput::Render] {
        req.output = output;
        let report = client.render_job(&req)?;
        assert_eq!(report.pages[0].width_mm, 48.);
        assert_eq!(report.pages[0].height_mm, 32.);
        assert_eq!(
            image::image_dimensions(req.directory.join("page-1.png"))?,
            (384, 256)
        );
        assert_eq!(
            image::image_dimensions(req.directory.join("page-2.png"))?,
            (640, 256)
        );
    }
    req.settings.render_mode = RenderMode::Vector;
    req.settings.png_scale = 2;
    client.render_job(&req)?;
    assert_eq!(
        image::image_dimensions(req.directory.join("page-1.png"))?,
        (768, 512)
    );
    req.settings.format = OutputFormat::Pdf;
    req.output = JobOutput::VectorPdf;
    let report = client.render_job(&req)?;
    assert_eq!((report.pages[0].width, report.pages[0].height), (384, 256));
    let doc = lopdf::Document::load(req.directory.join("output.pdf"))?;
    let pages = doc.get_pages();
    assert_eq!(pages.len(), 2);
    let media = doc
        .get_dictionary(pages[&1])?
        .get(b"MediaBox")?
        .as_array()?;
    assert!((media[2].as_float()? as f64 - 48.0 * 72.0 / 25.4).abs() < 0.1);
    req.policy.paper = PaperMode::Fixed;
    let fixed = client.render_job(&req)?;
    assert!(fixed
        .pages
        .iter()
        .all(|p| p.width_mm == 60. && p.height_mm == 40.));
    assert_eq!(fixed.warnings().next().unwrap().code, "media.clip_risk");
    Ok(())
}

#[test]
fn fractional_media_uses_the_same_dot_boundary_on_both_sides() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (client, mut req) = job(temp.path())?;
    req.policy.paper = PaperMode::Fixed;
    req.output = JobOutput::Render;
    req.settings.width_mm = 48.000000001;
    let mut report = client.render_job(&req)?;
    assert_eq!(report.pages[0].width, 385);
    assert_eq!(
        image::image_dimensions(req.directory.join("page-1.png"))?.0,
        385
    );
    report.pages[0].width = 384;
    assert!(report.validate(&req).is_err());
    req.settings.width_mm = 48.;
    assert_eq!(client.render_job(&req)?.pages[0].width, 384);
    Ok(())
}

#[test]
fn fixed_recovery_is_explicit_and_malformed_content_still_fails() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (client, mut req) = job(temp.path())?;
    fs::write(&req.input, b"N\nQbad,24\nLO4,4,4,4\nP1\n")?;
    let failure = client
        .render_job(&req)
        .unwrap_err()
        .downcast::<JobFailure>()?;
    assert_eq!(failure.code, "media.invalid");
    req.policy.paper = PaperMode::Fixed;
    let fixed = client.render_job(&req)?;
    let warning = fixed.warnings().next().unwrap();
    assert_eq!(warning.code, "media.invalid_ignored");
    assert_eq!(warning.declaration.as_deref(), Some("Qbad,24"));
    let mut wrong = fixed.clone();
    wrong.policy.paper = PaperMode::Follow;
    assert!(wrong.validate(&req).is_err());
    let mut bad = fixed;
    bad.pages[0].file = Some("../other.png".into());
    assert!(bad.validate(&req).is_err());
    fs::write(&req.input, b"N\nQbad,24\nGW4,4,9,5,data\nP1\n")?;
    assert!(client.render_job(&req).is_err());
    fs::write(&req.input, b"N\nq384\nLO4,4,8,8\n")?;
    assert!(client.render_job(&req).is_err());
    req.output = JobOutput::Preview;
    assert!(client.render_job(&req).is_ok());
    Ok(())
}

#[test]
fn capabilities_are_optional_but_atomic() -> Result<()> {
    let mut identity = engine::health_check(
        Path::new(env!("CARGO_BIN_EXE_labelize-studio-engine")),
        &AtomicBool::new(false),
    )?;
    assert!(identity.supports_jobs());
    identity.capabilities.retain(|x| x != "job_media_v1");
    assert!(identity.validate().is_err());
    identity.capabilities = CAPABILITIES.iter().map(|s| s.to_string()).collect();
    identity.validate()?;
    assert!(!identity.supports_jobs());
    Ok(())
}

#[test]
fn acceptance_is_bound_to_one_exact_export_but_not_to_display_text() -> Result<()> {
    use labelize_printer_core::approval::Review;
    let temp = tempfile::tempdir()?;
    let (client, mut req) = job(temp.path())?;
    req.policy.paper = PaperMode::Fixed;
    req.settings.job_policy = req.policy;
    let mut report = client.render_job(&req)?;
    let digest = engine::hash(&req.input)?;
    let settings = &req.settings;
    let identity = &client.identity;
    let key = |id: &str,
               d: &str,
               s: &Settings,
               e: &engine::protocol::Identity,
               r: &engine::protocol::JobReport| {
        Review::from_report(id, d, s, e, r).unwrap().unwrap().key
    };
    let k = key("a", &digest, settings, identity, &report);
    assert_ne!(k, key("b", &digest, settings, identity, &report));
    assert_ne!(k, key("a", "different", settings, identity, &report));
    let mut other = identity.clone();
    other.revision += 1;
    assert_ne!(k, key("a", &digest, settings, &other, &report));
    let mut output = settings.clone();
    output.format = OutputFormat::Pdf;
    assert_ne!(k, key("a", &digest, &output, identity, &report));
    report.pages[1].warnings[0].message = "Localized wording".into();
    assert_eq!(k, key("a", &digest, settings, identity, &report));
    report.pages[1].width_mm += 1.;
    assert_ne!(k, key("a", &digest, settings, identity, &report));
    Ok(())
}
