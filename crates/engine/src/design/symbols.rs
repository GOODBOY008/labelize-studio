use super::*;
use ab_glyph::FontRef;
use image::imageops::{self, FilterType};
use labelize::{
    elements::{barcode_qr::QrErrorCorrectionLevel, field_orientation::FieldOrientation},
    native::{Align, Barcode, InkBox, ModuleSize, NativeField, Symbol, SymbolOptions, Target},
};

pub(super) fn barcode(o: &DesignObject) -> Result<Barcode> {
    Ok(match o.kind {
        ObjectKind::Code128 => Barcode::Code128,
        ObjectKind::Code39 => Barcode::Code39,
        ObjectKind::Ean13 => Barcode::Ean13,
        ObjectKind::Ean8 => Barcode::Ean8,
        ObjectKind::Upca => Barcode::Upca,
        ObjectKind::Itf => Barcode::Itf,
        ObjectKind::Qr => Barcode::Qr(match o.style.qr_ecc {
            QrEcc::L => QrErrorCorrectionLevel::L,
            QrEcc::M => QrErrorCorrectionLevel::M,
            QrEcc::Q => QrErrorCorrectionLevel::Q,
            QrEcc::H => QrErrorCorrectionLevel::H,
        }),
        ObjectKind::DataMatrix => Barcode::DataMatrix {
            rectangular: o.style.matrix_shape != MatrixShape::Square,
        },
        ObjectKind::Pdf417 => Barcode::Pdf417 {
            security: o.style.pdf417_security,
            columns: o.style.pdf417_columns,
        },
        ObjectKind::Aztec => Barcode::Aztec,
        _ => anyhow::bail!("Not a barcode object"),
    })
}

pub(super) fn orientation(o: &DesignObject) -> FieldOrientation {
    match o.style.rotation {
        90 => FieldOrientation::Rotated90,
        180 => FieldOrientation::Rotated180,
        270 => FieldOrientation::Rotated270,
        _ => FieldOrientation::Normal,
    }
}

pub(super) fn area(o: &DesignObject, dpmm: i32) -> InkBox {
    let dots = |v: f64| (v * f64::from(dpmm)).round() as u32;
    InkBox {
        x: dots(o.x),
        y: dots(o.y),
        width: dots(o.width),
        height: dots(o.height),
        orientation: orientation(o),
    }
}

pub(super) fn horizontal(value: HorizontalAlign) -> Align {
    match value {
        HorizontalAlign::Left => Align::Start,
        HorizontalAlign::Center => Align::Center,
        HorizontalAlign::Right => Align::End,
    }
}

pub(super) fn vertical(value: VerticalAlign) -> Align {
    match value {
        VerticalAlign::Top => Align::Start,
        VerticalAlign::Middle => Align::Center,
        VerticalAlign::Bottom => Align::End,
    }
}

// Studio supplies document choices. The SDK owns all fitting, caption
// reservations, required quiet margins and device rounding.
fn options(o: &DesignObject, symbol: &Symbol, dpmm: i32) -> SymbolOptions {
    let style = &o.style;
    let caption = if style.human_readable {
        symbol.caption_space((o.font_mm * f64::from(dpmm)).ceil() as u32, dpmm as u32)
    } else {
        None
    };
    SymbolOptions {
        caption,
        horizontal: horizontal(style.horizontal),
        vertical: vertical(style.vertical),
        module: if style.module_mm == 0. {
            ModuleSize::Automatic
        } else {
            ModuleSize::Millimeters(style.module_mm)
        },
        quiet_modules: style.quiet_modules,
        reverse: style.background == Background::Black,
    }
}

pub(super) fn native_field(
    o: &DesignObject,
    target: Target,
    dpmm: i32,
) -> Result<(String, NativeField)> {
    let symbol = barcode(o)?
        .encode_checked(&o.text)
        .map_err(|issue| issue.at(target))?;
    let field = target.plan_native_field(&symbol, area(o, dpmm), options(o, &symbol, dpmm))?;
    Ok((symbol.caption, field))
}

pub(super) fn draw(
    canvas: &mut GrayImage,
    o: &DesignObject,
    font: &FontRef<'_>,
    dpmm: i32,
) -> Result<()> {
    let layout = layout(o, canvas.width(), canvas.height(), dpmm)?;
    let ink = layout.geometry.body;
    let scaled = imageops::resize(&layout.source, ink.width, ink.height, FilterType::Nearest);
    imageops::overlay(canvas, &scaled, ink.x.into(), ink.y.into());
    if let Some(line) = layout.geometry.caption {
        let mut text = GrayImage::from_pixel(line.width, line.height, Luma([255]));
        let mut text_object = o.clone();
        text_object.style.horizontal = HorizontalAlign::Center;
        text_object.style.vertical = VerticalAlign::Top;
        text_object.style.wrap = false;
        render::draw_text(&mut text, &layout.caption, &text_object, font, dpmm)?;
        imageops::overlay(canvas, &text, line.x.into(), line.y.into());
    }
    Ok(())
}

pub(super) struct SymbolLayout {
    pub source: GrayImage,
    pub caption: String,
    pub geometry: labelize::native::SymbolLayout,
}

pub(super) fn layout(o: &DesignObject, width: u32, height: u32, dpmm: i32) -> Result<SymbolLayout> {
    let symbol = barcode(o)?.encode_checked(&o.text)?;
    let area = InkBox {
        width,
        height,
        ..area(o, dpmm)
    };
    let geometry = symbol.measure_symbol(area, dpmm as u32, options(o, &symbol, dpmm))?;
    Ok(SymbolLayout {
        source: composite_white(&symbol.modules),
        caption: symbol.caption,
        geometry,
    })
}
