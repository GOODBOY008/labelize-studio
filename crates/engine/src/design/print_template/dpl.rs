use super::{native::Page, *};

// Native records can be moved to the background only when no later layer
// erases their ink. Otherwise the shared compositor resolves the fixed layers.
pub(super) fn native_background(
    doc: &DesignDocument,
    profile: &PrinterProfile,
    page: Page,
    mut job: NativeJob,
) -> Result<Option<NativeJob>> {
    let dpmm = page.dpmm;
    let mut earlier = Vec::new();
    for (index, o) in doc
        .objects
        .iter()
        .enumerate()
        .filter(|(_, o)| o.style.visible)
    {
        let bounds = Rect::object(o, dpmm);
        if o.style.background != Background::Transparent
            && earlier
                .iter()
                .any(|&(rect, lower)| ink_intersects(rect, lower, bounds, dpmm))
        {
            return Ok(None);
        }
        if o.variable {
            continue;
        }
        // Studio knows which layers require its own compositor. Writer
        // errors can never stand in for this explicit document decision.
        let needs_font = (o.kind == ObjectKind::Text
            || (o.kind.is_barcode() && o.style.human_readable && !o.kind.is_matrix()))
            && ((o.style.font == TextFont::Document && !doc.font.is_empty())
                || (o.style.font != TextFont::Document && profile.font.is_empty()));
        if matches!(o.kind, ObjectKind::Image | ObjectKind::Ellipse)
            || o.kind == ObjectKind::Rectangle && o.style.corner_radius_mm > 0.
            || o.kind == ObjectKind::Line
                && !matches!(
                    o.style.line_direction,
                    LineDirection::Horizontal | LineDirection::Vertical
                )
            || needs_font
        {
            return Ok(None);
        }
        if let Err(e) = native::object(
            &mut job,
            TemplateLanguage::Dpl,
            profile,
            doc,
            index + 1,
            o,
            page,
        ) {
            if fixed_alternative(&e) {
                // Discard the partial writer. The caller replays only the
                // fixed artwork, retaining its pre-composition evidence.
                return Ok(None);
            }
            return Err(native::locate_error(
                doc,
                TemplateLanguage::Dpl,
                index + 1,
                e,
            ));
        }
        earlier.push((bounds, o));
    }
    Ok(Some(job))
}

fn fixed_alternative(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<labelize::native::DeviceIssue>()
        .is_some_and(labelize::native::DeviceIssue::permits_fixed_artwork)
}

pub(super) fn shape(job: &mut NativeJob, o: &DesignObject, page: Page) -> Result<()> {
    let dots = |mm: f64| (mm * f64::from(page.dpmm)).round() as u32;
    let (w, h) = o.bounds_size();
    let mut p = Rect {
        x: dots(o.x),
        y: dots(o.y),
        w: dots(w),
        h: dots(h),
    };
    let stroke = dots(o.stroke_mm).max(1);
    let filled = o.kind == ObjectKind::Line || o.style.filled;
    if o.kind == ObjectKind::Line {
        p = line_bounds(p, o, stroke).context("DPL native lines must be horizontal or vertical")?;
    }
    job.dpl_rectangle_checked(p.x, p.y, p.w, p.h, (!filled).then_some(stroke))?;
    Ok(())
}

fn line_bounds(mut rect: Rect, o: &DesignObject, stroke: u32) -> Option<Rect> {
    let horizontal = match o.style.line_direction {
        LineDirection::Horizontal => true,
        LineDirection::Vertical => false,
        _ => return None,
    } ^ matches!(o.style.rotation, 90 | 270);
    if horizontal {
        rect.y += rect.h.saturating_sub(stroke) / 2;
        rect.h = stroke;
    } else {
        rect.x += rect.w.saturating_sub(stroke) / 2;
        rect.w = stroke;
    }
    Some(rect)
}

// A white field inside a previously drawn frame has no earlier ink to erase.
fn ink_intersects(rect: Rect, o: &DesignObject, upper: Rect, dpmm: i32) -> bool {
    if !rect.intersects(upper) {
        return false;
    }
    let stroke = (o.stroke_mm * f64::from(dpmm)).round().max(1.) as u32;
    if o.kind == ObjectKind::Line {
        return line_bounds(rect, o, stroke).is_none_or(|line| line.intersects(upper));
    }
    if o.kind == ObjectKind::Rectangle && !o.style.filled {
        return upper.x < rect.x + stroke
            || upper.y < rect.y + stroke
            || upper.x + upper.w > (rect.x + rect.w).saturating_sub(stroke)
            || upper.y + upper.h > (rect.y + rect.h).saturating_sub(stroke);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_an_explicit_fixed_alternative_can_discard_the_writer() {
        use labelize::native::Barcode;
        let target = Target::new(labelize::Language::Dpl, 12, 480).unwrap();
        let refusal = target
            .module_checked(Barcode::DataMatrix { rectangular: false }, 4, false)
            .unwrap_err();
        let text = refusal.to_string();
        assert!(fixed_alternative(
            &anyhow::Error::new(refusal).context("caption")
        ));
        assert!(!fixed_alternative(&anyhow::anyhow!(text)));
        let bad = Barcode::Code128.resolve_quiet_checked(9).unwrap_err();
        assert!(!fixed_alternative(&anyhow::Error::new(bad)));
        let broken = labelize::LabelizeError::Encode("Unexpected printer writer failure".into());
        assert!(!fixed_alternative(&anyhow::Error::new(broken)));
    }
}
