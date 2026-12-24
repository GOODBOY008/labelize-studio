//! V1 receipts have no file digests. Only reconcile bounded, decodable output.
//! An unsupported or ambiguous file leaves the original job available for review.
use super::{regular, JobRecord, OutputFormat, OutputReceipt, PrintJobInput, MAX_INPUT_BYTES};
use crate::{validate_pixels, RenderMode};
use anyhow::{ensure, Context, Result};
use std::{
    fs,
    io::{Cursor, Read},
};

pub(super) fn verify_files(job: &JobRecord, receipt: &OutputReceipt) -> Result<()> {
    for path in &receipt.files {
        let len = regular(path)?;
        ensure!(
            len <= MAX_INPUT_BYTES,
            "Legacy file needs manual verification"
        );
        let mut bytes = Vec::new();
        fs::File::open(path)?
            .take(len + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 == len, "Legacy file changed");
        match job.settings.format {
            OutputFormat::Png => png_page(&bytes)?,
            OutputFormat::Pdf => {
                let raster = job.settings.render_mode == RenderMode::Raster
                    || matches!(job.input, PrintJobInput::RasterPages { .. });
                pdf_pages(&bytes, receipt.page_count, raster)?;
            }
            // A command envelope cannot establish completeness or ownership
            // of a legacy source export without a digest.
            OutputFormat::Zpl => anyhow::bail!("Verify the legacy source export manually"),
        }
    }
    Ok(())
}

fn png_page(bytes: &[u8]) -> Result<()> {
    let decoder = png::Decoder::new_with_limits(
        Cursor::new(bytes),
        png::Limits {
            bytes: MAX_INPUT_BYTES as usize,
        },
    );
    let mut reader = decoder.read_info()?;
    let info = reader.info();
    validate_pixels(info.width, info.height)?;
    ensure!(
        info.color_type == png::ColorType::Grayscale
            && info.bit_depth == png::BitDepth::Eight
            && info.animation_control.is_none()
            && !info.interlaced,
        "Unexpected legacy PNG format"
    );
    let height = info.height;
    for _ in 0..height {
        reader.next_row()?.context("Missing PNG row")?;
    }
    reader.finish()?;
    ensure!(
        bytes.ends_with(b"\0\0\0\0IEND\xaeB\x60\x82"),
        "Incomplete PNG"
    );
    Ok(())
}

fn pdf_pages(bytes: &[u8], expected: usize, raster: bool) -> Result<()> {
    ensure!(
        bytes.starts_with(b"%PDF-") && bytes.trim_ascii_end().ends_with(b"%%EOF"),
        "Incomplete PDF"
    );
    let pdf = lopdf::Document::load_mem_with_options(
        bytes,
        lopdf::LoadOptions {
            strict: true,
            max_decompressed_size: Some(MAX_INPUT_BYTES as usize),
            ..Default::default()
        },
    )?;
    let pages: Vec<_> = pdf.page_iter().take(expected + 1).collect();
    ensure!(
        pages.len() == expected,
        "PDF page count differs from receipt"
    );
    let mut budget = MAX_INPUT_BYTES as usize;
    for id in pages {
        let page = pdf.get_dictionary(id)?;
        let contents = pdf.get_page_contents(id);
        ensure!(!contents.is_empty(), "Missing PDF page content");
        for content in contents {
            let stream = pdf.get_object(content)?.as_stream()?;
            let data = stream.get_plain_content_with_limit(budget)?;
            budget -= data.len();
            ensure!(
                !lopdf::content::Content::decode_strict(&data)?
                    .operations
                    .is_empty(),
                "Empty PDF page content"
            );
        }
        if raster {
            // Studio's v1 raster PDF consists of a single grayscale image
            // per page. The content stream alone only references that image.
            let image = page
                .get_deref(b"Resources", &pdf)?
                .as_dict()?
                .get_deref(b"XObject", &pdf)?
                .as_dict()?
                .get_deref(b"PageImage", &pdf)?
                .as_stream()?;
            let width = u32::try_from(image.dict.get(b"Width")?.as_i64()?)?;
            let height = u32::try_from(image.dict.get(b"Height")?.as_i64()?)?;
            validate_pixels(width, height)?;
            let pixels = width as usize * height as usize;
            ensure!(
                image.get_plain_content_with_limit(pixels)?.len() == pixels,
                "Incomplete PDF raster"
            );
        }
    }
    Ok(())
}
