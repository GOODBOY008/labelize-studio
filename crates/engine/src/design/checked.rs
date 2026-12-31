//! The design and the compositor are separate sources of evidence. Capture
//! the intended modules before paint, then inspect the exact output surface.
use super::*;
use crate::document::{read_input, DocumentKind};
use crate::engine::protocol::*;
use crate::{OutputFormat, RenderMode};
use image::imageops::{self, FilterType};
use labelize::job::coverage::{self, SymbolId, SymbolIntent, SymbolMask};
use std::fs;

mod evidence;
pub(crate) use evidence::apply;

pub(crate) fn intents(
    design: &DesignDocument,
    dpmm: i32,
    fixed_only: bool,
    vector: bool,
    scale: u32,
    antialias: bool,
) -> Result<Vec<SymbolIntent>> {
    let mut masks = Vec::new();
    let mut remaining = MAX_MASK_BYTES;
    for (i, o) in design.objects.iter().enumerate() {
        if !o.style.visible || !o.kind.is_barcode() || (fixed_only && o.variable) {
            continue;
        }
        let area = symbols::area(o, dpmm);
        let layout = symbols::layout(o, area.width, area.height, dpmm)
            .map_err(|e| crate::feedback::Location::design(i + 1).attach(e))?;
        let w = layout.source.width() * layout.module;
        let h = layout.target_h;
        let mask = |x: u32, y: u32, ink: GrayImage| -> Result<SymbolMask> {
            let pos = area.locate(x, y, ink.width(), ink.height())?.displayed()?;
            let pattern = match o.style.rotation {
                90 => imageops::rotate90(&ink),
                180 => imageops::rotate180(&ink),
                270 => imageops::rotate270(&ink),
                _ => ink,
            };
            Ok(SymbolMask::from_pixels(
                pos.left.into(),
                pos.top.into(),
                &pattern,
            )?)
        };
        let ink = imageops::resize(&layout.source, w, h, FilterType::Nearest);
        let body = mask(layout.x.try_into()?, layout.y.try_into()?, ink)?;
        remaining = remaining
            .checked_sub(body.bits().len())
            .context("Symbol mask budget exceeded")?;
        let mut intent = SymbolIntent::new(SymbolId::single(i + 1), body);
        intent.reversed = o.style.background == Background::Black;
        let [left, top, right, bottom] = intent.body.bounds();
        let margin = i64::from(symbols::barcode(o)?.resolve_quiet(o.style.quiet_modules)?)
            * i64::from(layout.module);
        let vertical = matches!(o.style.rotation, 90 | 270);
        let mx = if !vertical || o.kind.is_matrix() {
            margin
        } else {
            0
        };
        let my = if vertical || o.kind.is_matrix() {
            margin
        } else {
            0
        };
        intent.quiet = Some([left - mx, top - my, right + mx, bottom + my]);
        if layout.text_height > 0 {
            // Capture the isolated glyphs before any other layer. Rotation
            // and polarity affect vector glyph rasterization at the edges.
            let pixels = if vector {
                let mut local = o.clone();
                local.x = 0.;
                local.y = 0.;
                let rendered = scene::Scene::isolated(design, &local, dpmm, scale, antialias)?;
                let n = scale * scale;
                GrayImage::from_fn(area.width, layout.text_height, |x, y| {
                    let mut sum = 0u32;
                    for dy in 0..scale {
                        for dx in 0..scale {
                            let (x, y) = (x * scale + dx, (layout.text_y + y) * scale + dy);
                            let (w, h) = rendered.dimensions();
                            let (u, v) = match o.style.rotation {
                                90 => (w - 1 - y, x),
                                180 => (w - 1 - x, h - 1 - y),
                                270 => (y, h - 1 - x),
                                _ => (x, y),
                            };
                            sum += u32::from(rendered.get_pixel(u, v)[0]);
                        }
                    }
                    let dot = ((sum + n / 2) / n) as u8;
                    Luma([if intent.reversed { 255 - dot } else { dot }])
                })
            } else {
                let ink = render::object_pixels(o, design, dpmm)?;
                imageops::crop_imm(&ink, 0, layout.text_y, area.width, layout.text_height)
                    .to_image()
            };
            let caption = mask(0, layout.text_y, pixels)?;
            remaining = remaining
                .checked_sub(caption.bits().len())
                .context("Caption mask budget exceeded")?;
            intent.caption = Some(caption);
        }
        masks.push(intent);
    }
    Ok(masks)
}

