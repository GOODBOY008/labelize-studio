//! Portable host-filled templates. Only declared byte ranges in the native
//! command stream are substituted; graphics and fixed fields remain opaque.
use super::{
    template::{parts, Part},
    *,
};
use labelize::native::{Media, Target, TemplateWriter as NativeJob};
use labelize::template::{encode_expression, ExpressionPart};
mod dpl;
mod native;

#[path = "../../../core/src/design/profiles.rs"]
mod profiles;
pub use profiles::{PrinterProfile, TemplateEncoding, TemplateLanguage};
pub(super) fn expression(text: &str) -> Result<String> {
    Ok(encode_expression(parts(text)?.into_iter().map(
        |part| match part {
            Part::Field(name) => ExpressionPart::Variable(name),
            Part::Literal(value) => ExpressionPart::Literal(value),
        },
    ))?)
}

#[derive(Clone, Copy)]
struct Rect {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}
impl Rect {
    fn object(o: &DesignObject, dpmm: i32) -> Self {
        let dots = |v: f64| (v * f64::from(dpmm)).round() as u32;
        let (w, h) = o.bounds_size();
        Self {
            x: dots(o.x),
            y: dots(o.y),
            w: dots(w),
            h: dots(h),
        }
    }

    fn intersects(self, b: Self) -> bool {
        self.x < b.x + b.w && b.x < self.x + self.w && self.y < b.y + b.h && b.y < self.y + self.h
    }
}

impl DesignDocument {
    pub fn to_zpl_template(&self, dpmm: i32) -> Result<String> {
        Ok(String::from_utf8(
            self.to_print_template(TemplateLanguage::Zpl, dpmm)?,
        )?)
    }

    pub fn to_print_template(&self, language: TemplateLanguage, dpmm: i32) -> Result<Vec<u8>> {
        let (writer, media, background) = self.template_layers_for(language, dpmm, false)?;
        Ok(writer.finish_checked(media, &background)?)
    }

    pub(crate) fn compile_template(
        &self,
        language: TemplateLanguage,
        dpmm: i32,
    ) -> Result<labelize::PrintTemplate> {
        let (writer, media, background) = self.template_layers_for(language, dpmm, false)?;
        Ok(writer.finish_with_origins_checked(media, &background)?)
    }

    /// Exercise the same background choice as the actual writer. Retain
    /// opaque field backgrounds but defer variable ink to its own proof.
    pub(crate) fn fixed_program(
        &self,
        language: TemplateLanguage,
        dpmm: i32,
    ) -> Result<(Vec<u8>, Vec<labelize::template::NativeBarcode>)> {
        let (writer, media, background) = self.template_layers_for(language, dpmm, true)?;
        Ok(writer.finish_fixed_checked(media, &background)?)
    }

    fn template_layers_for(
        &self,
        language: TemplateLanguage,
        dpmm: i32,
        fixed_only: bool,
    ) -> Result<(NativeJob, Media, GrayImage)> {
        self.validate(dpmm)?;
        let profile = self.printer_profile(language);
        let lang = labelize::Language::from_name(language.extension())
            .context("Unknown printer language")?;
        let target = Target::new_checked(lang, dpmm, render::canvas_extent(self.height_mm, dpmm))?;
        let page = native::Page { dpmm, target };
        let writer = || match language {
            TemplateLanguage::Zpl => target.zpl_template_checked(),
            _ => target.template_checked(profile.encoding == TemplateEncoding::Utf8),
        };
        let fixed = if language == TemplateLanguage::Dpl {
            dpl::native_background(self, &profile, page, writer()?)?
        } else {
            None
        };
        let native_background = fixed.is_some();
        let mut job = match fixed {
            Some(job) => job,
            None => writer()?,
        };
        let background = self.template_layers(dpmm, language, native_background, |i, o| {
            if fixed_only {
                Ok(())
            } else {
                native::object(&mut job, language, &profile, self, i, o, page)
            }
        })?;
        let media = match (language, profile.epl_gap_dots) {
            (TemplateLanguage::Epl, 0) => Media::EplContinuous,
            (TemplateLanguage::Epl, dots) => Media::EplGap(dots),
            _ => Media::Printer,
        };
        Ok((job, media, background))
    }

    fn template_layers(
        &self,
        dpmm: i32,
        language: TemplateLanguage,
        native_background: bool,
        mut emit: impl FnMut(usize, &DesignObject) -> Result<()>,
    ) -> Result<GrayImage> {
        let width = render::canvas_extent(self.width_mm, dpmm);
        let height = render::canvas_extent(self.height_mm, dpmm);
        let mut canvas = GrayImage::from_pixel(width, height, Luma([255]));
        let mut painted: Vec<(Rect, &DesignObject, String)> = Vec::new();
        let mut problems = Vec::new();
        let mut issues = Vec::new();
        let mut device_failure = false;
        let mut any_variable = false;
        for (i, o) in self
            .objects
            .iter()
            .enumerate()
            .filter(|(_, o)| o.style.visible)
        {
            let rect = Rect::object(o, dpmm);
            let location = || {
                crate::feedback::Location::template(self, language.document_kind(), i + 1, false)
            };
            let label = format!(
                "Object {} ({})",
                i + 1,
                if o.style.name.is_empty() {
                    format!("{:?}", o.kind)
                } else {
                    o.style.name.clone()
                }
            );
            any_variable |= o.variable;
            if let Some((_, _, lower)) = painted.iter().find(|(bounds, prior, _)| {
                bounds.intersects(rect)
                    && (o.style.background != Background::Transparent
                        || !o.variable && prior.style.background == Background::Black)
            }) {
                let detail=format!("{label}: background or foreground ink covers {lower}; use a transparent background or move the layers apart");
                issues.push(location().application(detail.clone()));
                problems.push(detail);
            }
            let result = if o.variable {
                if !native_background && o.style.background != Background::Transparent {
                    let paper = if o.style.background == Background::Black {
                        0
                    } else {
                        255
                    };
                    for y in rect.y..(rect.y + rect.h).min(height) {
                        for x in rect.x..(rect.x + rect.w).min(width) {
                            canvas.put_pixel(x, y, Luma([paper]));
                        }
                    }
                }
                emit(i + 1, o)
            } else if native_background {
                Ok(())
            } else {
                render::paint(&mut canvas, o, self, dpmm)
            };
            if let Err(e) = result {
                let e = native::locate_error(self, language, i + 1, e);
                let detail = format!("{label}: {e:#}");
                if let Some(failure) = e.downcast_ref::<crate::engine::protocol::DeviceFailure>() {
                    device_failure = true;
                    issues.extend(failure.issues.iter().cloned());
                } else {
                    issues.push(location().application(detail.clone()));
                }
                problems.push(detail);
            }
            if o.variable {
                painted.push((rect, o, label));
            }
        }
        if !any_variable {
            let detail = String::from("Bind a visible text or barcode to a variable first");
            issues.push(crate::feedback::Location::device().application(detail.clone()));
            problems.push(detail);
        }
        if !problems.is_empty() {
            let fallback = format!("{} template:\n{}", language.name(), problems.join("\n"));
            if device_failure {
                return Err(crate::engine::protocol::DeviceFailure { issues, fallback }.into());
            }
            anyhow::bail!(fallback);
        }
        Ok(canvas)
    }
}
