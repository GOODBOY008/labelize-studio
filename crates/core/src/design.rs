//! Portable visual document schema and editor operations.
use crate::{validate_media, validate_pixels};
use anyhow::{ensure, Context, Result};
use image::{GrayImage, Luma};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io::Cursor};
mod profiles;
mod template;
pub use profiles::{PrinterProfile, TemplateEncoding, TemplateLanguage};
include!("design/model.rs");
impl DesignDocument {
    pub fn to_print_template(&self, language: TemplateLanguage, dpmm: i32) -> Result<Vec<u8>> {
        crate::engine::Client::discover()?.export_template(
            &serde_json::to_vec(self)?,
            language,
            dpmm,
        )
    }
    pub fn to_zpl_template(&self, dpmm: i32) -> Result<String> {
        Ok(String::from_utf8(
            self.to_print_template(TemplateLanguage::Zpl, dpmm)?,
        )?)
    }
    pub fn to_zpl(&self, dpmm: i32) -> Result<String> {
        crate::engine::Client::discover()?.design_zpl(&serde_json::to_vec(self)?, dpmm)
    }
    pub fn render_pixels(
        &self,
        dpmm: i32,
        mode: crate::RenderMode,
        scale: u32,
        antialias: bool,
    ) -> Result<GrayImage> {
        self.validate(dpmm)?;
        self.with_samples()?;
        let settings = crate::Settings {
            format: crate::OutputFormat::Png,
            dpmm,
            render_mode: mode,
            png_scale: scale,
            antialias,
            ..Default::default()
        };
        let mut page = None;
        crate::document::render(
            &serde_json::to_vec(self)?,
            crate::document::DocumentKind::Design,
            &settings,
            |p| {
                page = Some(p.pixels);
                Ok(())
            },
        )?;
        page.context("No rendered page")
    }
    pub fn vector_pdf(&self, dpmm: i32) -> Result<Vec<u8>> {
        let settings = crate::Settings {
            dpmm,
            render_mode: crate::RenderMode::Vector,
            ..Default::default()
        };
        Ok(crate::document::vector_pdf(
            &serde_json::to_vec(self)?,
            crate::document::DocumentKind::Design,
            &settings,
        )?
        .0)
    }
}
pub fn normalize_image(bytes: &[u8]) -> Result<Vec<u8>> {
    let pixels = decode_image(bytes)?;
    let mut output = Cursor::new(Vec::new());
    pixels.write_to(&mut output, image::ImageFormat::Png)?;
    let result = output.into_inner();
    ensure!(result.len() <= 8 * 1024 * 1024, "Image exceeds 8 MiB");
    Ok(result)
}

fn decode_image(bytes: &[u8]) -> Result<GrayImage> {
    ensure!(bytes.len() <= 8 * 1024 * 1024, "Image exceeds 8 MiB");
    let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(32000);
    limits.max_image_height = Some(32000);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let rgba = reader.decode()?.into_rgba8();
    validate_pixels(rgba.width(), rgba.height())?;
    Ok(composite_white(&rgba))
}

fn composite_white(rgba: &image::RgbaImage) -> GrayImage {
    GrayImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let p = rgba.get_pixel(x, y).0;
        let luma = (299 * u32::from(p[0]) + 587 * u32::from(p[1]) + 114 * u32::from(p[2])) / 1000;
        Luma([((luma * u32::from(p[3]) + 255 * (255 - u32::from(p[3]))) / 255) as u8])
    })
}
