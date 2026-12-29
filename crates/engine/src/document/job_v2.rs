//! Keep artifacts private and skip encoding entirely until the report matches.
use super::{job, read_input};
use crate::{
    engine::protocol::{Diagnostics, JobOutput, JobReplyV2, JobReportV2, JobRequestV2},
    paths::atomic_write,
    OutputFormat, RenderMode,
};
use anyhow::{ensure, Result};
use labelize::job::{
    prepare_with_integrity_and_copies, prepare_with_report, AnalysisTarget, CopyPolicy, Framing,
};
use std::fs;

pub fn render_job_v2(request: &JobRequestV2) -> Result<JobReplyV2> {
    run(request, Diagnostics::V2)
}

pub fn render_job_v3(request: &JobRequestV2) -> Result<JobReplyV2> {
    run(request, Diagnostics::V3)
}

fn run(request: &JobRequestV2, operation: Diagnostics) -> Result<JobReplyV2> {
    request.validate()?;
    let input = read_input(&request.input)?;
    let settings = &request.settings;
    ensure!(
        operation == Diagnostics::V3 || !settings.job_policy.declared_copies,
        "Declared copies require version 3 diagnostics"
    );
    let preview = request.output == JobOutput::Preview;
    let options = job::options(
        &input,
        request.kind,
        settings,
        settings.job_policy,
        if preview && operation == Diagnostics::V2 {
            Framing::Preview
        } else {
            Framing::Complete
        },
    )?;
    let target = AnalysisTarget {
        output: labelize::OutputOptions {
            mode: match settings.render_mode {
                RenderMode::Vector => labelize::OutputMode::Vector,
                RenderMode::Raster => labelize::OutputMode::Raster,
            },
            scale: settings.output_scale().into(),
            ..Default::default()
        },
        pdf: settings.format == OutputFormat::Pdf,
        antialias: settings.antialias,
        ..Default::default()
    };
    let (prepared, analysis, integrity) = match operation {
        Diagnostics::V2 => match prepare_with_report(&input, &options, &target) {
            Ok(checked) => {
                let (job, layout) = checked.into_parts();
                (job, layout, None)
            }
            Err(e) => {
                return Ok(JobReplyV2::Rejected {
                    failure: job::failure(e),
                })
            }
        },
        Diagnostics::V3 => match prepare_with_integrity_and_copies(
            &input,
            &options,
            &target,
            if settings.job_policy.declared_copies {
                CopyPolicy::Declared
            } else {
                CopyPolicy::Compatible
            },
        ) {
            Ok(checked) => {
                let (job, layout, evidence) = checked.into_parts();
                (
                    job,
                    layout,
                    Some(serde_json::from_value(serde_json::to_value(evidence)?)?),
                )
            }
            Err(e) => {
                let mut failure = job::failure(e.error);
                failure.integrity = Some(serde_json::from_value(serde_json::to_value(e.context)?)?);
                return Ok(JobReplyV2::Rejected { failure });
            }
        },
    };
    ensure!(analysis.version == 2, "Unsupported layout report");
    let engine = crate::identity();
    ensure!(
        analysis.language == prepared.language() && Some(analysis.language) == options.language,
        "Unexpected printer language"
    );
    // Use the SDK's typed wire fields directly. A new, unrecognized safety
    // fact must fail validation rather than disappear during conversion.
    let mut report = JobReportV2 {
        version: if integrity.is_some() { 3 } else { 2 },
        integrity,
        engine: engine.clone(),
        report_id: String::new(),
        input_sha256: JobReportV2::input_digest(&input),
        profile: request.profile(),
        complete: analysis.complete,
        pages: serde_json::from_value(serde_json::to_value(analysis.pages)?)?,
        summary: serde_json::from_value(serde_json::to_value(analysis.summary)?)?,
    };
    report.report_id = report.semantic_id()?;
    report.validate_for(operation, request, &engine, &input)?;
    if let Some(reason) = report.analysis_reason(request) {
        return Ok(JobReplyV2::Analyzed { report, reason });
    }
    let artifacts = report.artifacts(request.output);
    let dir = &request.directory;
    fs::create_dir_all(dir)?;
    ensure!(
        fs::symlink_metadata(dir)?.is_dir() && fs::read_dir(dir)?.next().is_none(),
        "Expected an empty private artifact directory"
    );
    match request.output {
        JobOutput::Render | JobOutput::Preview => {
            for (page, name) in prepared.pages().iter().zip(&artifacts) {
                atomic_write(&dir.join(name), &job::png(page, settings)?)?;
            }
        }
        JobOutput::VectorPdf => {
            atomic_write(&dir.join("output.pdf"), &job::pdf(&prepared, settings)?)?
        }
        JobOutput::Inspect => anyhow::bail!("Inspection cannot render files"),
    }
    Ok(JobReplyV2::Ready { report, artifacts })
}
