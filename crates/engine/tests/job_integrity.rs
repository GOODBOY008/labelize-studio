//! An independently upgraded engine must also protect hosts that predate
//! diagnostic reports. Use the real binary and keep all output private.
use anyhow::Result;
use labelize_printer_core::{
    document::{DocumentKind, PreviewRequest},
    engine::{protocol::*, Client},
    AppPaths, OutputFormat, RenderMode, Settings,
};
use std::{fs, path::Path};

const PAGE: &str = "^XA^PW480^LL320^FO10,10^GB30,20,20^FS^XZ";
const FIELD: &str = "^B7N,5,2,3,3,Y^FD344566700123456789012345678901234567890123456789^FS";

fn batch() -> String {
    format!("{PAGE}^XA^FO30,30{FIELD}^PQ2^XZ{PAGE}")
}

fn fixture(base: &Path) -> Result<(Client, JobRequestV2)> {
    let client = Client::new(&AppPaths::new(base.join("app"))?)?;
    let input = base.join("batch.zpl");
    fs::write(&input, batch())?;
    let request = JobRequestV2 {
        input,
        directory: base.join("result"),
        kind: DocumentKind::Zpl,
        settings: Settings {
            output_dir: base.join("out"),
            width_mm: 60.,
            height_mm: 40.,
            format: OutputFormat::Png,
            dpmm: 8,
            job_policy: JobPolicy {
                paper: PaperMode::Fixed,
                clock_unix_ms: Some(0),
                declared_copies: false,
            },
            ..Default::default()
        },
        output: JobOutput::Inspect,
        expected_report_id: None,
    };
    Ok((client, request))
}

#[test]
fn legacy_render_preview_and_vector_pdf_never_write_a_partial_batch() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (client, request) = fixture(root.path())?;
    let JobRequestV2 {
        input,
        kind,
        mut settings,
        directory,
        ..
    } = request;
    settings.job_policy = JobPolicy::default();
    let preview = root.path().join("preview.json");
    fs::write(
        &preview,
        serde_json::to_vec(&PreviewRequest {
            input: input.clone(),
            kind,
            settings: settings.clone(),
            template: None,
        })?,
    )?;
    let raster = Operation::Render {
        input: input.clone(),
        kind,
        settings: settings.clone(),
        directory: directory.clone(),
    };
    settings.format = OutputFormat::Pdf;
    settings.render_mode = RenderMode::Vector;
    let pdf = root.path().join("batch.pdf");
    for op in [
        raster,
        Operation::Preview {
            request: preview,
            directory: directory.clone(),
        },
        Operation::VectorPdf {
            input,
            kind,
            settings,
            output: pdf.clone(),
        },
    ] {
        let error = client.call(op, None).unwrap_err();
        assert_eq!(
            format!("{error:#}").matches("PDF417").count(),
            1,
            "{error:#}"
        );
        assert!(!pdf.exists());
        assert!(!directory.exists() || fs::read_dir(&directory)?.next().is_none());
    }
    Ok(())
}

#[test]
fn job_operations_reject_missing_copies_with_matching_source_locations() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (client, mut request) = fixture(root.path())?;
    let start = PAGE.len() + "^XA^FO30,30".len();
    for output in [
        JobOutput::Inspect,
        JobOutput::Preview,
        JobOutput::Render,
        JobOutput::VectorPdf,
    ] {
        request.output = output;
        if output == JobOutput::VectorPdf {
            request.settings.format = OutputFormat::Pdf;
            request.settings.render_mode = RenderMode::Vector;
        }
        let v1 = client
            .render_job(&JobRequest {
                input: request.input.clone(),
                directory: request.directory.clone(),
                settings: request.settings.clone(),
                kind: request.kind,
                policy: request.settings.job_policy,
                output,
            })
            .unwrap_err()
            .downcast::<JobFailure>()?;
        let JobReplyV2::Rejected { failure } = client.job_v2(&request, None)? else {
            panic!("approved incomplete {output:?}")
        };
        for err in [v1, failure] {
            assert_eq!(err.code, "job.invalid");
            assert_eq!(err.page, Some(2));
            assert_eq!(err.bytes, Some(start..start + FIELD.len()));
            assert!(err.message.contains("PDF417"));
            assert!(!err.message.contains("344566700123456789"));
        }
        assert!(!request.directory.exists());
    }
    Ok(())
}

#[test]
fn a_previous_report_cannot_authorize_capacity_loss_even_if_text_remains() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (client, mut req) = fixture(root.path())?;
    fs::write(&req.input, batch().replace(",3,3,Y", ",,,Y"))?;
    let checked = client.job_v2(&req, None)?;
    let report = checked.report()?;
    let copies = report
        .pages
        .iter()
        .map(|p| (p.format, p.copy, p.copies))
        .collect::<Vec<_>>();
    assert_eq!(copies, [(1, 1, 1), (2, 1, 2), (2, 2, 2), (3, 1, 1)]);
    req.output = JobOutput::Render;
    req.expected_report_id = Some(report.report_id.clone());
    fs::write(
        &req.input,
        format!("^XA^PW640^LL320{FIELD}^FO60,220^A0N,42,42^FDVisible text^FS^XZ"),
    )?;
    let JobReplyV2::Rejected { failure } = client.job_v2(&req, None)? else {
        panic!("accepted missing symbol")
    };
    assert_eq!(failure.code, "job.invalid");
    assert_eq!(failure.page, Some(1));
    assert!(!req.directory.exists());
    Ok(())
}
