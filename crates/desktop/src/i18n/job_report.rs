//! Localize facts without inferring printer semantics from source text.
use super::{Language, Text};
use labelize_printer_core::approval::ReportRef;
use labelize_printer_core::engine::protocol::{
    ElementKind, IntegrityPage, JobPageV2, JobReportV2, Visibility,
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
    pub fn page_report(self, p: &JobPageV2, integrity: Option<&IntegrityPage>) -> String {
        let g = &p.geometry;
        let size = format!("{} × {}", mm(g.width_mm), mm(g.height_mm));
        let mut items = vec![self.format(
            Text::ReportPage,
            &[("number", &p.number.to_string()), ("size", &size)],
        )];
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
                let object = self.format(
                    Text::ReportObject,
                    &[("kind", description), ("number", &element.to_string())],
                );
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
                let mut body = self.finding_detail(&f.code, &f.message, None);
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
        let mut body = vec![self.report_summary(&ReportRef::from(report))];
        // Put the highest-impact pages first. Keep the printed page numbers
        // and every ignored media declaration, even when examples are capped.
        let mut pages = report
            .pages
            .iter()
            .enumerate()
            .map(|(index, p)| {
                (
                    p,
                    report.integrity.as_ref().and_then(|i| i.pages.get(index)),
                )
            })
            .filter(|(p, i)| {
                p.summary.affected_pages != 0 || i.is_some_and(|v| !v.omissions.is_empty())
            })
            .collect::<Vec<_>>();
        pages.sort_by_key(|(p, i)| {
            (
                p.summary.outside_barcodes == 0 && i.is_none_or(|v| v.omissions.is_empty()),
                p.summary.warnings == 0,
            )
        });
        body.extend(pages.into_iter().map(|(p, i)| self.page_report(p, i)));
        body.join("\n\n")
    }
}
