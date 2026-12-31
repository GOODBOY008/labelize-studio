use super::*;
use labelize::{
    native::{Align, Command, InkBox, ResidentText, ZplText},
    template::FieldOrigin,
};

#[derive(Clone, Copy)]
pub(super) struct Page {
    pub dpmm: i32,
    pub target: Target,
}

// Keep the SDK cause in the error chain until the fixed-layer decision
// is made. Location is attached only when returning the rejection.
#[derive(Debug)]
struct Caption;
impl std::fmt::Display for Caption {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Barcode caption")
    }
}

pub(super) fn locate_error(
    doc: &DesignDocument,
    lang: TemplateLanguage,
    index: usize,
    error: anyhow::Error,
) -> anyhow::Error {
    crate::feedback::Location::template(doc, lang.document_kind(), index, error.is::<Caption>())
        .attach(error)
}

pub(super) fn object(
    job: &mut NativeJob,
    lang: TemplateLanguage,
    profile: &PrinterProfile,
    doc: &DesignDocument,
    index: usize,
    o: &DesignObject,
    page: Page,
) -> Result<()> {
    if o.kind.is_shape() {
        return dpl::shape(job, o, page);
    }
    let Page { dpmm, target } = page;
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
    let (caption, plan) = symbols::native_field(&sample, target, dpmm)?;
    let command = plan.command;
    let name = command.kind();
    write(name, command, &sample.text)?;
    if let Some(line) = plan.measured.layout.caption {
        field
            .text(&caption, Some((line.y, line.height)))
            .and_then(|command| write(&format!("{name}-caption"), command, &caption))
            .context(Caption)?;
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
        let x = symbols::horizontal(style.horizontal);
        let y = symbols::vertical(style.vertical);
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
            style.font == TextFont::Document || !font.is_empty(),
            "Choose Document font or configure a matching device font"
        );
        let font = self
            .target
            .font_checked(font, self.profile.encoding == TemplateEncoding::Utf8)?;
        Ok(font.plan_line(
            self.area,
            sample,
            ResidentText {
                height_dots: self.size,
                horizontal: if caption.is_some() { Align::Center } else { x },
                vertical: y,
                caption_top: caption.map(|(top, _)| top),
                reverse: style.background == Background::Black,
                wrap: style.wrap,
            },
        )?)
    }
}
