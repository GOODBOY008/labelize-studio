//! A decision authorizes one immutable output. It never changes the parser's
//! verdict on malformed input, unsupported jobs or resource limits.
mod v2;
use crate::{
    document::DocumentKind,
    engine::{
        self,
        protocol::{Identity, JobOutput, JobReport, JobRequest, JobWarning},
    },
    AppPaths, JobRecord, PrintJobInput, Settings,
};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fmt, path::PathBuf};
pub use v2::*;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Notice {
    pub warning: JobWarning,
    pub width_mm: f64,
    pub height_mm: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Review {
    pub key: String,
    pub notices: Vec<Notice>,
}

impl fmt::Display for Review {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Review the print warnings before exporting")
    }
}
impl std::error::Error for Review {}

impl Review {
    pub fn from_report(
        id: &str,
        digest: &str,
        settings: &Settings,
        engine: &Identity,
        report: &JobReport,
    ) -> Result<Option<Self>> {
        if report.warnings().next().is_none() {
            return Ok(None);
        }
        // Keep preview/render file names and localized explanations out of
        // the decision. A different page, fallback, copy or engine invalidates it.
        let mut hash = Sha256::new();
        hash.update(serde_json::to_vec(&(
            "approval-v1",
            id,
            digest,
            settings,
            engine,
            report.version,
            report.kind,
            report.policy,
        ))?);
        let mut notices = Vec::new();
        for p in &report.pages {
            hash.update(serde_json::to_vec(&(
                p.number,
                p.format,
                p.copy,
                p.copies,
                p.width,
                p.height,
                p.width_mm,
                p.height_mm,
                p.width_source,
                p.height_source,
                p.declared_width_mm,
                p.declared_height_mm,
            ))?);
            for warning in &p.warnings {
                hash.update(serde_json::to_vec(&(
                    &warning.code,
                    warning.page,
                    &warning.bytes,
                    &warning.declaration,
                ))?);
                notices.push(Notice {
                    warning: warning.clone(),
                    width_mm: p.width_mm,
                    height_mm: p.height_mm,
                });
            }
        }
        ensure!(
            serde_json::to_vec(&notices)?.len() <= 1024 * 1024,
            "Too many diagnostics for a single job"
        );
        Ok(Some(Self {
            key: format!("{:x}", hash.finalize()),
            notices,
        }))
    }
}

/// Designs use a separate checked operation when available. IPP stays raster.
/// Old engines may serve unmodified old documents. No explicit mode may be lost.
pub fn use_job_api(identity: &Identity, kind: DocumentKind, settings: &Settings) -> Result<bool> {
    if kind == DocumentKind::Design {
        return Ok(identity.supports_design_output());
    }
    ensure!(
        !settings.job_policy.declared_copies || identity.supports_declared_copies(),
        "This document requests declared copies. Update or restore a compatible engine."
    );
    ensure!(
        identity.supports_jobs() || settings.job_policy.is_legacy(),
        "This paper mode requires a newer Labelize engine"
    );
    Ok(identity.supports_jobs())
}

impl JobRecord {
    pub fn label_input(&self, paths: &AppPaths) -> Result<Option<(PathBuf, DocumentKind)>> {
        self.input.validate_paths()?;
        let (file, kind) = match &self.input {
            PrintJobInput::LabelFile { file, language } => (file, *language),
            PrintJobInput::Zpl { file } => (file, DocumentKind::Zpl),
            PrintJobInput::RasterPages { .. } => return Ok(None),
        };
        let input = paths.job_dir(&self.id)?.join(file);
        ensure!(
            std::fs::symlink_metadata(&input)?.is_file(),
            "Invalid input file"
        );
        Ok(Some((input, kind)))
    }

    /// Rebuild a held preview from the original snapshot, without acquiring a
    /// scheduling slot or publishing anything to the destination.
    pub fn review_preview(&self, paths: &AppPaths, directory: PathBuf) -> Result<JobReport> {
        use anyhow::Context;
        ensure!(
            self.state == crate::JobState::Held
                && self.lifecycle.hold == Some(crate::HoldReason::Approval),
            "No warning to review"
        );
        let (input, kind) = self.label_input(paths)?.context("Expected a print job")?;
        let identity = self.engine.as_ref().context("Missing engine snapshot")?;
        let client = engine::Client::pinned(paths, Some(identity))?;
        let digest = engine::hash(&input)?;
        ensure!(
            self.lifecycle.input_sha256.as_ref() == Some(&digest),
            "Input changed after acceptance"
        );
        if self.lifecycle.version >= 3 && self.requires_diagnostics_v3() {
            use engine::protocol::{JobReplyV2, JobRequestV2};
            let req = JobRequestV2 {
                input,
                directory,
                kind,
                settings: self.settings.clone(),
                output: JobOutput::Preview,
                expected_report_id: None,
            };
            self.verify_template_map(paths)?;
            let result = if self.requires_design_coverage() {
                match self.template_map_digest() {
                    Some(digest) => client.bound_output(&req, digest, None)?,
                    None => client.design_output(&req, None)?,
                }
            } else if let Some(map) = self.template_map_digest() {
                client.bound_job_v4(&req, map, None)?
            } else if self.lifecycle.version == 3 {
                // Historical previews can never be converted into a v3 confirmation.
                client.job_v2(&req, None)?
            } else if self.requires_diagnostics_v4() {
                client.job_v4(&req, None)?
            } else {
                client.job_v3(&req, None)?
            };
            let report = result.report()?;
            ensure!(
                matches!(result, JobReplyV2::Ready { .. })
                    && self.lifecycle.report.as_ref() == Some(&ReportRef::from(report)),
                "Print warnings changed. Refresh the job before exporting"
            );
            return Ok(JobReport {
                version: 1,
                kind,
                policy: self.settings.job_policy,
                output: JobOutput::Preview,
                pages: report
                    .pages
                    .iter()
                    .map(|p| p.page(JobOutput::Preview))
                    .collect(),
            });
        }
        let report = client.render_job(&JobRequest {
            input,
            directory,
            kind,
            settings: self.settings.clone(),
            policy: self.settings.job_policy,
            output: JobOutput::Preview,
        })?;
        let review = Review::from_report(&self.id, &digest, &self.settings, identity, &report)?;
        ensure!(
            review.as_ref().map(|r| &r.key) == self.lifecycle.warning_key.as_ref(),
            "Print warnings changed. Refresh the job before exporting"
        );
        Ok(report)
    }
}
