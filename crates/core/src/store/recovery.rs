//! Durable recovery notifications and decisions share the job transaction.
use super::*;
use crate::delivery::JobLock;

pub(super) const NOTICES: &str = "CREATE TABLE IF NOT EXISTS job_notices (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT, job_id TEXT UNIQUE NOT NULL, kind TEXT NOT NULL
)";

pub(super) fn notify(conn: &Connection, job: &JobRecord, explicit: Option<&str>) -> Result<()> {
    let kind = explicit.or(match (job.state, job.lifecycle.hold) {
        (JobState::Held, Some(HoldReason::Approval)) => Some("approval"),
        (JobState::Held, Some(HoldReason::Dependency)) => Some("dependency"),
        (JobState::Held, Some(HoldReason::VerifyDelivery)) => Some("verify"),
        _ => None,
    });
    if let Some(kind) = kind {
        conn.execute(
            "INSERT OR REPLACE INTO job_notices(job_id,kind) VALUES(?1,?2)",
            params![job.id, kind],
        )?;
    } else if job.state != JobState::Held {
        conn.execute("DELETE FROM job_notices WHERE job_id=?1 AND kind IN ('approval','dependency','verify')",[&job.id])?;
    }
    Ok(())
}

pub(super) fn legacy(paths: &AppPaths, job: &mut JobRecord) {
    if let Ok(receipt) = OutputReceipt::legacy(paths, job) {
        job.state = JobState::Saved;
        job.lifecycle.hold = None;
        job.page_count = receipt.page_count;
        job.output_files = receipt.files;
        job.engine = receipt.engine;
        job.error = None;
    } else {
        job.state = JobState::Held;
        job.lifecycle.hold = Some(HoldReason::VerifyDelivery);
        job.error = Some("Verify delivery of the interrupted legacy job".into());
    }
}

impl Store {
    pub fn notices(&self) -> Result<RecoverySummary> {
        Ok(self.connection.query_row("SELECT COALESCE(MAX(sequence),0),
            COUNT(*) FILTER (WHERE kind='resumed'), COUNT(*) FILTER (WHERE kind='reconciled'),
            COUNT(*) FILTER (WHERE kind='interrupted'), COUNT(*) FILTER (WHERE kind='approval'),
            COUNT(*) FILTER (WHERE kind='verify'), COUNT(*) FILTER (WHERE kind='dependency') FROM job_notices",
            [],|r|Ok(RecoverySummary{through:r.get(0)?,resumed:r.get(1)?,reconciled:r.get(2)?,
                interrupted:r.get(3)?,approval:r.get(4)?,verify:r.get(5)?,dependency:r.get(6)?}))?)
    }
    pub fn acknowledge_notices(&self, through: u64) -> Result<()> {
        // A banner on one window must not dismiss a newer event in another.
        self.connection
            .execute("DELETE FROM job_notices WHERE sequence<=?1", [through])?;
        Ok(())
    }

    pub fn pause_dependency(
        &self,
        job: &mut JobRecord,
        error: impl std::fmt::Display,
    ) -> Result<()> {
        ensure!(
            matches!(job.state, JobState::Queued | JobState::Processing)
                && job.lifecycle.intent.is_none(),
            "Cannot change a delivery awaiting verification"
        );
        job.state = JobState::Held;
        job.lifecycle.hold = Some(HoldReason::Dependency);
        job.error = Some(format!("{error:#}").chars().take(4096).collect());
        job.updated_at = Utc::now().to_rfc3339();
        self.put(job)
    }

    pub(super) fn reset_retry(&self, job: &mut JobRecord) -> Result<()> {
        if job.requires_design_coverage() || job.is_design_input() {
            ensure!(
                self.selected_engine
                    .as_ref()
                    .is_some_and(|id| if job.is_design_input() {
                        id.supports_design_output()
                    } else {
                        id.supports_bound_output()
                    }),
                "Restore a design-aware engine before retrying this job"
            );
        }
        if job.expects_template_map() || job.template_map_digest().is_some() {
            ensure!(
                self.selected_engine
                    .as_ref()
                    .is_some_and(|engine| engine.supports_field_origins()),
                "Restore an engine with template field support before retrying this job"
            );
            job.verify_template_map(&self.paths)?;
        }
        job.engine = if matches!(job.input, PrintJobInput::RasterPages { .. }) {
            None
        } else {
            self.selected_engine.clone()
        };
        // A manual retry opts into the current host's delivery protections.
        job.reset_protocol();
        job.lifecycle.approval = None;
        job.lifecycle.report = None;
        job.lifecycle.problem = None;
        job.lifecycle.confirmation = None;
        job.lifecycle.warning_key = None;
        job.lifecycle.warnings.clear();
        job.lifecycle.automatic_retries = 0;
        job.lifecycle.attempt = None;
        job.state = JobState::Queued;
        job.updated_at = Utc::now().to_rfc3339();
        job.error = None;
        Ok(())
    }

