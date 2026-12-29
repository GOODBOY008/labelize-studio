//! Job integrity must survive the real protocol boundary, including when a
//! report has been rehashed after changing one of its critical facts.
use anyhow::Result;
use labelize_printer_core::{
    document::DocumentKind,
    engine::{protocol::*, Client},
    AppPaths, OutputFormat, Settings,
};
use std::{fs, path::Path};

const BAD: &str = "^FO30,30^B7N,5,2,3,3,Y^FD344566700123456789012345678901234567890123456789^FS";
const TEXT: &str = "^FO60,220^A0N,42,42^FDVisible text^FS";

fn batch(extra: &str) -> Vec<u8> {
    format!("^XA^BY2,3,84{TEXT}^XZ^XA^BY2,3,84{BAD}{extra}^PQ2^XZ^XA^BY2,3,84^FO30,30^B7N,5,2,,,Y^FD344566700123456789012345678901234567890123456789^FS{TEXT}^XZ").into_bytes()
}

fn fixture(root: &Path, data: &[u8]) -> Result<(Client, JobRequestV2)> {
    let client = Client::new(&AppPaths::new(root.join("app"))?)?;
    let input = root.join("input.zpl");
    fs::write(&input, data)?;
    Ok((
        client,
        JobRequestV2 {
            input,
            directory: root.join("private"),
            output: JobOutput::Inspect,
            kind: DocumentKind::Zpl,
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
        },
    ))
}

#[test]
fn template_binding_requires_its_own_capability_and_returns_no_rendered_pages() -> Result<()> {
    use labelize_printer_core::{
        design::TemplateLanguage,
        document::{PreviewRequest, TemplateRecord, TemplateReport, FILLED_JOB, TEMPLATE_REPORT},
    };
    let root = tempfile::tempdir()?;
    let template =
        b"^XA\n^CI28\n^FXLabelize field text^FS\n^FO5,5^A0N,30,30^FH^FD{{order}}^FS\n^XZ";
    let (mut client, mut job) = fixture(root.path(), template)?;
    let request = root.path().join("fill.json");
    let directory = root.path().join("binding");
    let operation = || Operation::BindTemplateV3 {
        request: request.clone(),
        directory: directory.clone(),
    };
    fs::write(
        &request,
        serde_json::to_vec(&PreviewRequest {
            input: job.input.clone(),
            kind: job.kind,
            settings: job.settings.clone(),
            template: Some(TemplateRecord {
                language: TemplateLanguage::Zpl,
                values: [("order".into(), "ORDER".into())].into(),
            }),
        })?,
    )?;

    let full = client.identity.clone();
    client
        .identity
        .capabilities
        .retain(|v| v != BIND_TEMPLATE_V3);
    assert!(client.identity.supports_diagnostics_v3());
    assert!(client.call(operation(), None).is_err());
    assert!(!directory.exists());

    client.identity = full;
    assert_eq!(client.call(operation(), None)?, true);
    let report: TemplateReport =
        serde_json::from_slice(&fs::read(directory.join(TEMPLATE_REPORT))?)?;
    assert_eq!(report.fields, ["order"]);
    assert!(report.problems.is_empty());
    job.input = directory.join(FILLED_JOB);
    let filled = fs::read(&job.input)?;
    assert_ne!(filled, template);
    assert_eq!(fs::read_dir(directory)?.count(), 2);
    let inspected = client.job_v3(&job, None)?;
    assert_eq!(
        inspected.report()?.input_sha256,
        JobReportV2::input_digest(&filled)
    );
    Ok(())
}

