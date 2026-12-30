//! Host facade for the isolated, independently versioned Labelize engine.
use super::{DocumentKind, PreviewPage, PreviewRequest};
use crate::{
    engine::{
        protocol::{Operation, PageArtifact},
        Client,
    },
    output::RenderedPage,
    paths::atomic_write,
    validate_media, validate_pixels, Settings, MAX_PAGES,
};
use anyhow::{ensure, Context, Result};
use std::{
    fmt, fs,
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub struct UnsupportedBarTender;
impl UnsupportedBarTender {
    pub const GUIDANCE: &str = "This is a BarTender design file (.btw). In BarTender, select a ZPL printer driver and use Print to File to save a .prn file. Open the .prn file in Labelize Studio.";
}
impl fmt::Display for UnsupportedBarTender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(Self::GUIDANCE)
    }
}
impl std::error::Error for UnsupportedBarTender {}
pub fn check_input_format(bytes: &[u8]) -> Result<(), UnsupportedBarTender> {
    if bytes
        .trim_ascii_start()
        .strip_prefix(b"Bar Tender Format File")
        .is_some_and(|rest| matches!(rest.first(), None | Some(b'\r' | b'\n')))
    {
        return Err(UnsupportedBarTender);
    }
    Ok(())
}
impl DocumentKind {
    pub fn detect(path: &Path, bytes: &[u8]) -> Result<Self> {
        check_input_format(bytes)?;
        let temp = tempfile::tempdir()?;
        let input = temp.path().join("input");
        atomic_write(&input, bytes)?;
        Ok(serde_json::from_value(Client::discover()?.call(
            Operation::Detect {
                input,
                source_name: path.into(),
            },
            None,
        )?)?)
    }
}
pub fn artifact_path(directory: &Path, file: &Path) -> Result<PathBuf> {
    ensure!(
        file.components().count() == 1 && file.file_name().is_some() && !file.is_absolute(),
        "Invalid engine artifact path"
    );
    let path = directory.join(file);
    ensure!(
        fs::symlink_metadata(&path)?.file_type().is_file(),
        "Invalid engine artifact type"
    );
    Ok(path)
}
pub fn render(
    bytes: &[u8],
    kind: DocumentKind,
    settings: &Settings,
    mut consume: impl FnMut(RenderedPage) -> Result<()>,
) -> Result<()> {
    check_input_format(bytes)?;
    settings.validate_for(Some(kind))?;
    let temp = tempfile::tempdir()?;
    let input = temp.path().join("input");
    let directory = temp.path().join("pages");
    atomic_write(&input, bytes)?;
    let pages: Vec<PageArtifact> = serde_json::from_value(Client::discover()?.call(
        Operation::Render {
            input,
            kind,
            settings: settings.clone(),
            directory: directory.clone(),
        },
        None,
    )?)?;
    ensure!(
        !pages.is_empty() && pages.len() <= MAX_PAGES,
        "Invalid engine page count"
    );
    for page in pages {
        validate_media(page.width_mm, page.height_mm)?;
        ensure!(
            page.dpi_x.is_finite() && page.dpi_x > 0. && page.dpi_y.is_finite() && page.dpi_y > 0.,
            "Invalid engine resolution"
        );
        let file = artifact_path(&directory, &page.file)?;
        let reader = image::ImageReader::open(&file)?.with_guessed_format()?;
        let (width, height) = reader.into_dimensions()?;
        validate_pixels(width, height)?;
        let mut reader = image::ImageReader::open(&file)?.with_guessed_format()?;
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(crate::MAX_PAGE_PIXELS * 4);
        reader.limits(limits);
        consume(RenderedPage {
            pixels: reader.decode()?.into_luma8(),
            width_mm: page.width_mm,
            height_mm: page.height_mm,
            dpi_x: page.dpi_x,
            dpi_y: page.dpi_y,
        })?;
    }
    Ok(())
}
pub fn vector_pdf(
    bytes: &[u8],
    kind: DocumentKind,
    settings: &Settings,
) -> Result<(Vec<u8>, usize)> {
    check_input_format(bytes)?;
    settings.validate_for(Some(kind))?;
    let temp = tempfile::tempdir()?;
    let input = temp.path().join("input");
    let output = temp.path().join("output.pdf");
    atomic_write(&input, bytes)?;
    let count: usize = serde_json::from_value(Client::discover()?.call(
        Operation::VectorPdf {
            input,
            kind,
            settings: settings.clone(),
            output: output.clone(),
        },
        None,
    )?)?;
    ensure!(
        (1..=MAX_PAGES).contains(&count),
        "Invalid engine page count"
    );
    ensure!(
        fs::metadata(&output)?.len() <= 512 * 1024 * 1024,
        "Engine PDF exceeds size limit"
    );
    Ok((fs::read(output)?, count))
}
pub fn preview(request: &PreviewRequest, directory: &Path) -> Result<Vec<PreviewPage>> {
    let (pages, _) = preview_with_report(&Client::discover()?, request, directory, None)?;
    Ok(pages)
}