    pub fn decide(&self, id: &str, revision: u64, decision: Decision) -> Result<JobRecord> {
        let mut job = self.job(id)?;
        ensure!(
            job.lifecycle.revision == revision && job.state == JobState::Held,
            "This job has changed. Refresh its details"
        );
        let at = Utc::now().to_rfc3339();
        let record = DecisionRecord {
            at: at.clone(),
            decision,
            attempt: job.lifecycle.attempt.clone(),
            engine: job.engine.clone(),
            previous_intent: job.lifecycle.intent.clone(),
            detail: job.error.clone(),
            confirmation: None,
        };
        match (job.lifecycle.hold, decision) {
            (Some(HoldReason::Approval), Decision::Approve) => {
                // Earlier decisions cannot authorize v3 integrity findings.
                ensure!(
                    !job.needs_fresh_review(),
                    "Retry with the current engine to review this older job"
                );
                bail!("Use the current report to confirm this job");
            }
            (Some(HoldReason::Approval | HoldReason::Dependency), Decision::Cancel) => {
                ensure!(job.lifecycle.intent.is_none(), "Verify delivery first");
                job.state = JobState::Cancelled;
            }
            (Some(HoldReason::Dependency), Decision::ResumeOriginal) => {
                ensure!(
                    !job.needs_fresh_review(),
                    "Retry with the current engine to review this older job"
                );
                ensure!(
                    !job.requires_diagnostics_v3()
                        || job.engine.as_ref().is_none_or(|e| job.accepts_engine(e)),
                    "Retry with an engine supporting version {} diagnostics",
                    job.report_generation()
                );
                job.verify_input(&self.paths)?;
                job.check_target()?;
                job.lifecycle.automatic_retries = 0;
                job.state = JobState::Queued;
            }
            (Some(HoldReason::Dependency | HoldReason::Approval), Decision::RetryCurrent) => {
                job.verify_input(&self.paths)?;
                job.check_target()?;
                self.reset_retry(&mut job)?;
            }
            (Some(HoldReason::VerifyDelivery), Decision::ConfirmDelivered) => {
                job.state = JobState::Saved;
                if let Some(intent) = &job.lifecycle.intent {
                    job.page_count = intent.page_count;
                }
                // Manual resolution must not invent file paths or a receipt.
            }
            (Some(HoldReason::VerifyDelivery), Decision::Reissue) => {
                ensure!(
                    job.transport_complete,
                    "Incomplete transport cannot be reprinted"
                );
                if job.lifecycle.input_sha256.is_none() && job.lifecycle.version == 0 {
                    job.lifecycle.input_sha256 = Some(job.input_digest(&self.paths)?);
                }
                job.verify_input(&self.paths)?;
                job.check_target()?;
                job.lifecycle.delivery_generation = job
                    .lifecycle
                    .delivery_generation
                    .checked_add(1)
                    .context("Too many reissues")?;
                job.lifecycle.intent = None;
                job.output_files.clear();
                job.page_count = 0;
                self.reset_retry(&mut job)?;
            }
            _ => bail!("This decision does not apply to the current hold"),
        }
        job.lifecycle.decisions.push(record);
        job.lifecycle.hold = None;
        job.error = None;
        job.updated_at = at;
        self.put(&mut job)?;
        Ok(job)
    }

    fn interrupt_reception(&self, job: &mut JobRecord) -> Result<()> {
        job.state = JobState::Failed;
        job.transport_complete = false;
        job.error = Some("Reception interrupted. Resubmit the original print job".into());
        job.updated_at = Utc::now().to_rfc3339();
        self.put_notice(job, Some("interrupted"))
    }

    /// Call under the admission gate after the IPP adapter has exited.
    /// A live RAW transfer can still finish, regardless of its age.
    pub fn interrupt_ipp_receptions(&self) -> Result<()> {
        let receptions = self
            .connection
            .prepare("SELECT body FROM jobs WHERE state='\"receiving\"'")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        for body in receptions {
            let mut job: JobRecord = serde_json::from_str(&body)?;
            if job.source.starts_with("ipp:") {
                self.interrupt_reception(&mut job)?;
            }
        }
        Ok(())
    }