#[test]
fn strict_transport_withholds_affected_copies_and_preserves_v2_rejection() -> Result<()> {
    let root = tempfile::tempdir()?;
    let bytes = batch(TEXT);
    let (client, mut req) = fixture(root.path(), &bytes)?;
    assert!(
        matches!(client.job_v2(&req, None)?, JobReplyV2::Rejected { failure } if failure.code == "job.invalid" && failure.integrity.is_none())
    );
    let inspect = client.job_v3(&req, None)?;
    let report = inspect.report()?;
    assert!(report.complete && report.version == 3);
    assert_eq!(report.summary.warnings, 0);
    let facts = report.integrity.as_ref().unwrap();
    assert_eq!(
        (
            facts.expected_pages,
            facts.capacity_barcodes,
            facts.capacity_fields
        ),
        (4, 2, 1)
    );
    assert_eq!(facts.pages[1].omissions[0].bytes, 72..140);
    assert_eq!(facts.pages[2].copy, 2);
    assert!(inspect.validate(&req, &client.identity, &bytes).is_err());
    assert!(!req.directory.exists());

    req.output = JobOutput::Render;
    assert!(matches!(
        client.job_v3(&req, None)?,
        JobReplyV2::Analyzed {
            reason: AnalysisReason::Findings,
            ..
        }
    ));
    req.expected_report_id = Some("a".repeat(64));
    assert!(matches!(
        client.job_v3(&req, None)?,
        JobReplyV2::Analyzed {
            reason: AnalysisReason::Changed,
            ..
        }
    ));
    assert!(!req.directory.exists());

    req.output = JobOutput::Preview;
    req.expected_report_id = None;
    req.directory = root.path().join("preview");
    let preview = client.job_v3(&req, None)?;
    assert_eq!(preview.report()?, report);
    req.output = JobOutput::Render;
    req.directory = root.path().join("render");
    req.expected_report_id = Some(report.report_id.clone());
    let ready = client.job_v3(&req, None)?;
    assert_eq!(ready.report()?, report);
    assert_eq!(fs::read_dir(&req.directory)?.count(), 4);
    for page in 1..=4 {
        let name = format!("page-{page}.png");
        assert_eq!(
            fs::read(req.directory.join(&name))?,
            fs::read(root.path().join("preview").join(name))?
        );
    }
    Ok(())
}

#[test]
fn capacity_loss_without_ink_and_missing_terminators_never_return_files() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (client, mut req) = fixture(root.path(), &batch(""))?;
    for output in [JobOutput::Preview, JobOutput::Inspect, JobOutput::Render] {
        req.output = output;
        let JobReplyV2::Rejected { failure } = client.job_v3(&req, None)? else {
            panic!("lost pages escaped")
        };
        assert_eq!(failure.code, "job.page_loss");
        assert_eq!(failure.bytes, Some(72..140));
        let context = failure.integrity.unwrap();
        assert_eq!(context.format_bytes, Some(52..147));
        assert_eq!(context.missing_pages, [2, 3]);
        assert_eq!(context.affected_copies, [1, 2]);
        assert!(!req.directory.exists());
    }
    let mut input = batch(TEXT);
    let start = input.len();
    input.extend(b"^XA^FDunfinished^FS");
    fs::write(&req.input, &input)?;
    let JobReplyV2::Rejected { failure } = client.job_v3(&req, None)? else {
        panic!()
    };
    assert_eq!(failure.code, "job.incomplete");
    assert_eq!(failure.page, Some(5));
    assert_eq!(failure.bytes, Some(input.len()..input.len()));
    let context = failure.integrity.unwrap();
    assert_eq!(context.format_start, Some(start));
    assert_eq!(context.expected_terminator.as_deref(), Some("^XZ"));
    assert!(!req.directory.exists());
    Ok(())
}

