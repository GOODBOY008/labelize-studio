//! The engine owns printer semantics. The host receives only bounded metadata
//! and private artifacts, never a Labelize AST.
use super::{check_input_format, read_input, DocumentKind};
use crate::{
    engine::protocol::{
        JobFailure, JobOutput, JobPage, JobPolicy, JobReply, JobReport, JobRequest, JobWarning,
        MediaSource, PaperMode,
    },
    paths::atomic_write,
    validate_media, OutputFormat, RenderMode, Settings, MAX_INPUT_BYTES, MAX_PAGES,
    MAX_PAGE_PIXELS,
};
use anyhow::{ensure, Result};
use labelize::job::{
    self, Framing, JobLimits, JobOptions, MediaPolicy, PreparedJob, PreparedPage, Severity, Source,
};
use std::{fs, path::PathBuf};

fn source(s: Source) -> MediaSource {
    match s {
        Source::Declared => MediaSource::Declared,
        Source::Inherited => MediaSource::Inherited,
        Source::Fallback => MediaSource::Fallback,
        Source::Fixed => MediaSource::Fixed,
    }
}

pub(super) fn options(
    bytes: &[u8],
    kind: DocumentKind,
    settings: &Settings,
    policy: JobPolicy,
    framing: Framing,
) -> Result<JobOptions> {
    settings.validate_for(Some(kind))?;
    check_input_format(bytes)?;
    let language = labelize::Language::from_name(kind.name())
        .ok_or_else(|| anyhow::anyhow!("Expected a printer-language job"))?;
    Ok(JobOptions {
        language: Some(language),
        dpmm: settings.dpmm,
        width_mm: settings.width_mm,
        height_mm: settings.height_mm,
        media: match policy.paper {
            PaperMode::Compatible => MediaPolicy::Compatible,
            PaperMode::Follow => MediaPolicy::Follow,
            PaperMode::Fixed => MediaPolicy::Fixed,
        },
        framing,
        clock_unix_ms: policy.clock_unix_ms,
        limits: JobLimits {
            input_bytes: MAX_INPUT_BYTES as usize,
            pages: MAX_PAGES,
            page_pixels: MAX_PAGE_PIXELS,
            output_pixels: MAX_PAGE_PIXELS,
        },
        ..Default::default()
    })
}

// Map the SDK failure once for both job protocols and for pre-job hosts.
// Formatting JobError's entire source chain repeats its display message.
pub(super) fn failure(error: job::JobError) -> JobFailure {
    let message = error.to_string();
    JobFailure {
        integrity: None,
        code: error.code.into(),
        page: error.page,
        bytes: error.bytes,
        message: message.chars().take(1024).collect(),
    }
}

pub(super) fn target(settings: &Settings) -> job::AnalysisTarget {
    job::AnalysisTarget {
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
    }
}

pub(super) fn requires_quality(
    page: usize,
    quality: Option<(&job::QualityPage, usize)>,
) -> JobFailure {
    let message=format!("Page {page} requires barcode or command review. Update Studio to review this job, or correct the original label.");
    JobFailure {
        code: "job.invalid".into(),
        page: Some(page),
        bytes: quality.map(|(p, _)| p.source_bytes.clone()),
        message,
        integrity: quality.map(|(p, total)| {
            Box::new(crate::engine::protocol::FailureContext {
                input_complete: true,
                expected_pages: Some(total),
                source_format: Some(p.format),
                format_start: Some(p.source_bytes.start),
                format_bytes: Some(p.source_bytes.clone()),
                ..Default::default()
            })
        }),
    }
}

