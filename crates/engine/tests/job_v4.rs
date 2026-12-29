//! Exercise the negotiated protocol using a real standalone engine.
use anyhow::Result;
use labelize_printer_core::{
    document::{DocumentKind, PreviewRequest},
    engine::{protocol::*, Client},
    AppPaths, OutputFormat, RenderMode, Settings,
};
use std::{fs, path::Path};

const JOB: &[u8] = b"N\nq384\nQ256,24\nLO110,60,32,40\nB60,60,0,1,2,4,40,N,\"ABC123\"\nP2,2\n";
const NORMAL: &[u8] = b"N\nq384\nQ256,24\nB60,60,0,1,2,4,40,N,\"ABC123\"\nP1\n";

fn pair(root: &Path) -> Result<(Client, JobRequestV2)> {
    let client = Client::new(&AppPaths::new(root.join("app"))?)?;
    assert!(client.identity.supports_diagnostics_v4());
    let input = root.join("label.epl");
    fs::write(&input, JOB)?;
    Ok((
        client,
        JobRequestV2 {
            input,
            directory: root.join("private"),
            kind: DocumentKind::Epl,
            output: JobOutput::Inspect,
            expected_report_id: None,
            settings: Settings {
                format: OutputFormat::Png,
                width_mm: 60.,
                height_mm: 40.,
                output_dir: root.join("out"),
                job_policy: JobPolicy {
                    paper: PaperMode::Follow,
                    clock_unix_ms: Some(0),
                    declared_copies: true,
                },
                ..Default::default()
            },
        },
    ))
}

#[test]
fn all_backends_withhold_damage_bind_approval_and_write_exactly_one_batch() -> Result<()> {
    for (format, mode) in [
        (OutputFormat::Png, RenderMode::Raster),
        (OutputFormat::Png, RenderMode::Vector),
        (OutputFormat::Pdf, RenderMode::Raster),
        (OutputFormat::Pdf, RenderMode::Vector),
    ] {
        let dir = tempfile::tempdir()?;
        let (client, mut req) = pair(dir.path())?;
        req.settings.format = format;
        req.settings.render_mode = mode;
        let observed = client.job_v4(&req, None)?;
        let r = observed.report()?;
        assert_eq!(r.version, 4);
        assert_eq!(r.missing_barcodes(), 0);
        assert_eq!(r.damaged_barcodes(), 4);
        assert_eq!(r.summary.warnings, 0);
        assert!(r.has_warnings());
        assert!(!req.directory.exists());
        for (i, p) in r.quality.as_ref().unwrap().pages.iter().enumerate() {
            assert_eq!(
                (p.format, p.copy, p.copies, p.damaged_barcodes),
                (1, i + 1, 4, 1)
            );
            let [QualityFinding::Occluded(f)] = &p.findings[..] else {
                panic!("{p:?}")
            };
            assert_eq!(f.intersection_dots, Some([110, 60, 142, 100]));
            assert!(f.changed_dots > 0);
            assert!(JOB[f.bytes.clone().unwrap()].starts_with(b"B60,60"));
        }
        req.output = JobOutput::Preview;
        let preview = client.job_v4(&req, None)?;
        assert_eq!(preview.report()?, r);
        assert_eq!(fs::read_dir(&req.directory)?.count(), 4);
        req.directory = dir.path().join("export");
        req.output = if format == OutputFormat::Pdf && mode == RenderMode::Vector {
            JobOutput::VectorPdf
        } else {
            JobOutput::Render
        };
        assert!(matches!(
            client.job_v4(&req, None)?,
            JobReplyV2::Analyzed {
                reason: AnalysisReason::Findings,
                ..
            }
        ));
        assert!(!req.directory.exists());
        req.expected_report_id = Some(r.report_id.clone());
        fs::write(&req.input, NORMAL)?;
        assert!(matches!(
            client.job_v4(&req, None)?,
            JobReplyV2::Analyzed {
                reason: AnalysisReason::Changed,
                ..
            }
        ));
        assert!(!req.directory.exists());
        fs::write(&req.input, JOB)?;
        let JobReplyV2::Ready { report, artifacts } = client.job_v4(&req, None)? else {
            panic!()
        };
        assert_eq!(report, *r);
        assert_eq!(
            artifacts.len(),
            if req.output == JobOutput::VectorPdf {
                1
            } else {
                4
            }
        );
        assert_eq!(fs::read_dir(&req.directory)?.count(), artifacts.len());
        assert!(client.job_v4(&req, None).is_err(), "artifact reuse");
    }
    Ok(())
}

