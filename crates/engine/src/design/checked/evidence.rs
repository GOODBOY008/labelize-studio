use super::*;
use labelize::job::coverage::{Body, CoverageReport, DotChange, NativePlacement, SymbolEvidence};

pub(super) fn blank(design: &DesignDocument, bytes: &[u8], request: &JobRequestV2) -> JobReportV2 {
    let s = &request.settings;
    let w = canvas_extent(design.width_mm, s.dpmm);
    let h = canvas_extent(design.height_mm, s.dpmm);
    let src = if s.job_policy.paper == PaperMode::Fixed {
        MediaSource::Fixed
    } else {
        MediaSource::Declared
    };
    let geometry = PageGeometryV2 {
        dpmm: s.dpmm,
        width_mm: design.width_mm,
        height_mm: design.height_mm,
        declared_width_mm: Some(design.width_mm),
        declared_height_mm: Some(design.height_mm),
        width_source: src,
        height_source: src,
        width_dots: w,
        height_dots: h,
    };
    let source_bytes = 0..bytes.len();
    let page = JobPageV2 {
        number: 1,
        format: 1,
        copy: 1,
        copies: 1,
        geometry,
        width: w * s.output_scale(),
        height: h * s.output_scale(),
        template: None,
        findings: vec![],
        summary: Default::default(),
    };
    let quality = QualityReport {
        version: 1,
        warnings: 0,
        missing_barcodes: 0,
        damaged_barcodes: 0,
        uncertain_barcodes: 0,
        pages: vec![QualityPage {
            page: 1,
            format: 1,
            copy: 1,
            copies: 1,
            source_bytes: source_bytes.clone(),
            layout_warnings: 0,
            omitted_barcodes: 0,
            findings: vec![],
            checked_barcodes: 0,
            quiet_zones_checked: 0,
            damaged_barcodes: 0,
            uncertain_barcodes: 0,
        }],
    };
    let integrity = IntegrityReport {
        version: 3,
        input_complete: true,
        expected_pages: 1,
        actual_pages: 1,
        missing_barcodes: 0,
        outside_barcodes: 0,
        capacity_barcodes: 0,
        capacity_fields: 0,
        details_complete: true,
        pages: vec![IntegrityPage {
            format: 1,
            source_bytes,
            copy: 1,
            copies: 1,
            expected_page: 1,
            actual_page: 1,
            missing_barcodes: 0,
            omissions: vec![],
            remaining_ink: None,
        }],
    };
    JobReportV2 {
        version: 5,
        report_id: String::new(),
        input_sha256: JobReportV2::input_digest(bytes),
        engine: crate::identity(),
        profile: request.profile(),
        complete: true,
        pages: vec![page],
        summary: Default::default(),
        integrity: Some(Box::new(integrity)),
        quality: Some(Box::new(quality)),
        coverage: None,
    }
}

/// Native findings already have element ids. Assign private ids beyond the
/// design's native elements for background occurrences, and attach the real
/// source object separately. Neither a graphic record nor a synthetic id is
/// presented as the user's object number.
pub(crate) fn apply(
    report: &mut JobReportV2,
    source_hash: &str,
    inventory: &[SourceSymbol],
    coverage: &CoverageReport,
    native: &[NativePlacement],
    artwork: &[SymbolEvidence],
    feedback: bool,
) -> Result<()> {
    let expected = report.pages.len() * inventory.len();
    ensure!(
        coverage.expected == Some(expected)
            && coverage.checked == expected
            && coverage.unassessed == 0,
        "Not all design barcodes were inspected"
    );
    let mut pages = vec![Vec::new(); report.pages.len()];
    for check in &coverage.symbols {
        let id = check.id;
        let page = report
            .pages
            .get(id.page.wrapping_sub(1))
            .context("Unexpected symbol page")?;
        ensure!(
            (id.format, id.copy, id.instance) == (page.format, page.copy, 1),
            "Unexpected design symbol instance"
        );
        let object = inventory
            .iter()
            .find(|s| s.object == id.source)
            .context("Unexpected symbol source")?;
        let body = match check.body {
            Body::Intact => BodyStatus::Intact,
            Body::Missing => BodyStatus::Missing,
            Body::Damaged => BodyStatus::Damaged,
            Body::Uncertain => BodyStatus::Uncertain,
            _ => anyhow::bail!("Incomplete barcode check"),
        };
        let (element, scope, design_modules) =
            if let Some(entry) = native.iter().find(|v| v.id == id) {
                (
                    entry.element,
                    entry.inspection,
                    entry.policy.map(|p| p.design_modules),
                )
            } else {
                let item = artwork
                    .iter()
                    .find(|v| v.check.id == id)
                    .context("Missing design artwork evidence")?;
                // The engine emits at most 100 design objects. Keep their private
                // placement ids out of the range of generated printer elements.
                let element = crate::engine::protocol::ARTWORK_BASE + id.source;
                add(report, item, element, &object.kind)?;
                (Some(element), item.inspection, None)
            };
        let inspection = if feedback {
            let mut margin: MarginInspection =
                serde_json::from_value(serde_json::to_value(scope)?)?;
            margin.design_modules = design_modules;
            Some(margin)
        } else {
            None
        };
        pages[id.page - 1].push(SymbolResult {
            inspection,
            source: object.clone(),
            element,
            body,
        });
    }
    let result = DesignCoverage {
        source_sha256: source_hash.into(),
        pages,
    };
    result.check_inventory(source_hash, inventory, report.pages.len())?;
    report.coverage = Some(result);
    Ok(())
}

