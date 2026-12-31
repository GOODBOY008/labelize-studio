//! Keep artifacts private and skip encoding entirely until the report matches.
use super::{job, read_input};
use crate::engine::protocol::{FieldPlacement, TemplateMap, TemplatePage, TEMPLATE_MAP};
use crate::{
    engine::protocol::{Diagnostics, JobOutput, JobReplyV2, JobReportV2, JobRequestV2},
    paths::atomic_write,
};
use anyhow::{ensure, Result};
use labelize::job::{prepare_with_field_layout, FieldConstraint};
use labelize::job::{prepare_with_layout_guard, prepare_with_quality, CopyPolicy, Framing};
use std::fs;

pub fn render_job_v2(request: &JobRequestV2) -> Result<JobReplyV2> {
    run(request, Diagnostics::V2, None, false, false)
}

pub fn render_job_v4(request: &JobRequestV2) -> Result<JobReplyV2> {
    run(request, Diagnostics::V4, None, false, false)
}

pub fn render_job_v3(request: &JobRequestV2) -> Result<JobReplyV2> {
    run(request, Diagnostics::V3, None, false, false)
}

pub(crate) fn render_bound(request: &JobRequestV2, digest: &str) -> Result<JobReplyV2> {
    let map = TemplateMap::load(&request.input.with_file_name(TEMPLATE_MAP), digest)?;
    run(request, Diagnostics::V4, Some((&map, digest)), false, false)
}

pub(crate) fn render_bound_design(
    request: &JobRequestV2,
    digest: &str,
    feedback: bool,
) -> Result<JobReplyV2> {
    let map = TemplateMap::load(&request.input.with_file_name(TEMPLATE_MAP), digest)?;
    run(
        request,
        Diagnostics::V5,
        Some((&map, digest)),
        true,
        feedback,
    )
}

pub(crate) fn render_explained(request: &JobRequestV2, digest: Option<&str>) -> Result<JobReplyV2> {
    match digest {
        Some(digest) => {
            let map = TemplateMap::load(&request.input.with_file_name(TEMPLATE_MAP), digest)?;
            run(request, Diagnostics::V4, Some((&map, digest)), true, false)
        }
        None => run(request, Diagnostics::V4, None, true, false),
    }
}

