//! Host-owned approval. The adapter's report ID alone is never consent.
use crate::{
    document::DocumentKind,
    engine::protocol::{FindingSummary, Identity, JobReportV2},
    JobRecord, PrintJobInput, Settings,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const INTEGRITY_POLICY: u32 = 3;
const QUALITY_POLICY: u32 = 4;
const DESIGN_POLICY: u32 = 5;

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Consent {
    NoWarnings,
    Warnings,
    MissingBarcodes,
    DamagedBarcodes,
    MissingAndDamagedBarcodes,
}

impl Consent {
    pub fn accepts_missing(self) -> bool {
        matches!(
            self,
            Self::MissingBarcodes | Self::MissingAndDamagedBarcodes
        )
    }
    pub fn accepts_damage(self) -> bool {
        matches!(
            self,
            Self::DamagedBarcodes | Self::MissingAndDamagedBarcodes
        )
    }
    pub fn high_risk(self) -> bool {
        self.accepts_missing() || self.accepts_damage()
    }

    fn required(counts: FindingSummary, capacity: usize, quality: Option<QualityCounts>) -> Self {
        let missing = counts.outside_barcodes != 0 || capacity != 0;
        if quality.is_some_and(|q| q.damaged_barcodes > 0) {
            if missing {
                Self::MissingAndDamagedBarcodes
            } else {
                Self::DamagedBarcodes
            }
        } else if missing {
            Self::MissingBarcodes
        } else if counts.warnings != 0 || quality.is_some_and(|q| q.warnings > 0) {
            Self::Warnings
        } else {
            Self::NoWarnings
        }
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportRef {
    pub version: u32,
    pub report_id: String,
    pub summary: FindingSummary,
    pub pages: usize,
    /// Leave absent on historical reports to preserve delivery receipt bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrity: Option<IntegrityCounts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<QualityCounts>,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QualityCounts {
    pub warnings: usize,
    pub damaged_barcodes: usize,
    pub uncertain_barcodes: usize,
    pub affected_pages: usize,
}

impl From<&crate::engine::protocol::QualityReport> for QualityCounts {
    fn from(r: &crate::engine::protocol::QualityReport) -> Self {
        Self {
            warnings: r.warnings,
            damaged_barcodes: r.damaged_barcodes,
            uncertain_barcodes: r.uncertain_barcodes,
            affected_pages: r
                .pages
                .iter()
                .filter(|p| {
                    p.layout_warnings != 0 || p.omitted_barcodes != 0 || !p.findings.is_empty()
                })
                .count(),
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntegrityCounts {
    pub capacity_barcodes: usize,
    pub capacity_fields: usize,
    pub affected_pages: usize,
}

impl JobReportV2 {
    pub fn required_consent(&self) -> Consent {
        Consent::required(
            self.summary,
            self.integrity.as_ref().map_or(0, |r| r.capacity_barcodes),
            self.quality.as_deref().map(Into::into),
        )
    }
}

impl ReportRef {
    pub fn required_consent(&self) -> Consent {
        Consent::required(
            self.summary,
            self.integrity.map_or(0, |r| r.capacity_barcodes),
            self.quality,
        )
    }
}

impl From<&JobReportV2> for ReportRef {
    fn from(r: &JobReportV2) -> Self {
        Self {
            version: r.version,
            quality: r.quality.as_deref().map(Into::into),
            report_id: r.report_id.clone(),
            summary: r.summary,
            pages: r.pages.len(),
            integrity: r.integrity.as_ref().map(|i| IntegrityCounts {
                capacity_barcodes: i.capacity_barcodes,
                capacity_fields: i.capacity_fields,
                affected_pages: r
                    .pages
                    .iter()
                    .zip(&i.pages)
                    .filter(|(p, f)| p.summary.affected_pages > 0 || !f.omissions.is_empty())
                    .count(),
            }),
        }
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateBinding {
    pub source_sha256: String,
    pub values_sha256: String,
    /// Required for a mapped job. Older submissions retain their exact digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub map_sha256: Option<String>,
}

impl TemplateBinding {
    pub fn new(source: &[u8], record: &[u8]) -> Self {
        Self {
            source_sha256: JobReportV2::input_digest(source),
            values_sha256: JobReportV2::input_digest(record),
            map_sha256: None,
        }
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Confirmation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<TemplateBinding>,
    pub policy_version: u32,
    pub report_id: String,
    pub consent: Consent,
    pub key: String,
}

impl Confirmation {
    pub fn for_report(
        id: &str,
        generation: u32,
        settings: &Settings,
        report: &JobReportV2,
        consent: Consent,
    ) -> Result<Self> {
        Self::for_input(id, generation, settings, report, consent, None)
    }

    pub fn for_input(
        id: &str,
        generation: u32,
        settings: &Settings,
        report: &JobReportV2,
        consent: Consent,
        template: Option<TemplateBinding>,
    ) -> Result<Self> {
        ensure!(
            report.template_digest() == template.as_ref().and_then(|t| t.map_sha256.as_deref())
                && report.integrity.is_some()
                && (report.version == DESIGN_POLICY) == report.coverage.is_some()
                && match report.version {
                    3 => report.engine.supports_diagnostics_v3() && report.quality.is_none(),
                    4 => report.engine.supports_diagnostics_v4() && report.quality.is_some(),
                    DESIGN_POLICY =>
                        report.quality.is_some()
                            && if report.profile.kind == DocumentKind::Design {
                                template.is_none() && report.engine.supports_design_output()
                            } else {
                                report.engine.supports_bound_output()
                                    && template.as_ref().is_some_and(|t| {
                                        t.map_sha256.is_some()
                                            && report
                                                .coverage
                                                .as_ref()
                                                .is_some_and(|c| c.source_sha256 == t.source_sha256)
                                    })
                            },
                    _ => false,
                }
                && report.complete
                && report.report_id == report.semantic_id()?,
            "Inspect the complete job before confirming"
        );
        ensure!(
            consent == report.required_consent(),
            "The confirmation must match this report, including all missing and damaged barcodes"
        );
        let mut proof = Self {
            template,
            policy_version: report.version,
            report_id: report.report_id.clone(),
            consent,
            key: String::new(),
        };
        proof.key = proof.binding(
            id,
            generation,
            settings,
            &report.input_sha256,
            &report.engine,
        )?;
        Ok(proof)
    }

    fn binding(
        &self,
        id: &str,
        generation: u32,
        settings: &Settings,
        digest: &str,
        engine: &Identity,
    ) -> Result<String> {
        let bytes = serde_json::to_vec(&(
            match self.policy_version {
                INTEGRITY_POLICY => "studio-confirmation-v3",
                QUALITY_POLICY => "studio-confirmation-v4",
                DESIGN_POLICY => "studio-confirmation-v5",
                _ => anyhow::bail!("Unsupported export confirmation"),
            },
            self.policy_version,
            id,
            generation,
            &self.report_id,
            self.consent,
            digest,
            settings,
            engine,
        ))?;
        let mut hash = Sha256::new();
        hash.update(bytes);
        if let Some(template) = &self.template {
            ensure!(
                [&template.source_sha256, &template.values_sha256]
                    .into_iter()
                    .chain(template.map_sha256.iter())
                    .all(|s| s.len() == 64
                        && s.bytes()
                            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())),
                "Invalid template evidence"
            );
            hash.update(b"studio-template-v1\0");
            hash.update(serde_json::to_vec(template)?);
        }
        Ok(format!("{:x}", hash.finalize()))
    }

    pub(crate) fn verify(&self, job: &JobRecord) -> Result<()> {
        let digest = job
            .lifecycle
            .input_sha256
            .as_ref()
            .context("Missing input digest")?;
        let engine = job.engine.as_ref().context("Missing engine snapshot")?;
        ensure!(
            job.requires_diagnostics_v3()
                && job.accepts_engine(engine)
                && self.template == job.lifecycle.template
                && job.expects_template_map() == job.template_map_digest().is_some()
                && matches!(
                    (job.lifecycle.version, self.policy_version),
                    (4, INTEGRITY_POLICY) | (5 | 6, QUALITY_POLICY) | (7, DESIGN_POLICY)
                )
                && self.report_id.len() == 64
                && self
                    .report_id
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                && self.key
                    == self.binding(
                        &job.id,
                        job.lifecycle.delivery_generation,
                        &job.settings,
                        digest,
                        engine
                    )?,
            "The confirmation belongs to a different export. Review the job again"
        );
        Ok(())
    }
}

impl JobRecord {
    /// Legacy warnings cannot establish whether a barcode was missing.
    /// Preserve the original snapshot for inspection and delivery evidence.
    pub fn is_design_input(&self) -> bool {
        matches!(
            self.input,
            PrintJobInput::LabelFile {
                language: DocumentKind::Design,
                ..
            }
        )
    }
    pub fn requires_design_coverage(&self) -> bool {
        self.lifecycle.version == 7
    }
    pub(crate) fn expects_template_map(&self) -> bool {
        self.lifecycle.version == 6 || (self.requires_design_coverage() && !self.is_design_input())
    }
    pub fn needs_fresh_review(&self) -> bool {
        if self.is_design_input()
            && !self.requires_design_coverage()
            && self.lifecycle.intent.is_none()
        {
            return true;
        }
        self.requires_diagnostics_v3()
            && self.lifecycle.version < 4
            && self.lifecycle.intent.is_none()
            && (self.lifecycle.approval.is_some()
                || self.lifecycle.confirmation.is_some()
                || self.lifecycle.report.is_some()
                || self.lifecycle.warning_key.is_some()
                || !self.lifecycle.warnings.is_empty()
                || self.lifecycle.hold == Some(crate::HoldReason::Approval))
    }

    /// The current safety policy applies even to a document using its
    /// historical paper defaults. Receipts keep their original version.
    pub fn requires_diagnostics_v3(&self) -> bool {
        matches!(
            self.input,
            PrintJobInput::Zpl { .. } | PrintJobInput::LabelFile { .. }
        ) && (self.requires_design_coverage() || !self.is_design_input())
    }

    /// A persisted job keeps the diagnostic protocol it was admitted with.
    /// New commands and explicit retries require composition checks.
    pub fn requires_diagnostics_v4(&self) -> bool {
        self.lifecycle.version >= 5 && self.requires_diagnostics_v3()
    }
    /// Admission, local CLI decisions and the delivery gate accept the same
    /// versions. This includes mapped jobs and excludes historical previews.
    pub fn supports_report_confirmation(&self) -> bool {
        self.requires_diagnostics_v3() && matches!(self.lifecycle.version, 4..=7)
    }

    pub(crate) fn template_map_digest(&self) -> Option<&str> {
        self.lifecycle.template.as_ref()?.map_sha256.as_deref()
    }

    pub(crate) fn accepts_engine(&self, identity: &Identity) -> bool {
        if self.requires_design_coverage() {
            if self.is_design_input() {
                identity.supports_design_output()
            } else {
                identity.supports_bound_output()
            }
        } else if self.lifecycle.version == 6 {
            identity.supports_field_origins()
        } else if self.requires_diagnostics_v4() {
            identity.supports_diagnostics_v4()
        } else {
            identity.supports_diagnostics_v3()
        }
    }
    pub(crate) fn report_generation(&self) -> u32 {
        if self.requires_design_coverage() {
            5
        } else if self.requires_diagnostics_v4() {
            4
        } else {
            3
        }
    }
    pub(crate) fn reset_protocol(&mut self) {
        self.lifecycle.version = if self.is_design_input() || self.requires_design_coverage() {
            7
        } else if self.lifecycle.version == 6 || self.template_map_digest().is_some() {
            6
        } else if self.requires_diagnostics_v3() {
            5
        } else {
            4
        };
    }

    /// Confirm the current attempt independently of the engine's output gate.
    pub(crate) fn permits_report(&self, report: &JobReportV2) -> Result<bool> {
        ensure!(
            self.supports_report_confirmation()
                && report.complete
                && report.version == self.report_generation()
                && report.template_digest() == self.template_map_digest()
                && report.quality.is_some() == self.requires_diagnostics_v4()
                && report.coverage.is_some() == self.requires_design_coverage()
                && self.expects_template_map() == self.template_map_digest().is_some()
                && report.integrity.is_some()
                && self.accepts_engine(&report.engine)
                && self.lifecycle.input_sha256.as_ref() == Some(&report.input_sha256)
                && self.engine.as_ref() == Some(&report.engine),
            "The verified job snapshot changed"
        );
        let required = report.required_consent();
        let Some(proof) = self.lifecycle.confirmation.as_ref() else {
            return Ok(required == Consent::NoWarnings);
        };
        proof.verify(self)?;
        Ok(proof.report_id == report.report_id && proof.consent == required)
    }
}
