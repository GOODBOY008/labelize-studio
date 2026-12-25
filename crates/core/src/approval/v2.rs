//! Host-owned approval. The adapter's report ID alone is never consent.
use crate::{
    document::DocumentKind,
    engine::protocol::{FindingSummary, Identity, JobReportV2},
    JobRecord, PrintJobInput, Settings,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const POLICY_VERSION: u32 = 2;

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Consent {
    NoWarnings,
    Warnings,
    MissingBarcodes,
}

impl Consent {
    pub fn required(counts: FindingSummary) -> Self {
        if counts.outside_barcodes != 0 {
            Self::MissingBarcodes
        } else if counts.warnings != 0 {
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
}

impl From<&JobReportV2> for ReportRef {
    fn from(r: &JobReportV2) -> Self {
        Self {
            version: r.version,
            report_id: r.report_id.clone(),
            summary: r.summary,
            pages: r.pages.len(),
        }
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Confirmation {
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
        ensure!(
            report.version == 2 && report.complete && report.report_id == report.semantic_id()?,
            "Inspect the complete job before confirming"
        );
        ensure!(
            consent == Consent::required(report.summary),
            "The confirmation must match this report, including any missing barcodes"
        );
        let mut proof = Self {
            policy_version: POLICY_VERSION,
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
            "studio-confirmation-v2",
            self.policy_version,
            id,
            generation,
            &self.report_id,
            self.consent,
            digest,
            settings,
            engine,
        ))?;
        Ok(format!("{:x}", Sha256::digest(bytes)))
    }

    pub(crate) fn verify(&self, job: &JobRecord) -> Result<()> {
        let digest = job
            .lifecycle
            .input_sha256
            .as_ref()
            .context("Missing input digest")?;
        let engine = job.engine.as_ref().context("Missing engine snapshot")?;
        ensure!(
            job.requires_diagnostics_v2()
                && engine.supports_diagnostics_v2()
                && self.policy_version == POLICY_VERSION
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
    pub fn needs_fresh_review(&self) -> bool {
        self.lifecycle.version < 3
            && self.lifecycle.intent.is_none()
            && (self.lifecycle.approval.is_some()
                || self.lifecycle.warning_key.is_some()
                || !self.lifecycle.warnings.is_empty()
                || self.lifecycle.hold == Some(crate::HoldReason::Approval))
    }

    pub fn requires_diagnostics_v2(&self) -> bool {
        self.lifecycle.version >= 3
            && matches!(
                self.input,
                PrintJobInput::Zpl { .. } | PrintJobInput::LabelFile { .. }
            )
            && !matches!(
                self.input,
                PrintJobInput::LabelFile {
                    language: DocumentKind::Design,
                    ..
                }
            )
    }

    /// Confirm the current attempt independently of the engine's output gate.
    pub(crate) fn permits_report(&self, report: &JobReportV2) -> Result<bool> {
        ensure!(
            self.requires_diagnostics_v2()
                && report.complete
                && report.version == 2
                && self.lifecycle.input_sha256.as_ref() == Some(&report.input_sha256)
                && self.engine.as_ref() == Some(&report.engine),
            "The verified job snapshot changed"
        );
        let required = Consent::required(report.summary);
        let Some(proof) = self.lifecycle.confirmation.as_ref() else {
            return Ok(required == Consent::NoWarnings);
        };
        proof.verify(self)?;
        Ok(proof.report_id == report.report_id && proof.consent == required)
    }
}
