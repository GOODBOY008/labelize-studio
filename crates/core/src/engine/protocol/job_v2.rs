//! An additive protocol-1 operation. Reports contain facts only. The host
//! verifies their identity, decides when to ask and owns the durable decision.
use super::{
    Diagnostics, Identity, IntegrityReport, JobFailure, JobOutput, JobPage, JobPolicy, JobReport,
    JobRequest, MediaSource, PaperMode,
};
use crate::{
    document::DocumentKind, OutputFormat, RenderMode, Settings, MAX_INPUT_BYTES, MAX_PAGES,
};
use anyhow::{bail, ensure, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{ops::Range, path::PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobRequestV2 {
    pub input: PathBuf,
    pub directory: PathBuf,
    pub kind: DocumentKind,
    pub settings: Settings,
    pub output: JobOutput,
    pub expected_report_id: Option<String>,
}

pub(super) fn digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

impl JobRequestV2 {
    pub fn validate(&self) -> Result<()> {
        self.validate_for(Diagnostics::V2)
    }
    pub fn validate_for(&self, operation: Diagnostics) -> Result<()> {
        self.settings.validate_for(Some(self.kind))?;
        ensure!(
            self.kind != DocumentKind::Design || operation == Diagnostics::V5,
            "Expected a printer language"
        );
        ensure!(
            self.settings.job_policy.clock_unix_ms.is_some(),
            "A frozen job clock is required"
        );
        ensure!(
            self.expected_report_id.as_deref().is_none_or(digest),
            "Invalid expected report ID"
        );
        let vector_pdf = self.settings.format == OutputFormat::Pdf
            && self.settings.render_mode == RenderMode::Vector;
        match self.output {
            JobOutput::Inspect | JobOutput::Preview => ensure!(
                self.expected_report_id.is_none(),
                "Preview and inspection cannot supply approval"
            ),
            JobOutput::Render => ensure!(!vector_pdf, "Use the vector PDF operation"),
            JobOutput::VectorPdf => ensure!(vector_pdf, "Expected vector PDF settings"),
        }
        Ok(())
    }
    pub fn profile(&self) -> JobProfile {
        let s = &self.settings;
        JobProfile {
            kind: self.kind,
            policy: s.job_policy,
            width_mm: s.width_mm,
            height_mm: s.height_mm,
            dpmm: s.dpmm,
            antialias: s.antialias,
            format: s.format,
            mode: s.render_mode,
            scale: s.output_scale(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobProfile {
    pub kind: DocumentKind,
    pub policy: JobPolicy,
    pub width_mm: f64,
    pub height_mm: f64,
    pub dpmm: i32,
    pub antialias: bool,
    pub format: OutputFormat,
    pub mode: RenderMode,
    pub scale: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageGeometryV2 {
    pub dpmm: i32,
    pub width_mm: f64,
    pub height_mm: f64,
    pub width_source: MediaSource,
    pub height_source: MediaSource,
    pub declared_width_mm: Option<f64>,
    pub declared_height_mm: Option<f64>,
    pub width_dots: u32,
    pub height_dots: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingSeverity {
    Info,
    Warning,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElementKind {
    Text,
    Barcode,
    Caption,
    Graphic,
    Bitmap,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    Partial,
    Outside,
    Unknown,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Evidence {
    Ink,
    Disjoint,
    Conservative,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<super::MediaReason>,
    pub code: String,
    pub severity: FindingSeverity,
    pub page: usize,
    pub bytes: Option<Range<usize>>,
    pub declaration: Option<String>,
    pub message: String,
    pub element: Option<usize>,
    pub kind: Option<ElementKind>,
    pub visibility: Option<Visibility>,
    pub evidence: Option<Evidence>,
    pub bounds_dots: Option<[i64; 4]>,
    pub clip_dots: Option<[i64; 4]>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FindingSummary {
    pub affected_pages: usize,
    pub info: usize,
    pub warnings: usize,
    pub outside: usize,
    pub partial: usize,
    pub outside_barcodes: usize,
    pub partial_barcodes: usize,
    pub unknown: usize,
    pub omitted: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobPageV2 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<super::TemplatePage>,
    pub number: usize,
    pub format: usize,
    pub copy: usize,
    pub copies: usize,
    pub geometry: PageGeometryV2,
    pub width: u32,
    pub height: u32,
    pub findings: Vec<Finding>,
    pub summary: FindingSummary,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobReportV2 {
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<super::DesignCoverage>,
    /// Optional on the wire so older report digests remain byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<Box<super::QualityReport>>,
    /// Only present on versions 3 and 4.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrity: Option<Box<IntegrityReport>>,
    pub report_id: String,
    pub input_sha256: String,
    pub engine: Identity,
    pub profile: JobProfile,
    pub complete: bool,
    pub pages: Vec<JobPageV2>,
    pub summary: FindingSummary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisReason {
    Inspect,
    Findings,
    Changed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum JobReplyV2 {
    Analyzed {
        report: JobReportV2,
        reason: AnalysisReason,
    },
    Ready {
        report: JobReportV2,
        artifacts: Vec<PathBuf>,
    },
    Rejected {
        failure: JobFailure,
    },
}

impl JobReplyV2 {
    pub fn report(&self) -> Result<&JobReportV2> {
        match self {
            Self::Analyzed { report, .. } | Self::Ready { report, .. } => Ok(report),
            Self::Rejected { failure } => Err(failure.clone().into()),
        }
    }
}

impl FindingSummary {
    fn fields(&self) -> [usize; 9] {
        [
            self.affected_pages,
            self.info,
            self.warnings,
            self.outside,
            self.partial,
            self.outside_barcodes,
            self.partial_barcodes,
            self.unknown,
            self.omitted,
        ]
    }
    fn count(&mut self, d: &Finding) {
        self.affected_pages = 1;
        match d.severity {
            FindingSeverity::Info => self.info += 1,
            FindingSeverity::Warning => self.warnings += 1,
        }
        let barcode = usize::from(d.kind == Some(ElementKind::Barcode));
        match d.visibility {
            Some(Visibility::Outside) => {
                self.outside += 1;
                self.outside_barcodes += barcode;
            }
            Some(Visibility::Partial) => {
                self.partial += 1;
                self.partial_barcodes += barcode;
            }
            Some(Visibility::Unknown) => self.unknown += 1,
            None => {}
        }
    }

    fn validate(&self, details: Self) -> Result<()> {
        // Bound every count before arithmetic, including values from installed engines.
        ensure!(
            self.fields()
                .into_iter()
                .all(|n| n <= 2 * MAX_INPUT_BYTES as usize),
            "Invalid diagnostic count"
        );
        let layout = self.outside + self.partial + self.unknown;
        let shown = details.outside + details.partial + details.unknown;
        let contains_details = self
            .fields()
            .into_iter()
            .zip(details.fields())
            .all(|(total, visible)| total >= visible);
        ensure!(
            contains_details
                && self.affected_pages == usize::from(self.info + self.warnings > 0)
                && self.info <= 1
                && self.warnings >= layout
                && self.outside_barcodes <= self.outside
                && self.partial_barcodes <= self.partial,
            "Engine diagnostic counts disagree with the page"
        );
        // A missing barcode in the omitted set cannot consume the count
        // of a visible non-barcode finding. Parser warnings, especially
        // ignored declarations, must always be present.
        ensure!(
            self.outside - self.outside_barcodes >= details.outside - details.outside_barcodes
                && self.partial - self.partial_barcodes
                    >= details.partial - details.partial_barcodes
                && self.warnings - layout == details.warnings - shown
                && self.omitted == (self.info - details.info) + (layout - shown),
            "Engine omitted counts disagree with the details"
        );
        Ok(())
    }
}

impl Finding {
    fn validate(&self, page: &JobPageV2, request: &JobRequestV2, input: &[u8]) -> Result<()> {
        ensure!(
            (self.reason.is_none() || self.code == "media.approximate")
                && self.page == page.number
                && !self.message.is_empty()
                && self.message.len() <= 1024
                && self
                    .bytes
                    .as_ref()
                    .is_none_or(|r| r.start <= r.end && r.end <= input.len()),
            "Invalid engine finding"
        );
        let appearance = match self.code.as_str() {
            "content.outside" => Some((Visibility::Outside, Evidence::Disjoint)),
            "media.clipped" => Some((Visibility::Partial, Evidence::Ink)),
            "media.clip_risk" => Some((Visibility::Unknown, Evidence::Conservative)),
            "media.reference" | "media.approximate" | "media.resized" => None,
            "job.incomplete" if request.output == JobOutput::Preview => None,
            "media.size_difference" if request.settings.job_policy.paper == PaperMode::Fixed => {
                None
            }
            "media.invalid_ignored" if request.settings.job_policy.paper == PaperMode::Fixed => {
                let span = self
                    .bytes
                    .clone()
                    .ok_or_else(|| anyhow::anyhow!("Missing declaration location"))?;
                let raw = &input[span];
                ensure!(
                    !raw.is_empty()
                        && self.declaration.as_deref()
                            == Some(String::from_utf8_lossy(&raw[..raw.len().min(96)]).as_ref()),
                    "Invalid declaration excerpt"
                );
                None
            }
            _ => bail!("Unsupported engine diagnostic. Restore a compatible engine."),
        };
        ensure!(
            (self.severity == FindingSeverity::Info) == (self.code == "media.size_difference")
                && self.declaration.is_some() == (self.code == "media.invalid_ignored"),
            "Invalid diagnostic severity or declaration"
        );
        if let Some((visibility, evidence)) = appearance {
            let (Some(bounds), Some(window)) = (self.bounds_dots, self.clip_dots) else {
                bail!("Missing object geometry")
            };
            // Partial ink must reach the window. The converse does not hold:
            // separated ink can straddle the window without marking it.
            if visibility == Visibility::Partial {
                ensure!(
                    bounds[0] < window[2]
                        && bounds[1] < window[3]
                        && bounds[2] > window[0]
                        && bounds[3] > window[1],
                    "Partial clipping requires ink bounds inside the printable area"
                );
            }
            let g = &page.geometry;
            ensure!(
                self.element.is_some_and(|n| n > 0)
                    && self.kind.is_some()
                    && self.visibility == Some(visibility)
                    && self.evidence == Some(evidence)
                    && bounds[2] > bounds[0]
                    && bounds[3] > bounds[1]
                    && window[0] >= 0
                    && window[1] >= 0
                    && window[2] > window[0]
                    && window[3] > window[1]
                    && window[2] <= i64::from(g.width_dots)
                    && window[3] <= i64::from(g.height_dots)
                    && (bounds[0] < window[0]
                        || bounds[1] < window[1]
                        || bounds[2] > window[2]
                        || bounds[3] > window[3]),
                "Invalid clipping evidence"
            );
        } else {
            ensure!(
                self.element.is_none()
                    && self.kind.is_none()
                    && self.visibility.is_none()
                    && self.evidence.is_none()
                    && self.bounds_dots.is_none()
                    && self.clip_dots.is_none(),
                "Invalid media finding"
            );
        }
        Ok(())
    }
}

impl JobPageV2 {
    /// Reuse Studio's existing media, page order and preview validators. This
    /// projection is for artifact handling only. Decisions always use v2.
    pub fn page(&self, output: JobOutput) -> JobPage {
        let g = &self.geometry;
        JobPage {
            number: self.number,
            format: self.format,
            copy: self.copy,
            copies: self.copies,
            width: self.width,
            height: self.height,
            width_mm: g.width_mm,
            height_mm: g.height_mm,
            width_source: g.width_source,
            height_source: g.height_source,
            declared_width_mm: g.declared_width_mm,
            declared_height_mm: g.declared_height_mm,
            file: matches!(output, JobOutput::Render | JobOutput::Preview)
                .then(|| PathBuf::from(format!("page-{}.png", self.number))),
            warnings: vec![],
        }
    }
}

impl JobReportV2 {
    pub fn input_digest(input: &[u8]) -> String {
        format!("{:x}", Sha256::digest(input))
    }

    /// A versioned semantic digest shared by the independent adapter and host.
    /// The host separately binds its output location and the current attempt.
    pub fn semantic_id(&self) -> Result<String> {
        let mut canonical = self.clone();
        canonical.report_id.clear();
        // Editing is permissive. No preview is accepted in place of a strict
        // inspection, but the two may describe exactly the same printable job.
        canonical.complete = true;
        canonical.engine.capabilities.sort();
        canonical.engine.design_versions.sort();
        for page in &mut canonical.pages {
            for f in &mut page.findings {
                f.message.clear();
            }
            page.findings
                .sort_by_cached_key(|f| serde_json::to_vec(f).unwrap_or_default());
        }
        if let Some(quality) = canonical.quality.as_mut() {
            for p in &mut quality.pages {
                p.findings
                    .sort_by_cached_key(|f| serde_json::to_vec(f).unwrap_or_default());
            }
        }
        let mut hash = Sha256::new();
        hash.update(match self.version {
            2 => b"labelize-studio.job-report.v2\0",
            3 => b"labelize-studio.job-report.v3\0",
            4 => b"labelize-studio.job-report.v4\0",
            5 => b"labelize-studio.job-report.v5\0",
            _ => bail!("Unsupported job report version"),
        });
        hash.update(serde_json::to_vec(&canonical)?);
        Ok(format!("{:x}", hash.finalize()))
    }
    pub fn missing_barcodes(&self) -> usize {
        self.integrity
            .as_ref()
            .map_or(self.summary.outside_barcodes, |p| p.missing_barcodes)
    }

    pub fn damaged_barcodes(&self) -> usize {
        self.quality.as_ref().map_or(0, |q| q.damaged_barcodes)
    }

    pub fn has_warnings(&self) -> bool {
        self.summary.warnings > 0
            || self.missing_barcodes() > 0
            || self.quality.as_ref().is_some_and(|q| q.warnings > 0)
    }

    pub fn analysis_reason(&self, request: &JobRequestV2) -> Option<AnalysisReason> {
        match request.output {
            JobOutput::Inspect => Some(AnalysisReason::Inspect),
            JobOutput::Preview => None,
            _ => match &request.expected_report_id {
                Some(expected) if expected != &self.report_id => Some(AnalysisReason::Changed),
                None if self.has_warnings() => Some(AnalysisReason::Findings),
                _ => None,
            },
        }
    }
    pub fn artifacts(&self, output: JobOutput) -> Vec<PathBuf> {
        match output {
            JobOutput::Inspect => vec![],
            JobOutput::VectorPdf => vec![PathBuf::from("output.pdf")],
            JobOutput::Render if self.profile.format == OutputFormat::Zpl => {
                vec!["output.zpl".into()]
            }
            _ => self
                .pages
                .iter()
                .map(|p| PathBuf::from(format!("page-{}.png", p.number)))
                .collect(),
        }
    }

    pub fn validate(&self, request: &JobRequestV2, engine: &Identity, input: &[u8]) -> Result<()> {
        self.validate_for(Diagnostics::V2, request, engine, input)
    }

    pub fn validate_for(
        &self,
        operation: Diagnostics,
        request: &JobRequestV2,
        engine: &Identity,
        input: &[u8],
    ) -> Result<()> {
        request.validate_for(operation)?;
        ensure!(
            self.coverage.is_some() == (operation == Diagnostics::V5)
                && engine.supports_diagnostics_v2()
                && (!request.settings.job_policy.declared_copies
                    || (operation != Diagnostics::V2 && engine.supports_declared_copies()))
                && &self.engine == engine
                && self.quality.is_some() == matches!(operation, Diagnostics::V4 | Diagnostics::V5)
                && match operation {
                    Diagnostics::V2 =>
                        self.version == 2
                            && self.integrity.is_none()
                            && self.complete == (request.output != JobOutput::Preview),
                    Diagnostics::V5 =>
                        engine.supports_design_output()
                            && self.version == 5
                            && self.integrity.is_some()
                            && self.complete,
                    Diagnostics::V4 =>
                        engine.supports_diagnostics_v4()
                            && self.version == 4
                            && self.integrity.is_some()
                            && self.complete,
                    Diagnostics::V3 =>
                        engine.supports_diagnostics_v3()
                            && self.version == 3
                            && self.integrity.is_some()
                            && self.complete,
                }
                && self.profile == request.profile()
                && !input.is_empty()
                && (input.len() as u64) <= MAX_INPUT_BYTES
                && self.input_sha256 == Self::input_digest(input)
                && (1..=MAX_PAGES).contains(&self.pages.len()),
            "Engine report does not match this job"
        );
        let projected = JobReport {
            version: 1,
            kind: self.profile.kind,
            policy: self.profile.policy,
            output: request.output,
            pages: self.pages.iter().map(|p| p.page(request.output)).collect(),
        };
        let mut validated_settings = request.settings.clone();
        if request.kind == DocumentKind::Design {
            #[derive(Deserialize)]
            struct Dimensions {
                width_mm: f64,
                height_mm: f64,
            }
            let doc: Dimensions = serde_json::from_slice(input)?;
            ensure!(
                self.pages.len() == 1
                    && self.pages[0].geometry.width_mm == doc.width_mm
                    && self.pages[0].geometry.height_mm == doc.height_mm,
                "Incorrect design dimensions"
            );
            validated_settings.width_mm = doc.width_mm;
            validated_settings.height_mm = doc.height_mm;
        }
        projected.validate(&JobRequest {
            input: request.input.clone(),
            directory: request.directory.clone(),
            settings: validated_settings,
            policy: request.settings.job_policy,
            kind: request.kind,
            output: request.output,
        })?;
        let mut totals = [0usize; 9];
        let mut detail_bytes = 0;
        if let Some(integrity) = &self.integrity {
            integrity.validate(self, input.len(), &mut detail_bytes)?;
        }
        if let Some(quality) = &self.quality {
            quality.validate(self, &mut detail_bytes)?;
        }
        if let Some(evidence) = &self.coverage {
            if request.kind == DocumentKind::Design {
                #[cfg(feature = "render")]
                evidence.check_inventory(
                    &self.input_sha256,
                    &super::SourceSymbol::inventory(input)?,
                    1,
                )?;
                #[cfg(not(feature = "render"))]
                bail!("A rendering host must verify design sources");
            } else {
                ensure!(
                    self.template_digest().is_some() && engine.supports_bound_output(),
                    "Missing design origin"
                );
            }
            evidence.check_results(self)?;
            detail_bytes += serde_json::to_vec(evidence)?.len();
            ensure!(detail_bytes <= 1024 * 1024, "Excessive design coverage");
        }
        for (index, p) in self.pages.iter().enumerate() {
            ensure!(
                p.template.as_ref().map(|t| t.map_sha256.as_str()) == self.template_digest(),
                "Template evidence differs between pages"
            );
            if let Some(layout) = &p.template {
                detail_bytes += serde_json::to_vec(layout)?.len();
                ensure!(
                    matches!(operation, Diagnostics::V4 | Diagnostics::V5)
                        && engine.supports_field_origins()
                        && digest(&layout.map_sha256)
                        && detail_bytes <= 1024 * 1024,
                    "Invalid or excessive template evidence"
                );
            }
            let g = &p.geometry;
            ensure!(
                g.dpmm == self.profile.dpmm
                    && g.width_dots.checked_mul(self.profile.scale) == Some(p.width)
                    && g.height_dots.checked_mul(self.profile.scale) == Some(p.height)
                    && p.findings.len() <= 64,
                "Invalid source geometry or too many diagnostics"
            );
            let mut counted = FindingSummary::default();
            for f in &p.findings {
                ensure!(
                    f.reason.is_none()
                        || matches!(operation, Diagnostics::V4 | Diagnostics::V5)
                            && engine.supports_job_reasons(),
                    "Unexpected media reason"
                );
                f.validate(p, request, input)?;
                counted.count(f);
                detail_bytes += serde_json::to_vec(f)?.len();
                ensure!(
                    detail_bytes <= 1024 * 1024,
                    "Job diagnostic budget exceeded"
                );
            }
            p.summary.validate(counted)?;
            let smaller = self.profile.policy.paper == PaperMode::Fixed
                && (g.declared_width_mm.is_some_and(|x| x > g.width_mm)
                    || g.declared_height_mm.is_some_and(|y| y > g.height_mm));
            ensure!(
                p.summary.info
                    == usize::from(
                        smaller
                            && p.summary.outside + p.summary.partial + p.summary.unknown == 0
                            && self
                                .integrity
                                .as_ref()
                                .is_none_or(|v| v.pages[index].omissions.is_empty())
                    ),
                "Invalid media difference count"
            );
            for (total, n) in totals.iter_mut().zip(p.summary.fields()) {
                *total = total
                    .checked_add(n)
                    .ok_or_else(|| anyhow::anyhow!("Invalid job totals"))?;
            }
        }
        ensure!(
            self.summary.fields() == totals && self.report_id == self.semantic_id()?,
            "Invalid engine report digest or totals"
        );
        Ok(())
    }
}

impl JobReplyV2 {
    pub fn validate(&self, request: &JobRequestV2, engine: &Identity, input: &[u8]) -> Result<()> {
        self.validate_for(Diagnostics::V2, request, engine, input)
    }

    pub fn validate_for(
        &self,
        operation: Diagnostics,
        request: &JobRequestV2,
        engine: &Identity,
        input: &[u8],
    ) -> Result<()> {
        request.validate_for(operation)?;
        match self {
            Self::Rejected { failure: f } => {
                match (operation, f.integrity.as_deref()) {
                    (Diagnostics::V2, None) if engine.supports_diagnostics_v2() => (),
                    (Diagnostics::V4 | Diagnostics::V5, Some(c))
                        if engine.supports_diagnostics_v4() =>
                    {
                        c.validate(f, input.len())?
                    }
                    (Diagnostics::V3, Some(c)) if engine.supports_diagnostics_v3() => {
                        c.validate(f, input.len())?
                    }
                    _ => bail!("Mismatched engine rejection version"),
                }
                ensure!(
                    (matches!(
                        f.code.as_str(),
                        "media.invalid"
                            | "job.incomplete"
                            | "data.truncated"
                            | "job.invalid"
                            | "job.empty"
                            | "layout.invalid"
                            | "options.invalid"
                            | "limit.exceeded"
                    ) || (operation != Diagnostics::V2 && f.code == "job.page_loss"))
                        && f.page.is_none_or(|n| (1..=MAX_PAGES + 1).contains(&n))
                        && f.bytes
                            .as_ref()
                            .is_none_or(|r| r.start <= r.end && r.end <= input.len())
                        && !f.message.is_empty()
                        && f.message.len() <= 4096,
                    "Invalid engine rejection"
                );
            }
            Self::Ready { report, artifacts } => {
                report.validate_for(operation, request, engine, input)?;
                ensure!(
                    report.analysis_reason(request).is_none()
                        && *artifacts == report.artifacts(request.output)
                        && !artifacts.is_empty(),
                    "Unapproved or inconsistent engine artifacts"
                );
            }
            Self::Analyzed { report, reason } => {
                report.validate_for(operation, request, engine, input)?;
                ensure!(
                    report.analysis_reason(request) == Some(*reason),
                    "Inconsistent engine analysis"
                );
            }
        }
        Ok(())
    }
}
