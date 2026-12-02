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
    fs::create_dir_all(directory)?;
    let request_file = directory.join("request.json");
    atomic_write(&request_file, &serde_json::to_vec(request)?)?;
    let result = Client::discover()?.call(
        Operation::Preview {
            request: request_file,
            directory: directory.into(),
        },
        None,
    )?;
    let pages: Vec<PreviewPage> =
        serde_json::from_value(result).context("Invalid engine preview")?;
    ensure!(pages.len() <= MAX_PAGES, "Invalid engine page count");
    for page in &pages {
        validate_media(page.width_mm, page.height_mm)?;
        validate_pixels(page.width, page.height)?;
        artifact_path(directory, &page.file)?;
    }
    Ok(pages)
}
