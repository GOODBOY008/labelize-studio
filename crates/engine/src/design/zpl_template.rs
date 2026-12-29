//! Emit one host-filled format. Static ink is composited in design order;
//! native fields are additive, so a later opaque layer cannot erase one.
use super::{print_template::expression, *};
use std::fmt::Write;

impl DesignDocument {
    pub fn to_zpl_template(&self, dpmm: i32) -> Result<String> {
        self.validate(dpmm)?;
        let width = render::canvas_extent(self.width_mm, dpmm);
        let height = render::canvas_extent(self.height_mm, dpmm);
        ensure!(width >= 2, "ZPL print width must be at least two dots");
        let mut native = String::new();
        let background = self.template_layers(dpmm, TemplateLanguage::Zpl, false, |_, o| {
            self.native_field(o, dpmm, &mut native)
        })?;
        let mut zpl = if background.as_raw().iter().any(|&p| p < 128) {
            let mut out = Self::bitmap_zpl(background, dpmm)?;
            let end = out
                .strip_suffix("^XZ\n")
                .context("Invalid graphic field ending")?
                .len();
            out.truncate(end);
            out
        } else {
            Self::zpl_page(width, height, dpmm)?
        };
        writeln!(zpl, "^CI28\n{native}^XZ")?;
        Ok(zpl)
    }

    fn native_field(&self, o: &DesignObject, dpmm: i32, out: &mut String) -> Result<()> {
        // The source carries only escaped literals and named slots. It never carries sample data.
        let expression = expression(&o.text)?;
        let mut sample = o.clone();
        sample.text = o.sample_text(&self.samples)?;
        let dots = |mm: f64| (mm * f64::from(dpmm)).round() as u32;
        let (x, y, w, h) = (dots(o.x), dots(o.y), dots(o.width), dots(o.height));
        let orientation = match o.style.rotation {
            90 => 'R',
            180 => 'I',
            270 => 'B',
            _ => 'N',
        };
        let font_size = dots(o.font_mm).max(1);
        let font = if self.printer_font.is_empty() {
            format!("^A0{orientation},{font_size},{font_size}")
        } else {
            format!(
                "^A@{orientation},{font_size},{font_size},{}",
                self.printer_font
            )
        };
        // ^FO locates the top-left of the rotated field. Transform its local bounding rectangle.
        let origin = |left: u32, top: u32, width: u32, height: u32| {
            let (dx, dy) = match o.style.rotation {
                90 => (h.saturating_sub(top + height), left),
                180 => (
                    w.saturating_sub(left + width),
                    h.saturating_sub(top + height),
                ),
                270 => (top, w.saturating_sub(left + width)),
                _ => (left, top),
            };
            let reverse = if o.style.background == Background::Black {
                "^FR"
            } else {
                ""
            };
            format!("^FO{},{}{reverse}", x + dx, y + dy)
        };
        if o.kind == ObjectKind::Text {
            ensure!(
                !self.printer_font.is_empty() || sample.text.chars().all(|ch| ch as u32 <= 255),
                "Set the device font path for this Unicode text (for example E:MYFONT.TTF)"
            );
            ensure!(
                !self.printer_font.is_empty()
                    || !matches!(o.style.font, TextFont::BoldMonospace | TextFont::Monospace),
                "Select Document font and specify the matching printer font"
            );
            let step = (f64::from(font_size) * o.style.line_spacing).ceil().max(1.) as u32;
            let lines = sample.text.lines().count().max(1) as u32;
            let text_h = font_size + (lines - 1) * step;
            ensure!(text_h <= h, "Text height exceeds the object");
            ensure!(
                !o.style.wrap || o.style.vertical == VerticalAlign::Top,
                "Wrapped variable text requires top vertical alignment"
            );
            let top = render::vertical(i64::from(h - text_h), o.style.vertical) as u32;
            let use_block = o.style.wrap
                || lines > 1
                || o.style.rotation != 0
                || o.style.horizontal != HorizontalAlign::Left;
            let position = origin(0, top, w, if o.style.wrap { h } else { text_h });
            let mut commands = format!("{position}{font}");
            let kind = if use_block {
                let align = match o.style.horizontal {
                    HorizontalAlign::Left => 'L',
                    HorizontalAlign::Center => 'C',
                    HorizontalAlign::Right => 'R',
                };
                let max_lines = if o.style.wrap {
                    1 + (h - font_size) / step
                } else {
                    lines
                };
                write!(
                    commands,
                    "^FB{w},{max_lines},{},{align},0",
                    i64::from(step) - i64::from(font_size)
                )?;
                "block"
            } else {
                "text"
            };
            return field(out, kind, &commands, "", &expression);
        }
        let (layout, command) = symbols::native_field(
            &sample,
            TemplateLanguage::Zpl,
            dpmm,
            render::canvas_extent(self.height_mm, dpmm),
        )?;
        let kind = layout.resolved.name();
        writeln!(out, "^FXLabelize field {kind}^FS")?;
        write!(out, "{}{expression}{}", command.head, command.tail)?;
        if layout.text_height > 0 {
            let position = origin(0, layout.text_y, w, layout.text_height);
            let commands = format!("{position}{font}^FB{w},1,0,C,0");
            field(out, &format!("{kind}-caption"), &commands, "", &expression)?;
        }
        Ok(())
    }
}

fn field(
    out: &mut String,
    kind: &str,
    commands: &str,
    prefix: &str,
    expression: &str,
) -> Result<()> {
    writeln!(
        out,
        "^FXLabelize field {kind}^FS\n{commands}^FH^FD{prefix}{expression}^FS"
    )?;
    Ok(())
}