/// Both the desktop and the CLI consume the exact same engine result. The
/// old preview operation remains available for designs, template binding
/// and compatible jobs on engines without printer job support.
pub fn preview_with_report(
    client: &Client,
    request: &PreviewRequest,
    directory: &Path,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(Vec<PreviewPage>, Option<crate::engine::protocol::JobReport>)> {
    let result = preview_detailed(client, request, directory, cancel)?;
    Ok((result.pages, result.report))
}

pub struct PreviewBundle {
    pub pages: Vec<PreviewPage>,
    pub report: Option<crate::engine::protocol::JobReport>,
    pub analysis: Option<crate::engine::protocol::JobReportV2>,
}

pub fn preview_detailed(
    client: &Client,
    request: &PreviewRequest,
    directory: &Path,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<PreviewBundle> {
    use crate::engine::protocol::{
        FindingSeverity, JobOutput, JobReplyV2, JobReport, JobRequest, JobRequestV2, JobWarning,
    };
    fs::create_dir_all(directory)?;
    let kind = request
        .template
        .as_ref()
        .map_or(request.kind, |t| t.language.document_kind());
    let jobs = crate::approval::use_job_api(&client.identity, kind, &request.settings)?;
    let mut settings = request.settings.clone();
    if jobs {
        settings
            .job_policy
            .clock_unix_ms
            .get_or_insert_with(|| chrono::Utc::now().timestamp_millis());
    }
    let mut input = request.input.clone();
    let mut map_sha256 = None;
    let checked_binding = request.kind == DocumentKind::Design
        && request.template.is_some()
        && client.identity.supports_bound_output();
    if !jobs || request.template.is_some() {
        let request_file = directory.join("request.json");
        let mut wire = serde_json::to_value(request)?;
        wire["settings"] = serde_json::to_value(&settings)?;
        atomic_write(&request_file, &serde_json::to_vec(&wire)?)?;
        if let Some(record) = request.template.as_ref().filter(|_| {
            client.identity.supports_field_origins() || client.identity.supports_template_binding()
        }) {
            use crate::engine::protocol::{JobReportV2, TemplateMap, TEMPLATE_MAP};
            let binding = tempfile::tempdir_in(directory)?;
            let origins = client.identity.supports_field_origins();
            let operation = if checked_binding {
                Operation::BindDesignV1 {
                    request: request_file,
                    directory: binding.path().into(),
                }
            } else if origins {
                Operation::BindTemplateV4 {
                    request: request_file,
                    directory: binding.path().into(),
                }
            } else {
                Operation::BindTemplateV3 {
                    request: request_file,
                    directory: binding.path().into(),
                }
            };
            let bound: bool = serde_json::from_value(client.call(operation, cancel)?)?;
            let report = artifact_path(binding.path(), Path::new(super::TEMPLATE_REPORT))?;
            let metadata = crate::engine::read_metadata(&report)?;
            let fields: super::TemplateReport = serde_json::from_slice(&metadata)?;
            ensure!(
                bound == fields.problems.is_empty(),
                "Inconsistent template validation"
            );
            if origins {
                let has_object = request.kind == DocumentKind::Design || kind != DocumentKind::Zpl;
                ensure!(
                    fields
                        .problems
                        .iter()
                        .all(|e| e.field.is_some_and(|n| n > 0)
                            && e.role.is_some()
                            && e.object != Some(0)
                            && e.object.is_some() == has_object
                            && e.template_bytes
                                .as_ref()
                                .is_some_and(|range| range.start < range.end)),
                    "Incomplete template problem location"
                );
            }
            atomic_write(&directory.join(super::TEMPLATE_REPORT), &metadata)?;
            if !bound {
                atomic_write(&directory.join("pages.json"), b"[]")?;
                return Ok(PreviewBundle {
                    pages: vec![],
                    report: None,
                    analysis: None,
                });
            }
            let filled = artifact_path(binding.path(), Path::new(super::FILLED_JOB))?;
            input = directory.join(super::FILLED_JOB);
            let job = super::read_input(&filled)?;
            if origins {
                let file = artifact_path(binding.path(), Path::new(TEMPLATE_MAP))?;
                let data = crate::engine::read_metadata(&file)?;
                let map: TemplateMap = serde_json::from_slice(&data)?;
                map.validate()?;
                ensure!(
                    map.design == (request.kind == DocumentKind::Design)
                        && map.kind == kind
                        && map.dpmm == settings.dpmm
                        && map.input_sha256 == JobReportV2::input_digest(&job)
                        && map.input_len == job.len()
                        && map.source_sha256 == crate::engine::hash(&request.input)?
                        && map.values_sha256
                            == JobReportV2::input_digest(&serde_json::to_vec(record)?),
                    "Template map does not match the submitted document and record"
                );
                ensure!(
                    map.symbols.is_some() == checked_binding,
                    "Missing or unexpected design barcode inventory"
                );
                if let Some(symbols) = &map.symbols {
                    let source = super::read_input(&request.input)?;
                    ensure!(
                        JobReportV2::input_digest(&source) == map.source_sha256
                            && crate::engine::protocol::SourceSymbol::inventory(&source)?
                                == symbols.inventory,
                        "The design barcode inventory changed"
                    );
                }
                let digest = JobReportV2::input_digest(&data);
                TemplateMap::copy_checked(&file, &directory.join(TEMPLATE_MAP), &digest)?;
                map_sha256 = Some(digest);
            }
            atomic_write(&input, &job)?;
        } else {
            let result = client.call(
                Operation::Preview {
                    request: request_file,
                    directory: directory.into(),
                },
                cancel,
            )?;
            let pages: Vec<PreviewPage> =
                serde_json::from_value(result).context("Invalid engine preview")?;
            ensure!(pages.len() <= MAX_PAGES, "Invalid engine page count");
            for page in &pages {
                validate_media(page.width_mm, page.height_mm)?;
                validate_pixels(page.width, page.height)?;
                artifact_path(directory, &page.file)?;
            }
            if !jobs || pages.is_empty() {
                return Ok(PreviewBundle {
                    pages,
                    report: None,
                    analysis: None,
                });
            }
            // Preview and export both use the same filled bytes. Reuse the
            // binding result even if the source or sample data has since changed.
            input = artifact_path(directory, Path::new(super::FILLED_JOB))?;
        }
    }
    let (report, analysis) = if client.identity.supports_diagnostics_v2() {
        // Both diagnostic operations require a fresh destination. Promote the checked
        // preview files only after validating its entire reply.
        let scratch = tempfile::tempdir_in(directory)?;
        let request = JobRequestV2 {
            input,
            kind,
            directory: scratch.path().into(),
            settings: settings.clone(),
            output: JobOutput::Preview,
            expected_report_id: None,
        };
        let reply = if kind == DocumentKind::Design {
            client.design_output(&request, cancel)?
        } else if let Some(digest) = map_sha256.as_deref() {
            if checked_binding {
                client.bound_output(&request, digest, cancel)?
            } else {
                client.bound_job_v4(&request, digest, cancel)?
            }
        } else if client.identity.supports_diagnostics_v4() {
            client.job_v4(&request, cancel)?
        } else if client.identity.supports_diagnostics_v3() {
            client.job_v3(&request, cancel)?
        } else {
            client.job_v2(&request, cancel)?
        };
        let (analysis, artifacts) = match reply {
            JobReplyV2::Ready { report, artifacts } => (report, artifacts),
            JobReplyV2::Rejected { failure } if failure.integrity.is_some() => {
                return Err(
                    super::JobProblem::new(failure, &super::read_input(&request.input)?).into(),
                )
            }
            JobReplyV2::Rejected { failure } => return Err(failure.into()),
            JobReplyV2::Analyzed { .. } => anyhow::bail!("Missing preview artifacts"),
        };
        for file in &artifacts {
            atomic_write(&directory.join(file), &fs::read(scratch.path().join(file))?)?;
        }
        let pages = analysis
            .pages
            .iter()
            .map(|p| {
                let mut page = p.page(JobOutput::Preview);
                page.warnings = p
                    .findings
                    .iter()
                    .filter(|d| d.severity == FindingSeverity::Warning)
                    .map(|d| JobWarning {
                        code: d.code.clone(),
                        page: d.page,
                        bytes: d.bytes.clone(),
                        declaration: d.declaration.clone(),
                        message: d.message.clone(),
                    })
                    .collect();
                page
            })
            .collect();
        let report = JobReport {
            version: 1,
            kind,
            policy: settings.job_policy,
            output: JobOutput::Preview,
            pages,
        };
        atomic_write(
            &directory.join("analysis.json"),
            &serde_json::to_vec(&analysis)?,
        )?;
        (report, Some(analysis))
    } else {
        let report = client.render_job_cancel(
            &JobRequest {
                input,
                kind,
                directory: directory.into(),
                policy: settings.job_policy,
                settings,
                output: JobOutput::Preview,
            },
            cancel,
        )?;
        (report, None)
    };
    let pages = report
        .pages
        .iter()
        .map(|page| PreviewPage {
            file: page.file.clone().expect("validated preview file"),
            width_mm: page.width_mm,
            height_mm: page.height_mm,
            width: page.width,
            height: page.height,
        })
        .collect::<Vec<_>>();
    atomic_write(&directory.join("pages.json"), &serde_json::to_vec(&pages)?)?;
    atomic_write(&directory.join("job.json"), &serde_json::to_vec(&report)?)?;
    Ok(PreviewBundle {
        pages,
        report: Some(report),
        analysis,
    })
}