pub(crate) fn run(request: &JobRequestV2, feedback: bool) -> Result<JobReplyV2> {
    request.validate_for(Diagnostics::V5)?;
    ensure!(
        request.kind == DocumentKind::Design,
        "Expected a design document"
    );
    let bytes = read_input(&request.input)?;
    let source: DesignDocument = serde_json::from_slice(&bytes)?;
    let s = &request.settings;
    source.validate(s.dpmm)?;
    let design = source.with_samples()?;
    let scale = s.output_scale();
    let width = canvas_extent(design.width_mm, s.dpmm);
    let height = canvas_extent(design.height_mm, s.dpmm);
    validate_pixels(width * scale, height * scale)?;
    let zpl = s.format == OutputFormat::Zpl;
    let vector = !zpl && s.render_mode == RenderMode::Vector;
    let aa = !zpl && s.antialias;
    let inventory = SourceSymbol::inventory(&bytes)?;
    let masks = intents(&design, s.dpmm, false, vector, scale, aa)?;
    let scene = vector
        .then(|| scene::Scene::new(&design, s.dpmm))
        .transpose()?;
    let pixels = if let Some(scene) = &scene {
        scene.raster(scale, aa)?
    } else if zpl {
        design.zpl_pixels(s.dpmm)?
    } else {
        design.render_pixels(s.dpmm, RenderMode::Raster, 1, aa)?
    };
    let observations = coverage::inspect_composition(&pixels, scale, &masks)?;
    let expected = inventory
        .iter()
        .map(|o| SymbolId::single(o.object))
        .collect::<Vec<_>>();
    let results = observations
        .iter()
        .map(|v| v.check.clone())
        .collect::<Vec<_>>();
    let coverage = coverage::reconcile(coverage::Scope::Document, &expected, &results)?;
    let mut report = evidence::blank(&design, &bytes, request);
    let digest = report.input_sha256.clone();
    apply(
        &mut report,
        &digest,
        &inventory,
        &coverage,
        &[],
        &observations,
        feedback,
    )?;
    // Direct designs have one physical page. Refuse an incomplete review
    // before it can look like a malformed reply or be used to write a file.
    let page = report
        .quality
        .as_ref()
        .and_then(|q| q.pages.first())
        .context("Missing design quality page")?;
    if report.pages[0].findings.len() + page.omitted_barcodes + page.findings.len()
        > MAX_PAGE_FINDINGS
    {
        return Ok(JobReplyV2::Rejected {
            failure: JobFailure {
                code: "limit.exceeded".into(),
                page: Some(1),
                bytes: None,
                message: format!(
                    "The design exceeds the limit of {MAX_PAGE_FINDINGS} findings per page"
                ),
                integrity: Some(Box::new(FailureContext {
                    input_complete: true,
                    expected_pages: Some(1),
                    source_format: Some(1),
                    format_start: Some(0),
                    format_bytes: Some(0..bytes.len()),
                    ..Default::default()
                })),
            },
        });
    }
    report.report_id = report.semantic_id()?;
    report.validate_for(Diagnostics::V5, request, &crate::identity(), &bytes)?;
    if let Some(reason) = report.analysis_reason(request) {
        return Ok(JobReplyV2::Analyzed { report, reason });
    }
    let dir = &request.directory;
    fs::create_dir_all(dir)?;
    ensure!(
        fs::symlink_metadata(dir)?.is_dir() && fs::read_dir(dir)?.next().is_none(),
        "Expected a private empty output directory"
    );
    let artifacts = report.artifacts(request.output);
    let dest = dir.join(&artifacts[0]);
    match request.output {
        JobOutput::VectorPdf => {
            crate::paths::atomic_write(&dest, &scene.context("Missing output scene")?.pdf()?)?
        }
        JobOutput::Render if zpl => {
            let target = labelize::native::Target::new(labelize::Language::Zpl, s.dpmm, height)?;
            crate::paths::atomic_write(&dest, &target.zpl_bitmap(&pixels)?)?;
        }
        JobOutput::Preview | JobOutput::Render => pixels.save(&dest)?,
        JobOutput::Inspect => anyhow::bail!("Inspection cannot publish output"),
    }
    Ok(JobReplyV2::Ready { report, artifacts })
}