#[test]
fn reject_missing_or_inconsistent_evidence_even_if_rehashed() -> Result<()> {
    let root = tempfile::tempdir()?;
    let bytes = batch(&format!("{TEXT}^FO700,1^BCN,30,N,N,N^FDABC^FS"));
    let (client, req) = fixture(root.path(), &bytes)?;
    let inspected = client.job_v3(&req, None)?;
    let report = inspected.report()?;
    assert_eq!(report.missing_barcodes(), 4);
    let edits: &[fn(&mut IntegrityReport)] = &[
        |i| i.version = 2,
        |i| i.input_complete = false,
        |i| i.expected_pages = 3,
        |i| i.actual_pages = 3,
        |i| i.pages.swap(0, 1),
        |i| i.pages[1].copy = 2,
        |i| i.pages[1].remaining_ink = None,
        |i| i.pages[1].source_bytes.end -= 1,
        |i| i.pages[1].omissions[0].reason = "unknown".into(),
        |i| i.pages[1].omissions[0].bytes = 1..usize::MAX,
        |i| i.pages[1].omissions.clear(),
        |i| i.capacity_fields += 1,
        |i| i.outside_barcodes -= 1,
        |i| i.missing_barcodes = usize::MAX,
        |i| i.details_complete = false,
    ];
    for edit in edits {
        let mut changed = report.clone();
        edit(changed.integrity.as_mut().unwrap());
        changed.report_id = changed.semantic_id()?;
        assert_ne!(changed.report_id, report.report_id);
        assert!(changed
            .validate_for(Diagnostics::V3, &req, &client.identity, &bytes)
            .is_err());
    }
    let mut untrusted = serde_json::to_value(report)?;
    untrusted["integrity"]["pages"][1]["new_loss"] = true.into();
    assert!(serde_json::from_value::<JobReportV2>(untrusted).is_err());
    let mut legacy = report.clone();
    legacy.integrity = None;
    legacy.version = 2;
    legacy.report_id = legacy.semantic_id()?;
    assert!(legacy
        .validate_for(Diagnostics::V3, &req, &client.identity, &bytes)
        .is_err());
    Ok(())
}

#[test]
fn declared_copies_require_a_capable_engine_and_fresh_decision() -> Result<()> {
    let root = tempfile::tempdir()?;
    let data = b"N\nq384\nQ256,24\nLO16,16,80,24\nP2,2\n";
    let (mut client, mut req) = fixture(root.path(), data)?;
    req.kind = DocumentKind::Epl;
    req.settings.job_policy.paper = PaperMode::Follow;
    let ordinary = client.job_v3(&req, None)?;
    let old = ordinary.report()?;
    assert_eq!(old.pages.len(), 1);
    let json = serde_json::to_string(&req.settings.job_policy)?;
    assert!(!json.contains("declared_copies"));
    req.settings.job_policy.declared_copies = true;
    let expanded = client.job_v3(&req, None)?;
    let job = expanded.report()?;
    assert_ne!(job.report_id, old.report_id);
    assert_eq!(job.pages.len(), 4);
    for (n, page) in job.pages.iter().enumerate() {
        assert_eq!((page.format, page.copy, page.copies), (1, n + 1, 4));
        assert_eq!((page.width, page.height), (384, 256));
    }
    req.output = JobOutput::Render;
    req.expected_report_id = Some(old.report_id.clone());
    assert!(matches!(
        client.job_v3(&req, None)?,
        JobReplyV2::Analyzed { .. }
    ));
    assert!(!req.directory.exists());
    assert!(client.job_v2(&req, None).is_err());
    client
        .identity
        .capabilities
        .retain(|s| s != DECLARED_COPIES);
    assert!(client.job_v3(&req, None).is_err());
    assert!(!req.directory.exists());
    Ok(())
}

#[test]
fn cpcl_parameter_loss_is_rejected_before_any_prefix_is_rendered() -> Result<()> {
    let root = tempfile::tempdir()?;
    let page = "! 0 200 200 320 1\r\nTEXT 0 0 20 24 A\r\nPRINT\r\n";
    let data =
        format!("{page}! 0 200 200 320 1\r\nBARCODE 128 2 5 60 30 80 ABC123\r\nPRINT\r\n{page}");
    let (client, mut req) = fixture(root.path(), data.as_bytes())?;
    req.kind = DocumentKind::Cpcl;
    for output in [JobOutput::Inspect, JobOutput::Preview, JobOutput::Render] {
        req.output = output;
        let JobReplyV2::Rejected { failure } = client.job_v3(&req, None)? else {
            panic!("accepted incomplete output")
        };
        assert_eq!(failure.code, "job.invalid");
        assert_eq!(failure.page, Some(2));
        assert_eq!(
            &data[failure.bytes.unwrap()],
            "BARCODE 128 2 5 60 30 80 ABC123"
        );
        assert!(!req.directory.exists());
    }
    Ok(())
}
