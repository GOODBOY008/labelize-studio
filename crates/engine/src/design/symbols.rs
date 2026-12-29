use super::*;
use ab_glyph::FontRef;
use image::imageops::{self, FilterType};
use labelize::{
    elements::{barcode_qr::QrErrorCorrectionLevel, field_orientation::FieldOrientation},
    native::{Barcode, InkBox, Target},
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

/// Object alignment and layer order are editor choices. Device constraints
/// and the corresponding printer command come from the same engine.
pub(super) fn native_field(
    o: &DesignObject,
    lang: TemplateLanguage,
    dpmm: i32,
    page_height: u32,
) -> Result<(SymbolLayout, labelize::native::Command)> {
    let language =
        labelize::Language::from_name(lang.extension()).context("Unknown printer language")?;
    let target = Target::new(language, dpmm, page_height)?;
    let spec = barcode(o)?;
    let dots = |v: f64| (v * f64::from(dpmm)).round() as u32;
    let (w, h) = (dots(o.width), dots(o.height));
    let encoded = spec.encode(&o.text)?;
    let mut symbol = layout_encoded(o, w, h, dpmm, &encoded)?;
    let module = target.module(spec, symbol.module, o.style.module_mm == 0.)?;
    if module != symbol.module {
        let mut adjusted = o.clone();
        adjusted.style.module_mm = f64::from(module) / f64::from(dpmm);
        symbol = layout_encoded(&adjusted, w, h, dpmm, &encoded)?;
    }
    let (left, top) = (symbol.x as u32, symbol.y as u32);
    let width = symbol.source.width() * module;
    let height = symbol.target_h;
    let orientation = orientation(o);
    let (dx, dy) = match o.style.rotation {
        90 => (h.saturating_sub(top + height), left),
        180 => (
            w.saturating_sub(left + width),
            h.saturating_sub(top + height),
        ),
        270 => (top, w.saturating_sub(left + width)),
        _ => (left, top),
    };
    let ink = InkBox {
        x: dots(o.x) + dx,
        y: dots(o.y) + dy,
        width,
        height,
        orientation,
    };
    let kind = encoded.for_target(target);
    let command = target.barcode(kind, ink, module, o.style.background == Background::Black)?;
    Ok((symbol, command))
}

pub(super) fn draw(
    canvas: &mut GrayImage,
    o: &DesignObject,
    font: &FontRef<'_>,
    dpmm: i32,
) -> Result<()> {
    let layout = layout(o, canvas.width(), canvas.height(), dpmm)?;
    let scaled = imageops::resize(
        &layout.source,
        layout.source.width() * layout.module,
        layout.target_h,
        FilterType::Nearest,
    );
    imageops::overlay(canvas, &scaled, layout.x, layout.y);
    if layout.text_height > 0 {
        let mut text = GrayImage::from_pixel(canvas.width(), layout.text_height, Luma([255]));
        let mut text_object = o.clone();
        text_object.style.horizontal = HorizontalAlign::Center;
        text_object.style.vertical = VerticalAlign::Top;
        text_object.style.wrap = false;
        render::draw_text(&mut text, &layout.caption, &text_object, font, dpmm)?;
        imageops::overlay(canvas, &text, 0, layout.text_y as i64);
    }
    Ok(())
}

pub(super) struct SymbolLayout {
    pub resolved: Barcode,
    pub source: GrayImage,
    pub caption: String,
    pub module: u32,
    pub target_h: u32,
    pub x: i64,
    pub y: i64,
    pub text_height: u32,
    pub text_y: u32,
}

/// The two backends share module sizing, quiet zones, caption and alignment.
pub(super) fn layout(o: &DesignObject, width: u32, height: u32, dpmm: i32) -> Result<SymbolLayout> {
    layout_encoded(o, width, height, dpmm, &barcode(o)?.encode(&o.text)?)
}

fn layout_encoded(
    o: &DesignObject,
    width: u32,
    height: u32,
    dpmm: i32,
    encoded: &labelize::native::Symbol,
) -> Result<SymbolLayout> {
    let source = composite_white(&encoded.modules);
    let caption = encoded.caption.clone();
    let quiet = u32::from(if o.style.quiet_modules == 0 {
        encoded.resolved.symmetric_quiet()
    } else {
        o.style.quiet_modules
    });
    let hri = o.style.human_readable && !o.kind.is_matrix();
    let text_height = if hri {
        (o.font_mm * dpmm as f64).ceil() as u32
    } else {
        0
    };
    let gap = if hri {
        (0.5 * dpmm as f64).round() as u32
    } else {
        0
    };
    ensure!(
        text_height + gap < height,
        "Barcode caption leaves no room for bars"
    );
    let available_h = height - text_height - gap;
    let total_w = source.width() + quiet * 2;
    let total_h = source.height() + quiet * 2;
    let automatic = if o.kind.is_matrix() {
        (width / total_w).min(available_h / total_h)
    } else {
        width / total_w
    };
    let module = if o.style.module_mm == 0. {
        automatic
    } else {
        (o.style.module_mm * dpmm as f64).round() as u32
    };
    ensure!(module > 0 && module <= automatic, "Barcode does not fit at the selected module size; enlarge the object or use automatic sizing");
    let target_h = if o.kind.is_matrix() {
        source.height() * module
    } else {
        available_h
    };
    let x = render::horizontal((width - total_w * module) as i64, o.style.horizontal)
        + (quiet * module) as i64;
    let y = if o.kind.is_matrix() {
        render::vertical((available_h - total_h * module) as i64, o.style.vertical)
            + (quiet * module) as i64
    } else {
        0
    };
    Ok(SymbolLayout {
        resolved: encoded.resolved,
        source,
        caption,
        module,
        target_h,
        x,
        y,
        text_height,
        text_y: available_h + gap,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn editor_hints_match_the_engine_without_linking_it_to_the_host() {
        for kind in ObjectKind::BARCODES {
            let spec = barcode(&DesignObject::new(kind)).unwrap();
            assert_eq!(kind.minimum_quiet(), spec.symmetric_quiet(), "{kind:?}");
        }
    }
}
