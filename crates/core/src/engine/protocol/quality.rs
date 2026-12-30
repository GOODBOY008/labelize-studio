//! Optional operation 4 under protocol 1. Validate the supplied evidence
//! without interpreting the printer program or reimplementing its geometry.
use super::{ElementKind, FindingSeverity, JobReportV2, Visibility};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, ops::Range};

/// Combined layout, omitted-symbol and quality details for one physical page.
pub const MAX_PAGE_FINDINGS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BarcodeImpact {
    pub element: usize,
    pub symbology: String,
    pub bytes: Option<Range<usize>>,
    pub bounds_dots: [i64; 4],
    pub quiet_dots: [i64; 4],
    pub affected_dots: [i64; 4],
    pub changed_dots: u64,
    pub other_element: Option<usize>,
    pub intersection_dots: Option<[i64; 4]>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", deny_unknown_fields)]
pub enum QualityFinding {
    #[serde(rename = "barcode.occluded")]
    Occluded(BarcodeImpact),
    #[serde(rename = "barcode.quiet_zone_intrusion")]
    QuietZone(BarcodeImpact),
    #[serde(rename = "barcode.quiet_zone_clipped")]
    QuietClipped(BarcodeImpact),
    #[serde(rename = "barcode.caption_occluded")]
    Caption(BarcodeImpact),
    #[serde(rename = "barcode.uncertain")]
    Uncertain(BarcodeImpact),
    #[serde(rename = "command.approximate")]
    Approximate {
        element: usize,
        bytes: Range<usize>,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QualityPage {
    pub page: usize,
    pub format: usize,
    pub copy: usize,
    pub copies: usize,
    pub source_bytes: Range<usize>,
    pub layout_warnings: usize,
    pub omitted_barcodes: usize,
    pub findings: Vec<QualityFinding>,
    pub checked_barcodes: usize,
    pub quiet_zones_checked: usize,
    pub damaged_barcodes: usize,
    pub uncertain_barcodes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QualityReport {
    pub version: u32,
    pub pages: Vec<QualityPage>,
    pub warnings: usize,
    pub missing_barcodes: usize,
    pub damaged_barcodes: usize,
    pub uncertain_barcodes: usize,
}

fn inside([a, b, c, d]: [i64; 4], [x, y, r, s]: [i64; 4]) -> bool {
    a <= x && b <= y && x < r && y < s && r <= c && s <= d
}

fn span(r: &Range<usize>, source: &Range<usize>) -> bool {
    r.start < r.end && r.end <= source.end
}

impl BarcodeImpact {
    fn validate(
        &self,
        source: &Range<usize>,
        sheet: [i64; 4],
        margin: bool,
        outside: bool,
    ) -> Result<()> {
        let affected = self.affected_dots;
        let area = if margin {
            self.quiet_dots
        } else {
            self.bounds_dots
        };
        ensure!(
            matches!(
                self.symbology.as_str(),
                "code128"
                    | "code39"
                    | "itf"
                    | "ean13"
                    | "ean8"
                    | "upca"
                    | "upce"
                    | "qr"
                    | "pdf417"
                    | "micro_pdf417"
                    | "datamatrix"
                    | "aztec"
                    | "maxicode"
                    | "linear"
                    | "symbol"
            ) && (1..=crate::MAX_INPUT_BYTES).contains(&(self.element as u64))
                && self.bytes.as_ref().is_none_or(|r| span(r, source))
                && inside(self.quiet_dots, self.bounds_dots)
                && (inside(sheet, affected)
                    || (outside && self.element > 1_000_000 && self.bytes.is_none()))
                && inside(area, affected)
                && (!margin || !inside(self.bounds_dots, affected))
                && self
                    .quiet_dots
                    .iter()
                    .all(|n| n.unsigned_abs() <= u64::from(u32::MAX)),
            "Invalid barcode evidence"
        );
        let [x, y, r, b] = affected;
        ensure!(
            (1..=(r - x)
                .unsigned_abs()
                .saturating_mul((b - y).unsigned_abs()))
                .contains(&self.changed_dots)
                && match (self.other_element, self.intersection_dots) {
                    (None, None) => true,
                    (Some(id), Some(bounds)) =>
                        id > 0
                            && id != self.element
                            && id as u64 <= crate::MAX_INPUT_BYTES
                            && inside(area, bounds)
                            && inside(bounds, affected),
                    _ => false,
                },
            "Invalid barcode intersection"
        );
        Ok(())
    }
}

impl QualityReport {
    pub(super) fn validate(&self, report: &JobReportV2, detail_bytes: &mut usize) -> Result<()> {
        let integrity = report
            .integrity
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Missing integrity evidence"))?;
        ensure!(
            self.version == 1
                && self.pages.len() == report.pages.len()
                && self.missing_barcodes == integrity.missing_barcodes,
            "Incomplete quality report"
        );
        let (mut warnings, mut damaged, mut uncertain) = (0, 0, 0);
        for ((p, layout), expected) in self.pages.iter().zip(&report.pages).zip(&integrity.pages) {
            ensure!(
                (p.page, p.format, p.copy, p.copies)
                    == (layout.number, layout.format, layout.copy, layout.copies)
                    && p.source_bytes == expected.source_bytes
                    && p.omitted_barcodes == expected.omissions.len()
                    && p.layout_warnings == layout.summary.warnings
                    && p.layout_warnings
                        == layout
                            .findings
                            .iter()
                            .filter(|f| f.severity == FindingSeverity::Warning)
                            .count()
                    && p.checked_barcodes <= crate::MAX_INPUT_BYTES as usize
                    && p.quiet_zones_checked <= p.checked_barcodes
                    && layout.findings.len() + expected.omissions.len() + p.findings.len()
                        <= MAX_PAGE_FINDINGS,
                "Mismatched quality page or missing warnings"
            );
            let sheet = [
                0,
                0,
                i64::from(layout.geometry.width_dots),
                i64::from(layout.geometry.height_dots),
            ];
            let mut loss = BTreeSet::new();
            let mut unknown = BTreeSet::new();
            let mut symbols = BTreeSet::new();
            let mut margins = BTreeSet::new();
            for detail in &layout.findings {
                if detail.kind == Some(ElementKind::Barcode) {
                    if let Some(id) = detail.element {
                        symbols.insert(id);
                        if detail.visibility == Some(Visibility::Partial) {
                            loss.insert(id);
                        }
                    }
                }
            }
            for detail in &p.findings {
                *detail_bytes += serde_json::to_vec(detail)?.len();
                ensure!(
                    *detail_bytes <= 1024 * 1024,
                    "Job diagnostic budget exceeded"
                );
                match detail {
                    QualityFinding::Approximate {
                        bytes,
                        element,
                        reason,
                    } => {
                        ensure!(
                            report.profile.kind == crate::document::DocumentKind::Epl
                                && span(bytes, &p.source_bytes)
                                && bytes.start >= p.source_bytes.start
                                && *element > 0
                                && *element <= crate::MAX_INPUT_BYTES as usize
                                && matches!(
                                    reason.as_str(),
                                    "datamatrix.inverse"
                                        | "qr.model"
                                        | "pdf417.print_box"
                                        | "pdf417.caption"
                                        | "pdf417.auto_size"
                                        | "pdf417.center"
                                ),
                            "Invalid command approximation evidence"
                        );
                        symbols.insert(*element);
                    }
                    QualityFinding::Occluded(f)
                    | QualityFinding::Uncertain(f)
                    | QualityFinding::QuietZone(f)
                    | QualityFinding::QuietClipped(f)
                    | QualityFinding::Caption(f) => {
                        let cut = matches!(detail, QualityFinding::QuietClipped(_));
                        ensure!(
                            !cut || (report.version == 5 && !inside(sheet, f.affected_dots)),
                            "Missing clipped margin"
                        );
                        f.validate(
                            &p.source_bytes,
                            sheet,
                            cut || matches!(detail, QualityFinding::QuietZone(_)),
                            report.version == 5
                                && (cut || matches!(detail, QualityFinding::Caption(_))),
                        )?;
                        symbols.insert(f.element);
                        match detail {
                            QualityFinding::Occluded(_) => {
                                loss.insert(f.element);
                            }
                            QualityFinding::Uncertain(_) => {
                                unknown.insert(f.element);
                            }
                            QualityFinding::QuietZone(_) | QualityFinding::QuietClipped(_) => {
                                margins.insert(f.element);
                            }
                            _ => {}
                        }
                    }
                }
            }
            ensure!(
                loss.len() == p.damaged_barcodes
                    && unknown.len() == p.uncertain_barcodes
                    && symbols.len() <= p.checked_barcodes
                    && margins.len() <= p.quiet_zones_checked,
                "Inconsistent barcode totals on page {}",
                p.page
            );
            warnings += p.layout_warnings + p.omitted_barcodes + p.findings.len();
            damaged += loss.len();
            uncertain += unknown.len();
        }
        ensure!(
            (warnings, damaged, uncertain)
                == (
                    self.warnings,
                    self.damaged_barcodes,
                    self.uncertain_barcodes
                ),
            "Quality totals disagree with evidence"
        );
        Ok(())
    }
}

impl QualityFinding {
    pub fn bytes(&self) -> Option<&Range<usize>> {
        match self {
            Self::Occluded(f)
            | Self::Caption(f)
            | Self::QuietZone(f)
            | Self::QuietClipped(f)
            | Self::Uncertain(f) => f.bytes.as_ref(),
            Self::Approximate { bytes, .. } => Some(bytes),
        }
    }
}