#[test]
fn all_older_operations_refuse_damage_without_an_artifact() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (client, mut req) = pair(dir.path())?;
    req.settings.job_policy.declared_copies = false;
    for output in [
        JobOutput::Preview,
        JobOutput::Inspect,
        JobOutput::Render,
        JobOutput::VectorPdf,
    ] {
        if output == JobOutput::VectorPdf {
            req.settings.format = OutputFormat::Pdf;
            req.settings.render_mode = RenderMode::Vector;
        }
        req.output = output;
        let v1 = client
            .render_job(&JobRequest {
                input: req.input.clone(),
                directory: req.directory.clone(),
                kind: req.kind,
                settings: req.settings.clone(),
                policy: req.settings.job_policy,
                output,
            })
            .unwrap_err()
            .downcast::<JobFailure>()?;
        assert_eq!(v1.code, "job.invalid");
        for result in [client.job_v2(&req, None)?, client.job_v3(&req, None)?] {
            let JobReplyV2::Rejected { failure } = result else {
                panic!("{result:?}")
            };
            assert_eq!(
                (failure.code.as_str(), failure.page),
                ("job.invalid", Some(1))
            );
            assert!(!failure.message.contains("ABC123"));
        }
        assert!(!req.directory.exists());
    }
    let preview = dir.path().join("preview.json");
    fs::write(
        &preview,
        serde_json::to_vec(&PreviewRequest {
            input: req.input.clone(),
            kind: req.kind,
            settings: req.settings.clone(),
            template: None,
        })?,
    )?;
    let pdf = dir.path().join("legacy.pdf");
    for operation in [
        Operation::Render {
            input: req.input.clone(),
            kind: req.kind,
            settings: req.settings.clone(),
            directory: req.directory.clone(),
        },
        Operation::VectorPdf {
            input: req.input.clone(),
            kind: req.kind,
            settings: req.settings.clone(),
            output: pdf.clone(),
        },
        Operation::Preview {
            request: preview,
            directory: req.directory.clone(),
        },
    ] {
        assert!(client.call(operation, None).is_err());
        assert!(!req.directory.exists() || fs::read_dir(&req.directory)?.next().is_none());
        assert!(!pdf.exists());
    }
    fs::write(&req.input, NORMAL)?;
    for reply in [client.job_v2(&req, None)?, {
        fs::remove_dir_all(&req.directory)?;
        client.job_v3(&req, None)?
    }] {
        assert!(reply.report()?.quality.is_none());
        assert!(serde_json::to_value(reply.report()?)?
            .get("quality")
            .is_none());
    }
    Ok(())
}

#[test]
fn unknown_downgraded_or_inconsistent_quality_fails_even_after_rehashing() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut client, req) = pair(dir.path())?;
    let reply = client.job_v4(&req, None)?;
    let r = reply.report()?;
    for corrupt in [
        |q: &mut QualityReport| q.version = 0,
        |q: &mut QualityReport| {
            q.pages.remove(1);
        },
        |q: &mut QualityReport| q.pages[1].copy = 1,
        |q: &mut QualityReport| q.pages[1].source_bytes.start = usize::MAX,
        |q: &mut QualityReport| q.pages[2].checked_barcodes = 0,
        |q: &mut QualityReport| q.pages[1].findings.clear(),
        |q: &mut QualityReport| q.pages[3].damaged_barcodes = 0,
        |q: &mut QualityReport| q.warnings = 0,
        |q: &mut QualityReport| q.damaged_barcodes = 0,
        |q: &mut QualityReport| {
            if let QualityFinding::Occluded(f) = &mut q.pages[0].findings[0] {
                f.changed_dots = u64::MAX
            }
        },
        |q: &mut QualityReport| {
            if let QualityFinding::Occluded(f) = &mut q.pages[0].findings[0] {
                f.other_element = Some(f.element)
            }
        },
        |q: &mut QualityReport| {
            if let QualityFinding::Occluded(f) = &mut q.pages[0].findings[0] {
                f.affected_dots = [0, 0, 1024, 1]
            }
        },
        |q: &mut QualityReport| {
            if let QualityFinding::Occluded(f) = &mut q.pages[0].findings[0] {
                f.bytes = Some(0..usize::MAX)
            }
        },
    ] {
        let mut bad = r.clone();
        corrupt(bad.quality.as_mut().unwrap());
        bad.report_id = bad.semantic_id()?;
        assert!(bad
            .validate_for(Diagnostics::V4, &req, &client.identity, JOB)
            .is_err());
    }
    let mut wire = serde_json::to_value(r)?;
    wire["quality"]["pages"][0]["findings"][0]["code"] = "barcode.future".into();
    assert!(serde_json::from_value::<JobReportV2>(wire).is_err());
    let mut bad = r.clone();
    bad.quality = None;
    bad.report_id = bad.semantic_id()?;
    assert!(bad
        .validate_for(Diagnostics::V4, &req, &client.identity, JOB)
        .is_err());
    assert!(r
        .validate_for(Diagnostics::V3, &req, &client.identity, JOB)
        .is_err());
    client.identity.capabilities.retain(|c| c != DIAGNOSTICS_V4);
    assert!(client.job_v4(&req, None).is_err());
    assert!(!req.directory.exists());
    Ok(())
}

#[test]
fn approximation_and_margin_require_review_without_claiming_damage() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (client, mut req) = pair(dir.path())?;
    req.output = JobOutput::Render;
    for bytes in [
        &b"N\nb40,40,D,v,\"123\"\nP1\n"[..],
        b"N\nB60,60,0,1,2,4,40,N,\"ABC123\"\nLO262,60,4,5\nP1\n",
    ] {
        fs::write(&req.input, bytes)?;
        let JobReplyV2::Analyzed {
            report,
            reason: AnalysisReason::Findings,
        } = client.job_v4(&req, None)?
        else {
            panic!()
        };
        assert_eq!(
            (report.damaged_barcodes(), report.missing_barcodes()),
            (0, 0)
        );
        assert!(report.has_warnings());
        assert!(!req.directory.exists());
    }
    Ok(())
}
