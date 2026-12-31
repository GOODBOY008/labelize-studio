//! Localize facts without inferring printer semantics from source text.
use super::{Language, Text};
use labelize_printer_core::approval::ReportRef;
use labelize_printer_core::engine::protocol::{
    ElementKind, IntegrityPage, JobPageV2, JobReportV2, QualityFinding, QualityPage, Visibility,
};

fn mm(v: f64) -> String {
    let value = format!("{v:.4}");
    value.trim_end_matches('0').trim_end_matches('.').to_owned()
}

impl Language {
    pub fn job_problem(
        self,
        problem: &labelize_printer_core::document::JobProblem,
        filled: bool,
    ) -> String {
        if !problem.device_issues.is_empty() {
            return self.device_issues(&problem.device_issues);
        }
        let failure = &problem.failure;
        let context = failure.integrity.as_deref();
        let first = match (failure.code.as_str(), context) {
            ("job.page_loss", Some(c)) if c.expected_pages.is_some() => {
                let pages = c
                    .missing_pages
                    .iter()
                    .map(usize::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                self.format(
                    Text::JobLostPages,
                    &[
                        ("pages", &pages),
                        ("count", &c.expected_pages.unwrap_or_default().to_string()),
                    ],
                )
            }
            ("job.incomplete", Some(c))
                if c.expected_terminator.is_some() && failure.page.is_some() =>
            {
                self.format(
                    Text::JobIncomplete,
                    &[
                        ("page", &failure.page.unwrap_or_default().to_string()),
                        ("end", c.expected_terminator.as_deref().unwrap_or_default()),
                    ],
                )
            }
            ("limit.exceeded", _) => self.text(Text::JobLimitExceeded).into(),
            ("data.truncated", _) => self.text(Text::JobDataTruncated).into(),
            _ => self.diagnostic(&failure.to_string()),
        };
        let mut details = vec![first];
        if filled {
            details.push(self.text(Text::JobCaptureLocation).to_string());
        }
        if let Some(position) = problem.position {
            details.push(self.format(
                Text::JobLineColumn,
                &[
                    ("line", &position.line.to_string()),
                    ("column", &position.column.to_string()),
                ],
            ));
        }
        if let Some(r) = &failure.bytes {
            details.push(self.format(
                Text::JobByteRange,
                &[("start", &r.start.to_string()), ("end", &r.end.to_string())],
            ));
        }
        if let Some((number, start)) = context.and_then(|c| c.source_format.zip(c.format_start)) {
            details.push(self.format(
                Text::JobFormatStart,
                &[
                    ("number", &number.to_string()),
                    ("start", &start.to_string()),
                ],
            ));
        }
        details.join(" · ")
    }

    fn counted(self, text: Text, n: usize) -> String {
        self.format(text, &[("count", &n.to_string())])
    }
    pub fn report_summary(self, r: &ReportRef) -> String {
        let mut items = Vec::new();
        let s = r.summary;
        let mut affected = s.affected_pages;
        let mut warnings = s.warnings;
        if let Some(i) = r.integrity.filter(|i| i.capacity_barcodes > 0) {
            items.push(self.format(
                Text::CapacitySummary,
                &[
                    ("count", &i.capacity_barcodes.to_string()),
                    ("fields", &i.capacity_fields.to_string()),
                ],
            ));
            affected = i.affected_pages;
            warnings = warnings.saturating_add(i.capacity_barcodes);
        }
        if s.outside_barcodes > 0 {
            items.push(self.counted(Text::MissingBarcodeCount, s.outside_barcodes));
        }
        if s.partial_barcodes > 0 {
            items.push(self.counted(Text::PartialBarcodeCount, s.partial_barcodes));
        }
        if let Some(q) = r.quality {
            warnings = q.warnings;
            affected = q.affected_pages;
            if q.damaged_barcodes > 0 {
                items.insert(
                    0,
                    self.counted(Text::DamagedBarcodeCount, q.damaged_barcodes),
                );
            }
        }
        if s.info > 0 && warnings == 0 {
            items.push(self.text(Text::ReportInfoOnly).into());
        }
        items.push(self.format(
            Text::ReportTotals,
            &[
                ("pages", &affected.to_string()),
                ("warnings", &warnings.to_string()),
                ("info", &s.info.to_string()),
            ],
        ));
        items.join("\n")
    }
    fn field_label(self, report: &JobReportV2, page: &JobPageV2, element: usize) -> Option<String> {
        if let Some(n) = report.design_object(page.number.saturating_sub(1), element) {
            return Some(self.format(Text::SourceObject, &[("number", &n.to_string())]));
        }
        let source = page.template.as_ref()?.source(element)?;
        let (label, number) = match source.object {
            Some(n) => (Text::SourceObject, n),
            None => (Text::SourceField, source.field),
        };
        Some(self.format(label, &[("number", &number.to_string())]))
    }

    fn quality_finding(
        self,
        report: &JobReportV2,
        page: &JobPageV2,
        finding: &QualityFinding,
    ) -> String {
        use QualityFinding::*;
        let mut lines = Vec::new();
        match finding {
            Approximate {
                element, reason, ..
            } => {
                let kind = match reason.as_str() {
                    "qr.model" => Text::ApproximateQr,
                    "datamatrix.inverse" => Text::ApproximateInverse,
                    "pdf417.caption" => Text::ApproximateCaption,
                    "pdf417.center" => Text::ApproximateCenter,
                    "pdf417.print_box" => Text::ApproximateBox,
                    "pdf417.auto_size" => Text::ApproximateSize,
                    _ => Text::ReportUnavailable,
                };
                lines.push(self.format(
                    Text::QualityApproximation,
                    &[
                        ("element", &element.to_string()),
                        ("reason", self.text(kind)),
                    ],
                ));
            }
            Occluded(b) | QuietZone(b) | QuietClipped(b) | Caption(b) | Uncertain(b) => {
                let kind = match finding {
                    Occluded(_) => Text::QualityOccluded,
                    QuietZone(_) => Text::QualityQuiet,
                    QuietClipped(_) => Text::QualityQuietClipped,
                    Caption(_) => Text::QualityCaption,
                    _ => Text::QualityUncertain,
                };
                let symbol = match b.symbology.as_str() {
                    "code128" => "Code 128",
                    "code39" => "Code 39",
                    "itf" => "ITF",
                    "ean13" => "EAN-13",
                    "ean8" => "EAN-8",
                    "upca" => "UPC-A",
                    "upce" => "UPC-E",
                    "qr" => "QR",
                    "datamatrix" => "Data Matrix",
                    "pdf417" => "PDF417",
                    "micro_pdf417" => "MicroPDF417",
                    "aztec" => "Aztec",
                    "maxicode" => "MaxiCode",
                    _ => self.text(Text::ReportBarcode),
                };
                let label = match report.design_object(page.number.saturating_sub(1), b.element) {
                    Some(n) => self.format(Text::SourceObject, &[("number", &n.to_string())]),
                    None => self.format(
                        Text::SourcePrintElement,
                        &[("number", &b.element.to_string())],
                    ),
                };
                lines.push(self.format(kind, &[("symbol", symbol), ("element", &label)]));
                if let (Some(n), Some([l, t, r, bottom])) = (b.other_element, b.intersection_dots) {
                    lines.push(format!(
                        "{} · {}",
                        self.format(Text::QualityOther, &[("number", &n.to_string())]),
                        self.format(
                            Text::QualityIntersection,
                            &[
                                ("width", &r.saturating_sub(l).to_string()),
                                ("height", &bottom.saturating_sub(t).to_string())
                            ]
                        )
                    ));
                }
                let [x, y, right, bottom] = b.affected_dots;
                lines.push(self.format(
                    Text::QualityArea,
                    &[
                        ("x", &x.to_string()),
                        ("y", &y.to_string()),
                        ("right", &right.to_string()),
                        ("bottom", &bottom.to_string()),
                        ("count", &b.changed_dots.to_string()),
                    ],
                ));
            }
        }
        let element = match finding {
            Approximate { element, .. } => *element,
            Occluded(b) | QuietZone(b) | QuietClipped(b) | Caption(b) | Uncertain(b) => b.element,
        };
        if report.coverage.is_none() || matches!(finding, Approximate { .. }) {
            if let Some(source) = self.field_label(report, page, element) {
                lines.insert(0, source);
            }
        }
        if let Some(span) = finding.bytes() {
            lines.push(self.format(
                Text::ReportBytes,
                &[
                    ("start", &span.start.to_string()),
                    ("end", &span.end.to_string()),
                ],
            ));
        }
        lines.join("\n")
    }

    pub fn inspection_scope(self, report: &JobReportV2) -> String {
        if let Some(c) = &report.coverage {
            let count = c.pages.iter().map(Vec::len).sum::<usize>();
            self.format(Text::DesignCoverage, &[("number", &count.to_string())])
        } else {
            self.text(Text::NativeCoverage).into()
        }
    }
    pub fn page_report(
        self,
        report: &JobReportV2,
        p: &JobPageV2,
        integrity: Option<&IntegrityPage>,
        quality: Option<&QualityPage>,
    ) -> String {
        let g = &p.geometry;
        let size = format!("{} × {}", mm(g.width_mm), mm(g.height_mm));
        let mut items = vec![self.format(
            Text::ReportPage,
            &[("number", &p.number.to_string()), ("size", &size)],
        )];
        if let Some(q) = quality.filter(|q| q.layout_warnings > 0 || !q.findings.is_empty()) {
            items.push(self.format(
                Text::QualityCopy,
                &[
                    ("format", &q.format.to_string()),
                    ("copy", &q.copy.to_string()),
                    ("copies", &q.copies.to_string()),
                ],
            ));
            let mut facts = q.findings.iter().collect::<Vec<_>>();
            facts.sort_by_key(|f| !matches!(f, QualityFinding::Occluded(_)));
            items.extend(
                facts
                    .into_iter()
                    .map(|f| self.quality_finding(report, p, f)),
            );
        }
        if let Some(symbols) = report
            .coverage
            .as_ref()
            .and_then(|c| c.pages.get(p.number.wrapping_sub(1)))
        {
            for symbol in symbols {
                if let Some(check) = &symbol.inspection {
                    items.push(self.margin_observation(symbol.source.object, check));
                }
            }
        }
        if let Some(i) = integrity.filter(|i| !i.omissions.is_empty()) {
            items.push(self.format(
                Text::CapacityPage,
                &[
                    ("format", &i.format.to_string()),
                    ("copy", &i.copy.to_string()),
                    ("copies", &i.copies.to_string()),
                    ("count", &i.omissions.len().to_string()),
                ],
            ));
        }
        let s = p.summary;
        // Suppressed symbols must still be disclosed on their own page.
        if s.outside_barcodes > 1 || (s.outside_barcodes > 0 && s.omitted > 0) {
            items.push(self.counted(Text::MissingBarcodeCount, s.outside_barcodes));
        }
        if s.partial_barcodes > 1 || (s.partial_barcodes > 0 && s.omitted > 0) {
            items.push(self.counted(Text::PartialBarcodeCount, s.partial_barcodes));
        }
        if s.info != 0 {
            let declared = format!(
                "{} × {}",
                g.declared_width_mm.map(mm).unwrap_or_else(|| "–".into()),
                g.declared_height_mm.map(mm).unwrap_or_else(|| "–".into())
            );
            items.push(self.format(Text::PageSizeDifference, &[("declared", &declared)]));
        }
        let mut findings = p.findings.iter().collect::<Vec<_>>();
        findings.sort_by_key(|f| {
            (
                f.kind != Some(ElementKind::Barcode),
                f.visibility != Some(Visibility::Outside),
            )
        });
        for f in findings {
            if let (Some(kind), Some(element), Some(visibility)) = (f.kind, f.element, f.visibility)
            {
                let description = self.text(match kind {
                    ElementKind::Barcode => Text::ReportBarcode,
                    ElementKind::Caption => Text::ReportCaption,
                    ElementKind::Graphic => Text::ReportGraphic,
                    ElementKind::Text => Text::ObjectText,
                    ElementKind::Bitmap => Text::ReportBitmap,
                });
                let object = if let Some(origin) = self.field_label(report, p, element) {
                    format!("{origin} · {description}")
                } else {
                    self.format(
                        if p.template.is_some() {
                            Text::PrinterElement
                        } else {
                            Text::ReportObject
                        },
                        &[("kind", description), ("number", &element.to_string())],
                    )
                };
                let key = match visibility {
                    Visibility::Outside => Text::ClipOutside,
                    Visibility::Partial if kind == ElementKind::Barcode => Text::ClipBarcode,
                    Visibility::Partial => Text::ClipPartial,
                    Visibility::Unknown => Text::ClipUncertain,
                };
                items.push(self.format(key, &[("object", &object)]));
            } else if f.code == "job.incomplete" {
                items.push(self.text(Text::ReportIncomplete).to_owned());
            } else if f.code != "media.size_difference" {
                let mut body = self.finding_detail(&f.code, &f.message, f.reason, None);
                if let Some(span) = f.bytes.as_ref() {
                    body.push_str(" · ");
                    body.push_str(&self.format(
                        Text::ReportBytes,
                        &[
                            ("start", &span.start.to_string()),
                            ("end", &span.end.to_string()),
                        ],
                    ));
                }
                if let Some(value) = &f.declaration {
                    body.push('\n');
                    body.push_str(&value.escape_default().to_string());
                    if f.bytes.as_ref().is_some_and(|r| r.len() > 96) {
                        body.push('…');
                    }
                }
                items.push(body);
            }
        }
        if s.omitted > 0 {
            items.push(self.counted(Text::ReportOmitted, s.omitted));
        }
        items.join("\n")
    }
    pub fn job_report(self, report: &JobReportV2) -> String {
        let mut body = vec![
            self.report_summary(&ReportRef::from(report)),
            self.inspection_scope(report),
        ];
        if report.damaged_barcodes() > 0 {
            body.push(self.text(Text::QualityClarity).into());
        }
        // Keep page and copy numbers in print order within each risk level.
        let mut pages = report
            .pages
            .iter()
            .enumerate()
            .map(|(index, p)| {
                (
                    p,
                    report.integrity.as_ref().and_then(|i| i.pages.get(index)),
                    report.quality.as_ref().and_then(|q| q.pages.get(index)),
                )
            })
            .filter(|(p, i, q)| {
                p.summary.affected_pages != 0
                    || i.is_some_and(|v| !v.omissions.is_empty())
                    || q.is_some_and(|v| !v.findings.is_empty())
            })
            .collect::<Vec<_>>();
        pages.sort_by_key(|(p, i, q)| {
            (
                p.summary.outside_barcodes == 0
                    && i.is_none_or(|v| v.omissions.is_empty())
                    && q.is_none_or(|v| v.damaged_barcodes == 0),
                p.summary.warnings == 0 && q.is_none_or(|v| v.findings.is_empty()),
            )
        });
        body.extend(
            pages
                .into_iter()
                .map(|(p, i, q)| self.page_report(report, p, i, q)),
        );
        body.join("\n\n")
    }
}