fn add(
    report: &mut JobReportV2,
    s: &SymbolEvidence,
    element: usize,
    symbology: &str,
) -> Result<()> {
    let index = s.check.id.page - 1;
    let layout = &mut report.pages[index];
    let all = report.quality.as_mut().context("Missing symbol report")?;
    let page = &mut all.pages[index];
    page.checked_barcodes += 1;
    page.quiet_zones_checked += usize::from(s.quiet_dots.is_some());
    if s.clipped {
        let outside = s.check.body == Body::Missing;
        let detail = Finding {
            reason: None,
            code: if outside {
                "content.outside"
            } else {
                "media.clipped"
            }
            .into(),
            message: "Barcode crosses the printable area".into(),
            page: index + 1,
            severity: FindingSeverity::Warning,
            element: Some(element),
            kind: Some(ElementKind::Barcode),
            bytes: None,
            declaration: None,
            visibility: Some(if outside {
                Visibility::Outside
            } else {
                Visibility::Partial
            }),
            evidence: Some(if outside {
                Evidence::Disjoint
            } else {
                Evidence::Ink
            }),
            bounds_dots: Some(s.bounds_dots),
            clip_dots: Some([
                0,
                0,
                layout.geometry.width_dots.into(),
                layout.geometry.height_dots.into(),
            ]),
        };
        // Difference-only media information is valid only while all ink fits.
        if layout.summary.info > 0 {
            layout
                .findings
                .retain(|f| f.code != "media.size_difference");
            report.summary.info -= layout.summary.info;
            layout.summary.info = 0;
        }
        if layout.summary.affected_pages == 0 {
            report.summary.affected_pages += 1;
        }
        layout.summary.affected_pages = 1;
        for counts in [&mut layout.summary, &mut report.summary] {
            counts.warnings += 1;
            if outside {
                counts.outside += 1;
                counts.outside_barcodes += 1;
            } else {
                counts.partial += 1;
                counts.partial_barcodes += 1;
            }
        }
        if outside {
            let integrity = report
                .integrity
                .as_mut()
                .context("Missing integrity report")?;
            integrity.missing_barcodes += 1;
            integrity.outside_barcodes += 1;
            integrity.pages[index].missing_barcodes += 1;
            all.missing_barcodes += 1;
        }
        layout.findings.push(detail);
        page.layout_warnings += 1;
        all.warnings += 1;
    }
    let before = page.findings.len();
    let impact = |change: DotChange| BarcodeImpact {
        element,
        symbology: symbology.replace('_', ""),
        bytes: None,
        bounds_dots: s.bounds_dots,
        quiet_dots: s.quiet_dots.unwrap_or(s.bounds_dots),
        affected_dots: change.bounds_dots,
        changed_dots: change.changed_dots,
        other_element: None,
        intersection_dots: None,
    };
    if s.check.body == Body::Damaged {
        page.damaged_barcodes += 1;
        all.damaged_barcodes += 1;
    }
    if let Some(d) = s.body_change {
        page.findings.push(QualityFinding::Occluded(impact(d)));
    }
    if let Some(d) = s.quiet_clipping {
        page.findings.push(QualityFinding::QuietClipped(impact(d)));
    }
    if let Some(d) = s.quiet_change {
        page.findings.push(QualityFinding::QuietZone(impact(d)));
    }
    if let Some(d) = s.caption_change {
        page.findings.push(QualityFinding::Caption(BarcodeImpact {
            bounds_dots: d.bounds_dots,
            quiet_dots: d.bounds_dots,
            ..impact(d)
        }));
    }
    if let Some(d) = s.uncertain {
        if s.check.body == Body::Uncertain {
            page.findings.push(QualityFinding::Uncertain(impact(d)));
            page.uncertain_barcodes += 1;
            all.uncertain_barcodes += 1;
        }
    }
    all.warnings += page.findings.len() - before;
    Ok(())
}
