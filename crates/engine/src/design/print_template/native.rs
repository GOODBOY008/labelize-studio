use super::*;
use ObjectKind::*;

#[derive(Clone, Copy)]
pub(super) struct Page {
    pub dpmm: i32,
    pub height: u32,
}
impl Page {
    fn dots(self, v: f64) -> u32 {
        (v * f64::from(self.dpmm)).round() as u32
    }
}

fn locate(o: &DesignObject, page: Page, l: u32, t: u32, w: u32, h: u32) -> Rect {
    let (ow, oh) = (page.dots(o.width), page.dots(o.height));
    let (dx, dy, w, h) = match o.style.rotation {
        90 => (oh.saturating_sub(t + h), l, h, w),
        180 => (ow.saturating_sub(l + w), oh.saturating_sub(t + h), w, h),
        270 => (t, ow.saturating_sub(l + w), h, w),
        _ => (l, t, w, h),
    };
    Rect {
        x: page.dots(o.x) + dx,
        y: page.dots(o.y) + dy,
        w,
        h,
    }
}

pub(super) fn kind_name(kind: ObjectKind) -> &'static str {
    match kind {
        Text => "text",
        Code128 => "code128",
        Code39 => "code39",
        Ean13 => "ean13",
        Ean8 => "ean8",
        Upca => "upca",
        Itf => "itf",
        Qr => "qr",
        DataMatrix => "datamatrix",
        Pdf417 => "pdf417",
        Aztec => "aztec",
        _ => "graphic",
    }
}

struct Field<'a> {
    lang: TemplateLanguage,
    profile: &'a PrinterProfile,
    index: usize,
    o: &'a DesignObject,
    page: Page,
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
    ensure!(
        o.style.background != Background::Black,
        "Reverse-color fields are unavailable for this target"
    );
    let page = Page {
        dpmm,
        height: render::canvas_extent(doc.height_mm, dpmm),
    };
    if o.kind.is_shape() {
        return dpl::shape(job, o, page);
    }
    let mut sample = o.clone();
    if o.variable {
        sample.text = o.sample_text(&doc.samples)?;
    }
    let ctx = Field {
        lang,
        profile,
        index,
        o,
        page,
    };
    if o.kind == Text {
        return ctx.text(job, &sample.text, false, None);
    }
    ctx.barcode(job, sample)
}

impl Field<'_> {
    fn text(
        &self,
        job: &mut NativeJob,
        sample: &str,
        caption: bool,
        caption_y: Option<u32>,
    ) -> Result<()> {
        let o = self.o;
        ensure!(
            o.style.font == TextFont::Document || !self.profile.font.is_empty(),
            "Choose Document font or configure a matching device font"
        );
        ensure!(
            !o.style.wrap && !sample.chars().any(char::is_control),
            "Use a single line for this printer text field"
        );
        let size = self.page.dots(o.font_mm).max(1);
        let lang = labelize::Language::from_name(self.lang.extension())
            .context("Unknown printer language")?;
        let target = labelize::native::Target::new(lang, self.page.dpmm, self.page.height)?;
        let font = target.font(
            &self.profile.font,
            self.profile.encoding == TemplateEncoding::Utf8,
        )?;
        let extent = font.measure(sample, size, caption)?;
        let (width, height) = (extent.width, extent.height);
        let (ow, oh) = (self.page.dots(o.width), self.page.dots(o.height));
        ensure!(
            width <= ow && height <= oh,
            "Sample text exceeds the object at this device font size"
        );
        let x = render::horizontal(
            i64::from(ow - width),
            if caption {
                HorizontalAlign::Center
            } else {
                o.style.horizontal
            },
        ) as u32;
        let y = caption_y
            .unwrap_or_else(|| render::vertical(i64::from(oh - height), o.style.vertical) as u32);
        ensure!(
            y + height <= oh + 1,
            "Device caption exceeds the object's height"
        );
        let pos = locate(o, self.page, x, y, width, height);
        let command = font.command(pos.x, pos.y, symbols::orientation(o), extent)?;
        let kind = if caption {
            format!("{}-caption", kind_name(o.kind))
        } else {
            "text".into()
        };
        self.write(job, &kind, command, sample)
    }

    fn write(
        &self,
        job: &mut NativeJob,
        kind: &str,
        command: labelize::native::Command,
        sample: &str,
    ) -> Result<()> {
        let expr = self
            .o
            .variable
            .then(|| expression(&self.o.text))
            .transpose()?;
        job.push(self.index, kind, command, expr.as_deref(), sample)?;
        Ok(())
    }

    fn barcode(&self, job: &mut NativeJob, sample: DesignObject) -> Result<()> {
        let (layout, command) =
            symbols::native_field(&sample, self.lang, self.page.dpmm, self.page.height)?;
        self.write(job, layout.resolved.name(), command, &sample.text)?;
        if layout.text_height > 0 {
            self.text(job, &layout.caption, true, Some(layout.text_y))?;
        }
        Ok(())
    }
}
