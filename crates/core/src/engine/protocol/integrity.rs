//! Protocol 1, diagnostic operation 3. Printer semantics stay in Labelize.
//! The host checks that every required fact survives the wire and is bound
//! to the same input, before showing a preview or using a private artifact.
use super::{ElementKind, JobFailure, JobReportV2, Visibility};
use crate::{document::DocumentKind, MAX_PAGES};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, ops::Range};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Diagnostics {
    V2,
    V3,
    V4,
    V5,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BarcodeOmission {
    pub bytes: Range<usize>,
    pub reason: String,
    pub symbology: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntegrityPage {
    pub format: usize,
    pub source_bytes: Range<usize>,
    pub copy: usize,
    pub copies: usize,
    pub expected_page: usize,
    pub actual_page: usize,
    pub missing_barcodes: usize,
    pub omissions: Vec<BarcodeOmission>,
    pub remaining_ink: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntegrityReport {
    pub version: u32,
    pub input_complete: bool,
    pub expected_pages: usize,
    pub actual_pages: usize,
    pub missing_barcodes: usize,
    pub outside_barcodes: usize,
    pub capacity_barcodes: usize,
    pub capacity_fields: usize,
    pub details_complete: bool,
    pub pages: Vec<IntegrityPage>,
}

fn in_input(range: &Range<usize>, len: usize) -> bool {
    range.start < range.end && range.end <= len
}

impl IntegrityReport {
    pub(super) fn validate(
        &self,
        layout: &JobReportV2,
        len: usize,
        detail_bytes: &mut usize,
    ) -> Result<()> {
        ensure!(
            self.version == 3
                && self.input_complete
                && layout.complete
                && self.expected_pages == layout.pages.len()
                && self.actual_pages == self.expected_pages
                && self.pages.len() == self.expected_pages
                && self.details_complete == (layout.summary.omitted == 0),
            "Incomplete or inconsistent print job"
        );
        let mut fields = BTreeSet::new();
        let mut capacity = 0;
        let mut outside = 0;
        let mut previous = 0..0;
        for (i, (p, page)) in self.pages.iter().zip(&layout.pages).enumerate() {
            ensure!(
                p.expected_page == i + 1
                    && p.actual_page == page.number
                    && (p.format, p.copy, p.copies) == (page.format, page.copy, page.copies)
                    && in_input(&p.source_bytes, len)
                    && if p.copy == 1 {
                        previous.end <= p.source_bytes.start
                    } else {
                        previous == p.source_bytes
                    },
                "Invalid format, copy or source order"
            );
            previous = p.source_bytes.clone();
            let n = p.omissions.len();
            ensure!(
                n + page.findings.len() <= 64
                    && (page.summary.warnings == 0 || !page.findings.is_empty())
                    && p.remaining_ink == (n != 0).then_some(true),
                "Missing evidence on page {}. Split or correct the job.",
                page.number
            );
            for omission in &p.omissions {
                ensure!(
                    layout.profile.kind == DocumentKind::Zpl
                        && omission.symbology == "pdf417"
                        && omission.reason == "barcode.capacity"
                        && in_input(&omission.bytes, len)
                        && omission.bytes.end <= p.source_bytes.end,
                    "Unsupported or invalid missing barcode evidence"
                );
                // A stored field may be recalled more than once, and can
                // originate before the range of the printable format.
                fields.insert((omission.bytes.start, omission.bytes.end));
                *detail_bytes += serde_json::to_vec(omission)?.len();
            }
            let objects = page
                .findings
                .iter()
                .filter(|f| {
                    f.kind == Some(ElementKind::Barcode)
                        && f.visibility == Some(Visibility::Outside)
                })
                .map(|f| f.element)
                .collect::<BTreeSet<_>>();
            ensure!(
                page.summary.outside_barcodes == objects.len()
                    && p.missing_barcodes == n + objects.len(),
                "Incomplete missing barcode details on page {}",
                page.number
            );
            capacity += n;
            outside += objects.len();
        }
        ensure!(
            *detail_bytes <= 1024 * 1024
                && self.capacity_fields == fields.len()
                && self.capacity_barcodes == capacity
                && self.outside_barcodes == outside
                && layout.summary.outside_barcodes == outside
                && self.missing_barcodes == capacity + outside,
            "Invalid barcode totals or diagnostic budget"
        );
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct FailureContext {
    pub input_complete: bool,
    pub expected_pages: Option<usize>,
    pub source_format: Option<usize>,
    pub format_start: Option<usize>,
    pub format_bytes: Option<Range<usize>>,
    pub expected_terminator: Option<String>,
    pub reason: Option<String>,
    pub symbology: Option<String>,
    pub missing_pages: Vec<usize>,
    pub affected_copies: Vec<usize>,
}

impl FailureContext {
    pub(super) fn validate(&self, failure: &JobFailure, len: usize) -> Result<()> {
        let ordered = |numbers: &[usize]| {
            numbers.len() <= MAX_PAGES
                && numbers.windows(2).all(|w| w[0] < w[1])
                && numbers
                    .iter()
                    .all(|&n| (1..=self.expected_pages.unwrap_or_default()).contains(&n))
        };
        ensure!(
            self.expected_pages.is_none_or(|n| n <= MAX_PAGES)
                && self
                    .source_format
                    .is_none_or(|n| (1..=MAX_PAGES + 1).contains(&n))
                && self.format_start.is_none_or(|n| n <= len)
                && self
                    .format_bytes
                    .as_ref()
                    .is_none_or(|r| in_input(r, len) && self.format_start == Some(r.start))
                && self
                    .expected_terminator
                    .as_ref()
                    .is_none_or(|s| !s.is_empty()
                        && s.len() <= 32
                        && !s.contains(char::is_control))
                && matches!(
                    (self.reason.as_deref(), self.symbology.as_deref()),
                    (None, None) | (Some("barcode.capacity" | "barcode.invalid"), Some("pdf417"))
                )
                && ordered(&self.missing_pages)
                && ordered(&self.affected_copies),
            "Invalid failure location"
        );
        if failure.code == "job.page_loss" {
            ensure!(
                self.input_complete
                    && self.source_format.is_some()
                    && self.format_bytes.is_some()
                    && self.reason.as_deref() == Some("barcode.capacity")
                    && failure.bytes.as_ref().is_some_and(|r| in_input(r, len))
                    && !self.missing_pages.is_empty()
                    && self.missing_pages.first().copied() == failure.page
                    && !self.affected_copies.is_empty()
                    && self.affected_copies.len() <= self.missing_pages.len(),
                "Incomplete evidence for missing pages"
            );
        } else {
            ensure!(
                self.missing_pages.is_empty() && self.affected_copies.is_empty(),
                "Unexpected missing pages"
            );
        }
        Ok(())
    }
}
