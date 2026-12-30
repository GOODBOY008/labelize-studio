//! File parsing and rendering shared by previews and export jobs.
use super::{read_input, DocumentKind, PreviewPage, PreviewRequest};
use crate::{
    design::DesignDocument, output::RenderedPage, validate_pixels, OutputFormat, Settings,
    MAX_INPUT_BYTES,
};
use anyhow::{ensure, Result};
use labelize::LabelInfo;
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
    // The BarTender header starts with a word that also matches the TSPL BAR command.
    if bytes
        .trim_ascii_start()
        .strip_prefix(b"Bar Tender Format File")
        .is_some_and(|rest| matches!(rest.first(), None | Some(b'\r' | b'\n')))
    {
        return Err(UnsupportedBarTender);
    }
    Ok(())
}

pub fn detect(path: &Path, bytes: &[u8]) -> Result<DocumentKind, UnsupportedBarTender> {
    check_input_format(bytes)?;
    if let Some(language) = crate::design::TemplateLanguage::from_template_path(path) {
        return Ok(language.document_kind());
    }
    if path.file_name().is_some_and(|s| {
        s.to_string_lossy()
            .to_ascii_lowercase()
            .ends_with(".labelize.json")
    }) {
        return Ok(DocumentKind::Design);
    }
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{')
        && serde_json::from_slice::<DesignDocument>(bytes).is_ok()
    {
        return Ok(DocumentKind::Design);
    }
    let extension = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    Ok(match extension.as_str() {
        "zpl" => DocumentKind::Zpl,
        "epl" => DocumentKind::Epl,
        "tspl" | "tsc" => DocumentKind::Tspl,
        "cpcl" => DocumentKind::Cpcl,
        "dpl" => DocumentKind::Dpl,
        _ => from_engine(labelize::detect_language(bytes)),
    })
}
fn from_engine(language: labelize::Language) -> DocumentKind {
    match language {
        labelize::Language::Zpl => DocumentKind::Zpl,
        labelize::Language::Epl => DocumentKind::Epl,
        labelize::Language::Tspl => DocumentKind::Tspl,
        labelize::Language::Cpcl => DocumentKind::Cpcl,
        labelize::Language::Dpl => DocumentKind::Dpl,
    }
}

pub fn parse(bytes: &[u8], kind: DocumentKind, settings: &Settings) -> Result<Vec<LabelInfo>> {
    settings.validate()?;
    ensure!(
        !bytes.is_empty() && bytes.len() as u64 <= MAX_INPUT_BYTES,
        "Input must be 1 byte to 64 MiB"
    );
    check_input_format(bytes)?;
    if kind == DocumentKind::Design {
        return Ok(vec![
            serde_json::from_slice::<DesignDocument>(bytes)?.to_label(settings.dpmm)?
        ]);
    }
    Ok(
        super::job::prepare(bytes, kind, settings, settings.job_policy, false)?
            .into_pages()
            .into_iter()
            .map(|p| p.into_label())
            .collect(),
    )
}

pub fn render(
    bytes: &[u8],
    kind: DocumentKind,
    settings: &Settings,
    mut consume: impl FnMut(RenderedPage) -> Result<()>,
) -> Result<()> {
    settings.validate_for(Some(kind))?;
    ensure!(
        !bytes.is_empty() && bytes.len() as u64 <= MAX_INPUT_BYTES,
        "Input must be 1 byte to 64 MiB"
    );
    if kind == DocumentKind::Design {
        let design: DesignDocument = serde_json::from_slice(bytes)?;
        design.validate(settings.dpmm)?;
        let scale = settings.output_scale();
        validate_pixels(
            (design.width_mm * settings.dpmm as f64).ceil() as u32 * scale,
            (design.height_mm * settings.dpmm as f64).ceil() as u32 * scale,
        )?;
        let pixels = if settings.format == OutputFormat::Zpl {
            design.zpl_pixels(settings.dpmm)?
        } else {
            design.render_pixels(
                settings.dpmm,
                settings.render_mode,
                scale,
                settings.antialias,
            )?
        };
        return consume(RenderedPage {
            pixels,
            width_mm: design.width_mm,
            height_mm: design.height_mm,
            dpi_x: settings.dpmm as f64 * 25.4 * scale as f64,
            dpi_y: settings.dpmm as f64 * 25.4 * scale as f64,
        });
    }
    let prepared = super::job::prepare(bytes, kind, settings, settings.job_policy, false)?;
    let dpi = f64::from(settings.dpmm) * 25.4 * f64::from(settings.output_scale());
    for page in prepared.pages() {
        let png = super::job::png(page, settings)?;
        consume(RenderedPage {
            pixels: image::load_from_memory_with_format(&png, image::ImageFormat::Png)?
                .into_luma8(),
            width_mm: page.geometry().width_mm,
            height_mm: page.geometry().height_mm,
            dpi_x: dpi,
            dpi_y: dpi,
        })?;
    }
    Ok(())
}

/// Keep semantic drawing operations until the final PDF encoding step.
pub fn vector_pdf(
    bytes: &[u8],
    kind: DocumentKind,
    settings: &Settings,
) -> Result<(Vec<u8>, usize)> {
    settings.validate()?;
    ensure!(
        !bytes.is_empty() && bytes.len() as u64 <= MAX_INPUT_BYTES,
        "Input must be 1 byte to 64 MiB"
    );
    if kind == DocumentKind::Design {
        let design: DesignDocument = serde_json::from_slice(bytes)?;
        return Ok((design.vector_pdf(settings.dpmm)?, 1));
    }
    let job = super::job::prepare(bytes, kind, settings, settings.job_policy, false)?;
    Ok((super::job::pdf(&job, settings)?, job.pages().len()))
}

fn fill(request: &PreviewRequest, directory: &Path, bytes: &[u8]) -> Result<Option<Vec<u8>>> {
    let record = request
        .template
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Expected a template record"))?;
    let (report, job) = record.prepare(bytes, request.kind, request.settings.dpmm)?;
    crate::paths::atomic_write(
        &directory.join(super::TEMPLATE_REPORT),
        &serde_json::to_vec(&report)?,
    )?;
    if let Some(data) = &job {
        crate::paths::atomic_write(&directory.join(super::FILLED_JOB), data)?;
    }
    Ok(job)
}

/// Return the exact input for subsequent v3 diagnostics. Legacy hosts still
/// use preview(), which refuses losses that their UI cannot describe.
pub fn bind_template(request: &PreviewRequest, directory: &Path) -> Result<bool> {
    let bytes = binding_input(request, directory)?;
    Ok(fill(request, directory, &bytes)?.is_some())
}

pub(super) fn binding_input(request: &PreviewRequest, directory: &Path) -> Result<Vec<u8>> {
    fs::create_dir_all(directory)?;
    ensure!(
        fs::symlink_metadata(directory)?.is_dir() && fs::read_dir(directory)?.next().is_none(),
        "Expected an empty private binding directory"
    );
    request.settings.validate_for(Some(request.kind))?;
    read_input(&request.input)
}

/// Invoked only in the standalone renderer process; the GUI never parses input.
pub fn preview(request: &PreviewRequest, directory: &Path) -> Result<Vec<PreviewPage>> {
    fs::create_dir_all(directory)?;
    let mut bytes = read_input(&request.input)?;
    let mut kind = request.kind;
    if let Some(record) = &request.template {
        let Some(job) = fill(request, directory, &bytes)? else {
            crate::paths::atomic_write(&directory.join("pages.json"), b"[]")?;
            return Ok(Vec::new());
        };
        bytes = job;
        kind = record.language.document_kind();
    }
    let mut pages = Vec::new();
    let mut total_pixels = 0u64;
    render(&bytes, kind, &request.settings, |page| {
        // Preview is a disk cache, bounded separately from export. Never keep
        // an entire multipage job's decoded pixels in the desktop process.
        total_pixels += u64::from(page.pixels.width()) * u64::from(page.pixels.height());
        ensure!(
            total_pixels <= 128 * 1024 * 1024,
            "Preview exceeds 128 Mi pixels; export the full document instead"
        );
        let file = PathBuf::from(format!("page-{}.png", pages.len() + 1));
        page.pixels.save(directory.join(&file))?;
        pages.push(PreviewPage {
            file,
            width_mm: page.width_mm,
            height_mm: page.height_mm,
            width: page.pixels.width(),
            height: page.pixels.height(),
        });
        Ok(())
    })?;
    crate::paths::atomic_write(&directory.join("pages.json"), &serde_json::to_vec(&pages)?)?;
    Ok(pages)
}