fn run(
    request: &JobRequestV2,
    operation: Diagnostics,
    binding: Option<(&TemplateMap, &str)>,
    explain: bool,
    feedback: bool,
) -> Result<JobReplyV2> {
    let mut placements: Vec<FieldPlacement> = Vec::new();
    let mut coverage = None;
    request.validate()?;
    let input = read_input(&request.input)?;
    let settings = &request.settings;
    ensure!(
        operation != Diagnostics::V2 || !settings.job_policy.declared_copies,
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
    let target = job::target(settings);
    let (prepared, analysis, integrity, quality) = match operation {
        Diagnostics::V2 => match prepare_with_layout_guard(&input, &options, &target) {
            Ok((prepared, layout)) => {
                if let Some(page) = layout.pages.iter().find(|p| p.summary.partial_barcodes > 0) {
                    return Ok(JobReplyV2::Rejected {
                        failure: job::requires_quality(page.number, None),
                    });
                }
                (prepared, layout, None, None)
            }
            Err(e) => {
                return Ok(JobReplyV2::Rejected {
                    failure: job::failure(e),
                })
            }
        },
        Diagnostics::V3 | Diagnostics::V4 | Diagnostics::V5 => {
            let copies = if settings.job_policy.declared_copies {
                CopyPolicy::Declared
            } else {
                CopyPolicy::Compatible
            };
            let result = if let Some((map, _)) = binding {
                ensure!(
                    map.symbols.is_some() == (operation == Diagnostics::V5),
                    "This design requires a coverage-aware engine operation"
                );
                map.check_job(request, &input)?;
                let constraints: Vec<_> = map
                    .fields
                    .iter()
                    .map(|field| FieldConstraint {
                        bytes: field.bytes.clone(),
                        expected: field.source.expected.as_ref().map(|b| {
                            labelize::native::Bounds {
                                left: b.left,
                                top: b.top,
                                right: b.right,
                                bottom: b.bottom,
                            }
                        }),
                    })
                    .collect();
                if let Some(symbols) = &map.symbols {
                    use labelize::job::coverage::{prepare_with_intents, IntentMap, SymbolId};
                    let artwork = super::masks::decode(&symbols.read_masks(&request.input)?)?;
                    let inventory: Vec<_> = symbols
                        .inventory
                        .iter()
                        .map(|s| SymbolId::single(s.object))
                        .collect();
                    let native: Vec<_> =
                        serde_json::from_value(serde_json::to_value(&symbols.native)?)?;
                    let sources = IntentMap {
                        inventory: &inventory,
                        native: &native,
                        artwork: &artwork,
                    };
                    match prepare_with_intents(
                        &input,
                        &options,
                        &target,
                        copies,
                        &constraints,
                        sources,
                    ) {
                        Ok(job) => {
                            placements =
                                serde_json::from_value(serde_json::to_value(job.placements)?)?;
                            coverage = Some((
                                &map.source_sha256,
                                &symbols.inventory,
                                job.coverage,
                                job.native,
                                job.artwork,
                            ));
                            Ok(job.checked)
                        }
                        Err(e) => Err(e),
                    }
                } else {
                    match prepare_with_field_layout(&input, &options, &target, copies, &constraints)
                    {
                        Ok((checked, measured)) => {
                            placements = serde_json::from_value(serde_json::to_value(measured)?)?;
                            Ok(checked)
                        }
                        Err(e) => Err(e),
                    }
                }
            } else {
                prepare_with_quality(&input, &options, &target, copies)
            };
            let checked = match result {
                Ok(checked) => checked,
                Err(e) => {
                    let mut failure = job::failure(e.error);
                    failure.integrity =
                        Some(serde_json::from_value(serde_json::to_value(e.context)?)?);
                    return Ok(JobReplyV2::Rejected { failure });
                }
            };
            let (verified, quality) = checked.into_parts();
            // A host that can only confirm layout warnings or whole missing
            // barcodes cannot express consent for damaged modules.
            if operation == Diagnostics::V3 {
                if let Some(p) = quality
                    .pages
                    .iter()
                    .find(|p| p.damaged_barcodes > 0 || !p.findings.is_empty())
                {
                    return Ok(JobReplyV2::Rejected {
                        failure: job::requires_quality(p.page, Some((p, quality.pages.len()))),
                    });
                }
            }
            let (prepared, layout, evidence) = verified.into_parts();
            let extra = if operation != Diagnostics::V3 {
                Some(serde_json::from_value(serde_json::to_value(quality)?)?)
            } else {
                None
            };
            (
                prepared,
                layout,
                Some(serde_json::from_value(serde_json::to_value(evidence)?)?),
                extra,
            )
        }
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
        coverage: None,
        version: match operation {
            Diagnostics::V2 => 2,
            Diagnostics::V3 => 3,
            Diagnostics::V4 => 4,
            Diagnostics::V5 => 5,
        },
        quality,
        integrity,
        engine: engine.clone(),
        report_id: String::new(),
        input_sha256: JobReportV2::input_digest(&input),
        profile: request.profile(),
        complete: analysis.complete,
        pages: serde_json::from_value(serde_json::to_value(analysis.pages)?)?,
        summary: serde_json::from_value(serde_json::to_value(analysis.summary)?)?,
    };
    if explain {
        // The SDK emits parser diagnostics in their original order, ahead
        // of layout losses. No reason is inferred from fallback prose.
        for (page, source) in report.pages.iter_mut().zip(prepared.pages()) {
            for (index, finding) in page.findings.iter_mut().enumerate() {
                if finding.code == "media.approximate" {
                    let reason = source
                        .media_reason(index)
                        .ok_or_else(|| anyhow::anyhow!("Missing media reason"))?;
                    finding.reason = Some(serde_json::from_value(serde_json::to_value(reason)?)?);
                }
            }
        }
    }
    if let Some((map, digest)) = binding {
        for page in &mut report.pages {
            page.template = Some(TemplatePage {
                map_sha256: digest.into(),
                placements: vec![],
            });
        }
        for mut p in placements {
            let f = map
                .fields
                .get(p.field.wrapping_sub(1))
                .ok_or_else(|| anyhow::anyhow!("Unknown field"))?;
            p.object = f.source.object;
            let page = report
                .pages
                .get_mut(p.page.wrapping_sub(1))
                .ok_or_else(|| anyhow::anyhow!("Unknown template page"))?;
            page.template
                .as_mut()
                .expect("initialized above")
                .placements
                .push(p);
        }
    }
    if let Some((hash, inventory, coverage, native, artwork)) = coverage {
        crate::design::checked::apply(
            &mut report,
            hash,
            inventory,
            &coverage,
            &native,
            &artwork,
            feedback,
        )?;
    }
    if let (Some((map, _)), Some(coverage)) = (binding, report.coverage.as_ref()) {
        coverage.check_bound(map, &report)?;
    }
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
