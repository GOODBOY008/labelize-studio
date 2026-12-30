//! The indexed queue keeps compact references. The complete diagnostic report
//! and the state transition that introduces it share one SQLite transaction.
use super::*;
use crate::approval::{Confirmation, Consent, ReportRef};
use engine::protocol::{JobOutput, JobReportV2, JobRequestV2};

pub(super) const SCHEMA_SQL: &str = "CREATE TABLE IF NOT EXISTS job_reports (
    job_id TEXT NOT NULL, generation INTEGER NOT NULL, report_id TEXT NOT NULL,
    body TEXT NOT NULL, PRIMARY KEY(job_id,generation,report_id)
)";

pub(super) fn insert(tx: &Connection, job: &JobRecord, report: &JobReportV2) -> Result<()> {
    let body = serde_json::to_string(report)?;
    ensure!(
        body.len() <= 3 * 1024 * 1024,
        "Job report exceeds the review limit. Split this job."
    );
    tx.execute(
        "INSERT INTO job_reports(job_id,generation,report_id,body) VALUES(?1,?2,?3,?4)
       ON CONFLICT(job_id,generation,report_id) DO UPDATE SET body=excluded.body",
        params![
            job.id,
            job.lifecycle.delivery_generation,
            report.report_id,
            body
        ],
    )?;
    Ok(())
}

impl Store {
    pub fn job_report(&self, id: &str, revision: u64) -> Result<JobReportV2> {
        let job = self.job(id)?;
        ensure!(
            job.lifecycle.revision == revision,
            "Job changed. Refresh its details"
        );
        let reference = job
            .lifecycle
            .report
            .as_ref()
            .context("No report for this job")?;
        let body: String = self.connection.query_row(
            "SELECT body FROM job_reports WHERE job_id=?1 AND generation=?2 AND report_id=?3",
            params![
                job.id,
                job.lifecycle.delivery_generation,
                reference.report_id
            ],
            |r| r.get(0),
        )?;
        let report: JobReportV2 = serde_json::from_str(&body)?;
        ensure!(
            reference == &ReportRef::from(&report)
                && report.complete
                && report.report_id == report.semantic_id()?
                && Some(&report.engine) == job.engine.as_ref()
                && Some(&report.input_sha256) == job.lifecycle.input_sha256.as_ref(),
            "Invalid persisted job report"
        );
        Ok(report)
    }

    #[cfg(feature = "render")]
    pub(crate) fn record_report(
        &self,
        job: &mut JobRecord,
        report: &JobReportV2,
        hold: bool,
    ) -> Result<()> {
        ensure!(
            job.supports_report_confirmation()
                && job.state == JobState::Processing
                && job.transport_complete
                && job.lifecycle.intent.is_none(),
            "Cannot attach diagnostics to this job"
        );
        let permitted = job.permits_report(report)?;
        ensure!(
            if hold {
                !permitted && report.required_consent() != Consent::NoWarnings
            } else {
                permitted
            },
            "Missing or inconsistent export confirmation"
        );
        job.lifecycle.report = Some(report.into());
        job.lifecycle.approval = None;
        job.lifecycle.warning_key = None;
        job.lifecycle.warnings.clear();
        if hold {
            job.lifecycle.confirmation = None;
            job.lifecycle.hold = Some(HoldReason::Approval);
            job.state = JobState::Held;
            job.error = None;
        }
        job.updated_at = Utc::now().to_rfc3339();
        self.write_job(job, None, Some(report))
    }

    pub fn confirm_report(
        &self,
        id: &str,
        revision: u64,
        report_id: &str,
        consent: Consent,
    ) -> Result<JobRecord> {
        let mut job = self.job(id)?;
        ensure!(
            job.supports_report_confirmation()
                && job.lifecycle.revision == revision
                && job.state == JobState::Held
                && job.lifecycle.hold == Some(HoldReason::Approval)
                && job.lifecycle.intent.is_none()
                && job.transport_complete,
            "This job is no longer waiting for this decision"
        );
        let report = self.job_report(id, revision)?;
        ensure!(
            report_id == report.report_id
                && consent != Consent::NoWarnings
                && report.version == job.report_generation(),
            "A current warning report is required"
        );
        job.verify_input(&self.paths)?;
        job.check_target()?;
        let (input, kind) = job
            .label_input(&self.paths)?
            .context("Expected printer language")?;
        let data = crate::document::read_input(&input)?;
        let req = JobRequestV2 {
            input,
            kind,
            settings: job.settings.clone(),
            output: JobOutput::Inspect,
            directory: Default::default(),
            expected_report_id: None,
        };
        report.validate_for(
            if job.requires_design_coverage() {
                engine::protocol::Diagnostics::V5
            } else if job.requires_diagnostics_v4() {
                engine::protocol::Diagnostics::V4
            } else {
                engine::protocol::Diagnostics::V3
            },
            &req,
            job.engine.as_ref().context("Missing engine")?,
            &data,
        )?;
        if let (Some(digest), Some(coverage)) =
            (job.template_map_digest(), report.coverage.as_ref())
        {
            use engine::protocol::{TemplateMap, TEMPLATE_MAP};
            let map = TemplateMap::load(&req.input.with_file_name(TEMPLATE_MAP), digest)?;
            coverage.check_bound(&map, &report)?;
        }
        let proof = Confirmation::for_input(
            id,
            job.lifecycle.delivery_generation,
            &job.settings,
            &report,
            consent,
            job.lifecycle.template.clone(),
        )?;
        job.lifecycle.confirmation = Some(proof.clone());
        ensure!(
            job.permits_report(&report)?,
            "Review the current job before exporting"
        );
        job.lifecycle.hold = None;
        job.lifecycle.automatic_retries = 0;
        job.state = JobState::Queued;
        job.updated_at = Utc::now().to_rfc3339();
        job.lifecycle.decisions.push(DecisionRecord {
            at: job.updated_at.clone(),
            decision: Decision::Approve,
            attempt: job.lifecycle.attempt.clone(),
            engine: job.engine.clone(),
            previous_intent: None,
            detail: None,
            confirmation: Some(proof),
        });
        self.put(&mut job)?;
        Ok(job)
    }
}
