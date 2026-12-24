//! Cross the host/engine boundary and read the actual exported artifacts.
use anyhow::Result;
use labelize_printer_core::{
    document::{self, DocumentKind, PreviewRequest},
    engine::{
        protocol::{JobReport, MediaSource, PaperMode},
        Client,
    },
    output, AppPaths, JobState, OutputFormat, RenderMode, Settings, Store,
};
use std::fs;

const EPL: &[u8] = b"N\nq384\nQ256,24\nLO16,16,80,24\nP1\n";

#[test]
fn media_axes_follow_the_job_and_reset_between_requests() -> Result<()> {
    use MediaSource::*;
    let temp = tempfile::tempdir()?;
    let paths = AppPaths::new(temp.path().join("data"))?;
    let input = temp.path().join("stock.epl");
    let mut settings = Settings {
        width_mm: 100.,
        height_mm: 60.,
        output_dir: temp.path().join("output"),
        format: OutputFormat::Png,
        ..Default::default()
    };
    settings.job_policy.paper = PaperMode::Follow;
    let client = Client::new(&paths)?;
    for (declarations, pixels, from) in [
        ("q384\nQ256,24\n", (384, 256), (Declared, Declared)),
        ("q384\n", (384, 480), (Declared, Fallback)),
        ("Q256,24\n", (800, 256), (Fallback, Declared)),
        ("", (800, 480), (Fallback, Fallback)),
    ] {
        fs::write(&input, format!("N\n{declarations}LO16,16,80,24\nP1\n"))?;
        let dir = tempfile::tempdir_in(temp.path())?;
        let request = PreviewRequest {
            input: input.clone(),
            kind: DocumentKind::Epl,
            settings: settings.clone(),
            template: None,
        };
        let pages = client.scope(|| document::preview(&request, dir.path()))?;
        let report: JobReport = serde_json::from_slice(&fs::read(dir.path().join("job.json"))?)?;
        assert_eq!(pages.len(), 1);
        let page = &report.pages[0];
        assert_eq!((page.width_source, page.height_source), from);
        assert_eq!(
            image::image_dimensions(dir.path().join(&pages[0].file))?,
            pixels
        );
        assert!(report.warnings().next().is_none());
    }
    Ok(())
}

#[test]
fn drafts_fixed_stock_and_following_stock_use_the_same_coordinates() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let paths = AppPaths::new(temp.path().join("data"))?;
    let store = Store::open(paths.clone())?;
    let input = temp.path().join("stock.epl");
    fs::write(&input, EPL)?;
    for (mode, width_mm, height_mm, scale, expected) in [
        (PaperMode::Compatible, 100., 60., 1, (800, 480)),
        (PaperMode::Fixed, 60., 40., 1, (480, 320)),
        (PaperMode::Follow, 100., 60., 1, (384, 256)),
        (PaperMode::Follow, 100., 60., 2, (768, 512)),
    ] {
        let mut settings = Settings {
            width_mm,
            height_mm,
            output_dir: temp.path().join("out"),
            png_scale: scale,
            format: OutputFormat::Png,
            render_mode: if scale == 1 {
                RenderMode::Raster
            } else {
                RenderMode::Vector
            },
            ..Default::default()
        };
        settings.job_policy.paper = mode;
        let mut job = store.import_document(&input, "Test", DocumentKind::Epl, settings)?;
        if mode == PaperMode::Compatible {
            store.transition(&job.id, JobState::Failed, Some("Offline".into()))?;
            job = store.retry(&job.id)?;
        }
        let receipt = output::render_job(&paths, &job)?;
        let image = image::open(&receipt.files[0])?.to_luma8();
        assert_eq!(image.dimensions(), expected);
        assert_eq!(image.get_pixel(16 * scale, 16 * scale)[0], 0);
        assert_eq!(image.get_pixel(15 * scale, 16 * scale)[0], 255);
    }
    Ok(())
}

#[test]
fn mixed_stock_pdf_uses_physical_pages_without_the_gap() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let paths = AppPaths::new(temp.path().join("data"))?;
    let store = Store::open(paths.clone())?;
    let input = temp.path().join("batch.epl");
    fs::write(&input, [EPL, b"N\nq640\nLO16,16,80,24\nP1\n"].concat())?;
    for render_mode in [RenderMode::Raster, RenderMode::Vector] {
        let mut settings = Settings {
            width_mm: 100.,
            height_mm: 60.,
            output_dir: temp.path().join("out"),
            format: OutputFormat::Pdf,
            render_mode,
            ..Default::default()
        };
        settings.job_policy.paper = PaperMode::Follow;
        let job = store.import_document(&input, "Batch", DocumentKind::Epl, settings)?;
        let receipt = output::render_job(&paths, &job)?;
        assert_eq!(receipt.files.len(), 1);
        let pdf = lopdf::Document::load(&receipt.files[0])?;
        let pages = pdf.get_pages();
        assert_eq!(pages.len(), 2);
        for (page, width) in [(1, 48.), (2, 80.)] {
            let dims = pdf
                .get_dictionary(pages[&page])?
                .get(b"MediaBox")?
                .as_array()?;
            assert!((dims[2].as_float()? as f64 - width * 72. / 25.4).abs() < 0.01);
            assert!((dims[3].as_float()? as f64 - 32. * 72. / 25.4).abs() < 0.01);
        }
    }
    Ok(())
}
