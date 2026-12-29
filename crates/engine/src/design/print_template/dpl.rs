use super::{native::Page, *};

// Native records can be moved to the background only when no later layer
// erases their ink. Otherwise the shared compositor resolves the fixed layers.
pub(super) fn native_background(
    doc: &DesignDocument,
    profile: &PrinterProfile,
    dpmm: i32,
    mut job: NativeJob,
) -> Option<NativeJob> {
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
            return None;
        }
        if o.variable {
            continue;
        }
        if matches!(o.kind, ObjectKind::Image | ObjectKind::Ellipse)
            || o.kind == ObjectKind::Rectangle && o.style.corner_radius_mm > 0.
            || o.kind == ObjectKind::Text
                && o.style.font == TextFont::Document
                && !doc.font.is_empty()
        {
            return None;
        }
        native::object(
            &mut job,
            TemplateLanguage::Dpl,
            profile,
            doc,
            index + 1,
            o,
            dpmm,
        )
        .ok()?;
        earlier.push((bounds, o));
    }
    Some(job)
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
    job.dpl_rectangle(p.x, p.y, p.w, p.h, (!filled).then_some(stroke))?;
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
