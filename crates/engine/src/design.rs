//! Native engine implementation. The document schema is shared with Studio.
use crate::{validate_media, validate_pixels};
use anyhow::{ensure, Context, Result};
use image::{GrayImage, Luma};
use labelize::elements::{
    graphic_field::{GraphicField, GraphicFieldFormat, GraphicFieldMode},
    label_element::LabelElement,
    label_position::LabelPosition,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io::Cursor};
mod print_template;
mod render;
mod scene;
mod symbols;
#[path = "../../core/src/design/template.rs"]
mod template;
mod zpl_template;
pub use print_template::{PrinterProfile, TemplateEncoding, TemplateLanguage};
include!("../../core/src/design/model.rs");
impl DesignDocument {
    pub fn to_label(&self, dpmm: i32) -> Result<labelize::LabelInfo> {
        self.validate(dpmm)?;
        let pixels = render::document(self.with_samples()?.as_ref(), dpmm)?;
        let mut label = labelize::LabelInfo {
            label_width_mm: Some(self.width_mm),
            label_height_mm: Some(self.height_mm),
            ..Default::default()
        };
        label
            .elements
            .push(LabelElement::GraphicField(pack(&pixels, 0, 0)));
        Ok(label)
    }

    pub fn render_pixels(
        &self,
        dpmm: i32,
        mode: crate::RenderMode,
        scale: u32,
        antialias: bool,
    ) -> Result<GrayImage> {
        self.validate(dpmm)?;
        let design = self.with_samples()?;
        if mode == crate::RenderMode::Vector {
            scene::Scene::new(&design, dpmm)?.raster(scale, antialias)
        } else {
            ensure!(scale == 1, "Raster output does not support PNG scaling");
            let mut pixels = render::document(&design, dpmm)?;
            let size = (
                render::canvas_extent(self.width_mm, dpmm),
                render::canvas_extent(self.height_mm, dpmm),
            );
            if pixels.dimensions() != size {
                let mut canvas = GrayImage::from_pixel(size.0, size.1, Luma([255]));
                image::imageops::overlay(&mut canvas, &pixels, 0, 0);
                pixels = canvas;
            }
            if !antialias {
                for p in pixels.pixels_mut() {
                    p[0] = if p[0] < 128 { 0 } else { 255 };
                }
            }
            Ok(pixels)
        }
    }

    pub fn vector_pdf(&self, dpmm: i32) -> Result<Vec<u8>> {
        self.validate(dpmm)?;
        scene::Scene::new(self.with_samples()?.as_ref(), dpmm)?.pdf()
    }

    pub(crate) fn zpl_pixels(&self, dpmm: i32) -> Result<GrayImage> {
        let pixels = self.render_pixels(dpmm, crate::RenderMode::Raster, 1, false)?;
        ensure!(
            pixels.width() >= 2,
            "ZPL print width must be at least two dots"
        );
        Ok(pixels)
    }

    pub fn to_zpl(&self, dpmm: i32) -> Result<String> {
        let pixels = self.zpl_pixels(dpmm)?;
        Self::bitmap_zpl(pixels, dpmm)
    }

    fn bitmap_zpl(pixels: GrayImage, dpmm: i32) -> Result<String> {
        let (width, height) = pixels.dimensions();
        let image = image::DynamicImage::ImageLuma8(pixels).into_rgba8();
        let options = labelize::ReverseOptions {
            dpmm,
            ..Default::default()
        };
        let mut zpl = labelize::image_to_zpl(&image, &options)?;
        let start = Self::zpl_page(width, height, dpmm)?;
        ensure!(zpl.starts_with("^XA"), "Invalid graphic field start");
        zpl.replace_range(..3, start.trim_end());
        Ok(zpl)
    }

    fn zpl_page(width: u32, height: u32, dpmm: i32) -> Result<String> {
        Ok(
            labelize::native::Target::new(labelize::Language::Zpl, dpmm, height)?
                .page(width, labelize::native::Media::Printer)?
                .start,
        )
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

fn pack(pixels: &GrayImage, x: i32, y: i32) -> GraphicField {
    let row_bytes = pixels.width().div_ceil(8) as usize;
    let mut data = vec![0; row_bytes * pixels.height() as usize];
    for (px, py, p) in pixels.enumerate_pixels() {
        if p[0] < 128 {
            data[py as usize * row_bytes + px as usize / 8] |= 0x80 >> (px % 8);
        }
    }
    GraphicField {
        reverse_print: Default::default(),
        position: LabelPosition {
            x,
            y,
            ..Default::default()
        },
        format: GraphicFieldFormat::Raw,
        data_bytes: data.len() as i32,
        total_bytes: data.len() as i32,
        row_bytes: row_bytes as i32,
        data,
        magnification_x: 1,
        magnification_y: 1,
        mode: GraphicFieldMode::Or,
        zero_bits_black: false,
    }
}
