use super::*;
use labelize::{
    native::{Align, Command, InkBox, ZplText},
    template::FieldOrigin,
};

#[derive(Clone, Copy)]
pub(super) struct Page {
    pub dpmm: i32,
}

fn horizontal(value: HorizontalAlign) -> Align {
    match value {
        HorizontalAlign::Left => Align::Start,
        HorizontalAlign::Center => Align::Center,
        HorizontalAlign::Right => Align::End,
    }
}

fn vertical(value: VerticalAlign) -> Align {
    match value {
        VerticalAlign::Top => Align::Start,
        VerticalAlign::Middle => Align::Center,
        VerticalAlign::Bottom => Align::End,
    }
}

pub(super) fn object(
    job: &mut NativeJob,
    lang: TemplateLanguage,
    profile: &PrinterProfile,
    doc: &DesignDocument,
    index: usize,
    o: &DesignObject,
    dpmm: i32,
) -> Result<()> {
    if o.kind.is_shape() {
        return dpl::shape(job, o, Page { dpmm });
    }
    let language =
        labelize::Language::from_name(lang.extension()).context("Unknown printer language")?;
    let target = Target::new_checked(language, dpmm, render::canvas_extent(doc.height_mm, dpmm))?;
    let mut sample = o.clone();
    if o.variable {
        sample.text = o.sample_text(&doc.samples)?;
    }
    let area = symbols::area(o, dpmm);
    let origin = FieldOrigin {
        object: Some(index),
        expected: Some(area.displayed()?),
    };
    let expr = o.variable.then(|| expression(&o.text)).transpose()?;
    let mut write = |kind: &str, cmd: Command, value: &str| -> Result<()> {
        Ok(job.push_field_checked(origin, kind, cmd, expr.as_deref(), value)?)
    };
    let field = Field {
        o,
        profile,
        target,
        area,
        zpl: lang == TemplateLanguage::Zpl,
        size: (o.font_mm * f64::from(dpmm)).round().max(1.) as u32,
    };
    if o.kind == ObjectKind::Text {
        let command = field.text(&sample.text, None)?;
        return write(command.kind(), command, &sample.text);
    }
    let (layout, command) = symbols::native_field(&sample, target, dpmm)?;
    let name = command.kind();
    write(name, command, &sample.text)?;
    if layout.text_height > 0 {
        field
            .text(&layout.caption, Some((layout.text_y, layout.text_height)))
            .and_then(|command| write(&format!("{name}-caption"), command, &layout.caption))
            .map_err(|e| {
                crate::feedback::Location::template(doc, lang.document_kind(), index, true)
                    .attach(e)
            })?;
    }
    Ok(())
}

struct Field<'a> {
    o: &'a DesignObject,
    profile: &'a PrinterProfile,
    target: Target,
    area: InkBox,
    zpl: bool,
    size: u32,
}

impl Field<'_> {
    fn text(&self, sample: &str, caption: Option<(u32, u32)>) -> Result<Command> {
        let style = &self.o.style;
        let font = &self.profile.font;
        let x = horizontal(style.horizontal);
        let y = vertical(style.vertical);
        if self.zpl {
            ensure!(
                caption.is_some()
                    || !font.is_empty()
                    || !matches!(style.font, TextFont::BoldMonospace | TextFont::Monospace),
                "Select Document font and specify the matching printer font"
            );
            let text = ZplText {
                font,
                size: self.size,
                horizontal: x,
                vertical: y,
                wrap: style.wrap,
                line_spacing: style.line_spacing,
                reverse: style.background == Background::Black,
            };
            return Ok(match caption {
                Some((top, height)) => self
                    .target
                    .zpl_caption_checked(self.area, text, top, height)?,
                None => self.target.zpl_text_checked(self.area, text, sample)?,
            });
        }
        ensure!(
            style.background != Background::Black,
            "Reverse-color fields are unavailable for this target"
        );
        ensure!(
            style.font == TextFont::Document || !font.is_empty(),
            "Choose Document font or configure a matching device font"
        );
        ensure!(!style.wrap, "Use a single line for this printer text field");
        let font = self
            .target
            .font_checked(font, self.profile.encoding == TemplateEncoding::Utf8)?;
        let extent = font.measure_checked(sample, self.size, caption.is_some())?;
        Ok(font.aligned_command_checked(
            self.area,
            extent,
            if caption.is_some() { Align::Center } else { x },
            y,
            caption.map(|(top, _)| top),
        )?)
    }
}