    /// Startup owns admission and can fail unfinished streams. Subsequent
    /// scheduler sweeps must leave newly arriving RAW/IPP streams alone.
    pub fn recover(&self) -> Result<()> {
        self.recover_matching(true)
    }
    pub fn recover_workers(&self) -> Result<()> {
        self.recover_matching(false)
    }
    fn recover_matching(&self, startup: bool) -> Result<()> {
        let query = if startup {
            "SELECT id FROM jobs WHERE state IN ('\"processing\"','\"committing\"','\"receiving\"','\"queued\"')"
        } else {
            "SELECT id FROM jobs WHERE state IN ('\"processing\"','\"committing\"')"
        };
        let ids = self
            .connection
            .prepare(query)?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        for id in ids {
            let mut job = self.job(&id)?;
            if job.state == JobState::Receiving && startup {
                self.interrupt_reception(&mut job)?;
                continue;
            }
            if job.state == JobState::Queued && startup {
                if job.lifecycle.intent.is_some()
                    || job.destination()?.try_exists().unwrap_or(false)
                {
                    job.state = JobState::Held;
                    job.lifecycle.hold = Some(HoldReason::VerifyDelivery);
                    job.error = Some("An output may already exist. Verify the destination".into());
                    self.put(&mut job)?;
                } else {
                    let safe = (|| -> Result<()> {
                        if job.lifecycle.input_sha256.is_none() {
                            ensure!(job.transport_complete, "Incomplete transport");
                            job.lifecycle.input_sha256 = Some(job.input_digest(&self.paths)?);
                        } else {
                            job.verify_input(&self.paths)?;
                        }
                        job.check_target()
                    })();
                    match safe {
                        Ok(()) => self.put_notice(&mut job, Some("resumed"))?,
                        Err(e) if job.lifecycle.input_sha256.is_none() => {
                            // Without a digest, a missing legacy input can
                            // never be verified on a future automatic retry.
                            job.state = JobState::Failed;
                            job.transport_complete = false;
                            job.error = Some(format!("Resubmit the original print job. {e:#}"));
                            job.updated_at = Utc::now().to_rfc3339();
                            self.put_notice(&mut job, Some("interrupted"))?;
                        }
                        Err(e) => self.pause_dependency(&mut job, e)?,
                    }
                }
                continue;
            }
            // The scheduler may have died while its child still held the lock.
            // Leave the job in place and revisit it after the child exits.
            let _guard = match JobLock::try_acquire(&self.paths, &id) {
                Ok(Some(guard)) => guard,
                Ok(None) => continue,
                Err(e)
                    if job.state == JobState::Processing
                        && job.lifecycle.attempt.is_some()
                        && job.lifecycle.intent.is_none() =>
                {
                    self.pause_dependency(&mut job, e)?;
                    continue;
                }
                Err(_) => {
                    job.state = JobState::Held;
                    job.lifecycle.hold = Some(HoldReason::VerifyDelivery);
                    job.error = Some("Cannot verify the previous delivery".into());
                    self.put(&mut job)?;
                    continue;
                }
            };
            job = self.job(&id)?;
            if job.state == JobState::Committing {
                self.reconcile_commit(&mut job)?;
            } else if job.state == JobState::Processing {
                if job.attempt().is_err() || job.lifecycle.intent.is_some() {
                    legacy(&self.paths, &mut job);
                    let notice = if job.state == JobState::Saved {
                        "reconciled"
                    } else {
                        "verify"
                    };
                    self.put_notice(&mut job, Some(notice))?;
                    continue;
                }
                if job.destination()?.try_exists().unwrap_or(false) {
                    job.state = JobState::Held;
                    job.lifecycle.hold = Some(HoldReason::VerifyDelivery);
                    job.error = Some("An output may already exist. Verify the destination".into());
                    self.put(&mut job)?;
                    continue;
                }
                if let Err(error) = job
                    .verify_input(&self.paths)
                    .and_then(|_| job.check_target())
                {
                    self.pause_dependency(&mut job, error)?;
                    continue;
                }
                let _ = job.discard_staged();
                if job.lifecycle.automatic_retries >= 1 {
                    self.pause_dependency(
                        &mut job,
                        "Rendering was interrupted again. Review the job before retrying",
                    )?;
                    continue;
                }
                job.state = JobState::Queued;
                job.lifecycle.automatic_retries += 1;
                job.updated_at = Utc::now().to_rfc3339();
                job.error = None;
                self.put_notice(&mut job, Some("resumed"))?;
            }
        }
        Ok(())
    }
}
