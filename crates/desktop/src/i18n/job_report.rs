//! Localize facts without inferring printer semantics from source text.
use super::{Language, Text};
use labelize_printer_core::{
    approval::Notice,
    engine::protocol::{
        ElementKind, FindingSummary, JobPageV2, JobReportV2, JobWarning, Visibility,
    },
};

fn mm(v: f64) -> String {
    let value = format!("{v:.4}");
    value.trim_end_matches('0').trim_end_matches('.').to_owned()
}

impl Language {
    fn counted(self, text: Text, n: usize) -> String {
        self.format(text, &[("count", &n.to_string())])
    }
    pub fn report_summary(self, s: FindingSummary) -> String {
        let mut items = Vec::new();
        if s.outside_barcodes > 0 {
            items.push(self.counted(Text::MissingBarcodeCount, s.outside_barcodes));
        }
        if s.partial_barcodes > 0 {
            items.push(self.counted(Text::PartialBarcodeCount, s.partial_barcodes));
        }
        if s.info > 0 && s.warnings == 0 {
            items.push(self.text(Text::ReportInfoOnly).into());
        }
        items.push(self.format(
            Text::ReportTotals,
            &[
                ("pages", &s.affected_pages.to_string()),
                ("warnings", &s.warnings.to_string()),
                ("info", &s.info.to_string()),
            ],
        ));
        items.join("\n")
    }
    pub fn page_report(self, p: &JobPageV2) -> String {
        let g = &p.geometry;
        let size = format!("{} × {}", mm(g.width_mm), mm(g.height_mm));
        let line = |message: &str| {
            self.format(
                Text::ReviewItem,
                &[
                    ("number", &p.number.to_string()),
                    ("size", &size),
                    ("detail", message),
                ],
            )
        };
        let mut items = Vec::new();
        if p.summary.outside_barcodes != 0 {
            items.push(line(
                &self.counted(Text::MissingBarcodeCount, p.summary.outside_barcodes),
            ));
        }
        if p.summary.partial_barcodes != 0 {
            items.push(line(
                &self.counted(Text::PartialBarcodeCount, p.summary.partial_barcodes),
            ));
        }
        if p.summary.info != 0 {
            let declared = format!(
                "{} × {}",
                g.declared_width_mm.map(mm).unwrap_or_else(|| "–".into()),
                g.declared_height_mm.map(mm).unwrap_or_else(|| "–".into())
            );
            items.push(line(
                &self.format(Text::PageSizeDifference, &[("declared", &declared)]),
            ));
        }
        for f in &p.findings {
            if let (Some(kind), Some(element), Some(visibility)) = (f.kind, f.element, f.visibility)
            {
                let object = format!(
                    "{} #{}",
                    self.text(match kind {
                        ElementKind::Barcode => Text::ReportBarcode,
                        ElementKind::Caption => Text::ReportCaption,
                        ElementKind::Graphic => Text::ReportGraphic,
                        ElementKind::Text => Text::ObjectText,
                        ElementKind::Bitmap => Text::ReportBitmap,
                    }),
                    element
                );
                let key = match visibility {
                    Visibility::Outside => Text::ClipOutside,
                    Visibility::Partial => Text::ClipPartial,
                    Visibility::Unknown => Text::ClipUncertain,
                };
                items.push(line(&self.format(key, &[("object", &object)])));
            } else if f.code == "job.incomplete" {
                items.push(line(self.text(Text::ReportIncomplete)));
            } else if f.code != "media.size_difference" {
                let mut body = self.print_warning(&Notice {
                    width_mm: g.width_mm,
                    height_mm: g.height_mm,
                    warning: JobWarning {
                        code: f.code.clone(),
                        page: p.number,
                        bytes: f.bytes.clone(),
                        declaration: f.declaration.clone(),
                        message: f.message.clone(),
                    },
                });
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
                items.push(body);
            }
        }
        if p.summary.omitted > 0 {
            items.push(line(&self.counted(Text::ReportOmitted, p.summary.omitted)));
        }
        items.join("\n")
    }
    pub fn job_report(self, report: &JobReportV2) -> String {
        let mut body = vec![self.report_summary(report.summary)];
        // Put the highest-impact pages first. Keep the printed page numbers
        // and every ignored media declaration, even when examples are capped.
        let mut pages = report
            .pages
            .iter()
            .filter(|p| p.summary.affected_pages != 0)
            .collect::<Vec<_>>();
        pages.sort_by_key(|p| (p.summary.outside_barcodes == 0, p.summary.warnings == 0));
        body.extend(pages.into_iter().map(|p| self.page_report(p)));
        body.join("\n\n")
    }
}