pub(super) fn prepare(
    bytes: &[u8],
    kind: DocumentKind,
    settings: &Settings,
    policy: JobPolicy,
    preview: bool,
) -> Result<PreparedJob> {
    let framing = match (policy.paper, preview) {
        (PaperMode::Compatible, _) => Framing::Compatible,
        (_, true) => Framing::Preview,
        (_, false) => Framing::Complete,
    };
    let options = options(bytes, kind, settings, policy, framing)?;
    let (prepared, layout) =
        job::prepare_with_layout_guard(bytes, &options, &target(settings)).map_err(failure)?;
    if let Some(page) = layout
        .pages
        .iter()
        .find(|p| p.summary.outside_barcodes > 0 || p.summary.partial_barcodes > 0)
    {
        return Err(requires_quality(page.number, None).into());
    }
    for page in prepared.pages() {
        validate_media(page.geometry().width_mm, page.geometry().height_mm)?;
        page.output_size(f64::from(settings.output_scale()))
            .map_err(failure)?;
    }
    Ok(prepared)
}

pub(super) fn png(page: &PreparedPage, settings: &Settings) -> Result<Vec<u8>> {
    Ok(labelize::render_label_with_output(
        page.label(),
        page.geometry().drawer_options(settings.antialias),
        labelize::OutputOptions {
            mode: match settings.render_mode {
                RenderMode::Raster => labelize::OutputMode::Raster,
                RenderMode::Vector => labelize::OutputMode::Vector,
            },
            scale: settings.output_scale().into(),
            ..Default::default()
        },
        false,
    )?)
}

pub(super) fn pdf(job: &PreparedJob, settings: &Settings) -> Result<Vec<u8>> {
    let scenes = job
        .pages()
        .iter()
        .map(|p| {
            labelize::LabelScene::new(p.label(), p.geometry().drawer_options(settings.antialias))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(labelize::encode_scenes_pdf(&scenes)?)
}

pub fn render_job(request: &JobRequest) -> Result<JobReply> {
    ensure!(
        !request.policy.declared_copies && !request.settings.job_policy.declared_copies,
        "Declared copies require version 3 diagnostics"
    );
    let input = read_input(&request.input)?;
    let settings = &request.settings;
    if request.output == JobOutput::VectorPdf {
        ensure!(
            settings.format == OutputFormat::Pdf && settings.render_mode == RenderMode::Vector,
            "Expected vector PDF settings"
        );
    }
    let job = match prepare(
        &input,
        request.kind,
        settings,
        request.policy,
        request.output == JobOutput::Preview,
    ) {
        Ok(job) => job,
        Err(error) => return error.downcast::<JobFailure>().map(JobReply::Rejected),
    };
    let mut pages = Vec::with_capacity(job.pages().len());
    for p in job.pages() {
        let g = p.geometry();
        let (width, height) = p.output_size(settings.output_scale().into())?;
        let file = matches!(request.output, JobOutput::Preview | JobOutput::Render)
            .then(|| PathBuf::from(format!("page-{}.png", p.number)));
        pages.push(JobPage {
            number: p.number,
            format: p.format,
            copy: p.copy,
            copies: p.copies,
            width,
            height,
            width_mm: g.width_mm,
            height_mm: g.height_mm,
            declared_width_mm: g.declared_width_mm,
            declared_height_mm: g.declared_height_mm,
            width_source: source(g.width_source),
            height_source: source(g.height_source),
            file,
            warnings: p
                .diagnostics()
                .iter()
                .filter(|d| d.severity == Severity::Warning)
                .map(|d| JobWarning {
                    code: d.code.into(),
                    page: p.number,
                    bytes: d.bytes.clone(),
                    declaration: d.declaration.clone(),
                    message: d.message.into(),
                })
                .collect(),
        });
    }
    let report = JobReport {
        version: 1,
        kind: request.kind,
        policy: request.policy,
        output: request.output,
        pages,
    };
    report.validate(request)?;
    if request.output != JobOutput::Inspect {
        fs::create_dir_all(&request.directory)?;
        match request.output {
            JobOutput::Render | JobOutput::Preview => {
                for (page, summary) in job.pages().iter().zip(&report.pages) {
                    atomic_write(
                        &request.directory.join(summary.file.as_ref().unwrap()),
                        &png(page, settings)?,
                    )?;
                }
            }
            JobOutput::VectorPdf => {
                atomic_write(&request.directory.join("output.pdf"), &pdf(&job, settings)?)?
            }
            JobOutput::Inspect => unreachable!(),
        }
    }
    Ok(JobReply::Ready(report))
}
