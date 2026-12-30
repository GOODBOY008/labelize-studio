use crate::{paths::private_dir, *};
use anyhow::{bail, ensure, Context, Result};
use chrono::Utc;
use fs2::FileExt;
use rusqlite::{params, Connection, OptionalExtension};
use std::{fs, path::Path, time::Duration};

mod recovery;
mod reports;
// Older hosts cannot interpret quality-bound approvals or write v5 receipts.
// A pre-coverage daemon must not reopen a queue containing design jobs
// and render them through an older, unverified delivery path.
const SCHEMA: u32 = 6;

pub struct Store {
    selected_engine: Option<crate::engine::protocol::Identity>,
    connection: Connection,
    pub paths: AppPaths,
}

/// Held by the sole background scheduler. Migration takes the same lock, so
/// an older process cannot continue to write through a pre-migration connection.
pub struct DataOwner {
    lock: fs::File,
    root: std::path::PathBuf,
}

impl Drop for DataOwner {
    fn drop(&mut self) {
        // Do not wait for an unrelated, concurrently spawning child to
        // close its inherited descriptor before the next owner can start.
        let _ = FileExt::unlock(&self.lock);
    }
}

impl DataOwner {
    pub fn acquire(paths: &AppPaths) -> Result<Self> {
        Self::try_acquire(paths)?.context("Another background instance owns the data directory")
    }

    pub(crate) fn try_acquire(paths: &AppPaths) -> Result<Option<Self>> {
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(paths.root.join("daemon.lock"))?;
        match lock.try_lock_exclusive() {
            Ok(()) => Ok(Some(Self {
                lock,
                root: paths.root.clone(),
            })),
            Err(e) if e.raw_os_error() == fs2::lock_contended_error().raw_os_error() => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
}

fn migrate(connection: &mut Connection, paths: &AppPaths, version: u32) -> Result<()> {
    let mut workers = Vec::new();
    let _maintenance;
    if matches!(version, 1..=5) {
        _maintenance = engine::installation_lock(paths)?;
        maintenance::require_ready(paths)?;
        let pages: u64 = connection.pragma_query_value(None, "page_count", |r| r.get(0))?;
        let size: u64 = connection.pragma_query_value(None, "page_size", |r| r.get(0))?;
        ensure!(
            fs2::available_space(&paths.root)? >= pages.saturating_mul(size).saturating_mul(2),
            "Insufficient disk space for the database backup and upgrade"
        );
        // A worker can outlive a crashed scheduler. Hold its lock until
        // the new user_version is visible to any late-starting child.
        let mut active = connection
            .prepare("SELECT id FROM jobs WHERE state IN ('\"processing\"','\"committing\"')")?;
        for row in active.query_map([], |row| row.get::<_, String>(0))? {
            let dir = paths.job_dir(&row?)?;
            if dir.try_exists()? {
                let file = fs::OpenOptions::new()
                    .create(true)
                    .read(true)
                    .write(true)
                    .truncate(false)
                    .open(dir.join("render.lock"))?;
                file.try_lock_exclusive()
                    .context("A previous render worker is still running")?;
                workers.push(file);
            }
        }
        drop(active);
        // VACUUM INTO includes committed WAL frames. Never replace an earlier
        // backup after a failed upgrade or copy a live database file by itself.
        let backup = paths.root.join(format!(
            "printer-v{version}-{}.sqlite3",
            uuid::Uuid::new_v4()
        ));
        connection.execute(
            "VACUUM INTO ?1",
            [backup.to_str().context("Invalid backup path")?],
        )?;
        crate::paths::private_file(&backup)?;
        fs::OpenOptions::new()
            .write(true)
            .open(&backup)?
            .sync_all()?;
        crate::paths::sync_parent(&backup)?;
        let check =
            Connection::open_with_flags(&backup, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let integrity: String = check.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
        ensure!(integrity == "ok", "Database backup verification failed");
    }
    let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let actual: u32 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if actual == SCHEMA {
        return Ok(());
    }
    ensure!(
        actual == version,
        "Unexpected database schema during upgrade"
    );
    tx.execute_batch(recovery::NOTICES)?;
    if version == 0 {
        tx.execute_batch("CREATE TABLE settings (id INTEGER PRIMARY KEY CHECK(id=1), body TEXT NOT NULL);
            CREATE TABLE jobs (id TEXT PRIMARY KEY, state TEXT NOT NULL, created TEXT NOT NULL, body TEXT NOT NULL, revision INTEGER NOT NULL);
            CREATE INDEX jobs_state ON jobs(state,created);")?;
    } else if version == 1 {
        tx.execute_batch("ALTER TABLE jobs ADD COLUMN revision INTEGER NOT NULL DEFAULT 1;")?;
        let mut query = tx.prepare("SELECT id,state,body FROM jobs")?;
        let rows = query.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (id, state, body) = row?;
            let mut job: JobRecord =
                serde_json::from_str(&body).context("Cannot migrate job record")?;
            ensure!(
                id == job.id && serde_json::to_string(&job.state)? == state,
                "Job index differs from job data"
            );
            uuid::Uuid::parse_str(&id)?;
            job.input.validate_paths()?;
            job.lifecycle.revision = 1;
            if job.state == JobState::Processing {
                // A v1 worker could have published output without leaving a
                // database receipt. Never infer non-delivery from a missing file.
                recovery::legacy(paths, &mut job);
                recovery::notify(
                    &tx,
                    &job,
                    Some(if job.state == JobState::Saved {
                        "reconciled"
                    } else {
                        "verify"
                    }),
                )?;
            }
            tx.execute(
                "UPDATE jobs SET body=?1,state=?2 WHERE id=?3",
                params![
                    serde_json::to_string(&job)?,
                    serde_json::to_string(&job.state)?,
                    id
                ],
            )?;
        }
        if let Some(body) = tx
            .query_row("SELECT body FROM settings WHERE id=1", [], |r| {
                r.get::<_, String>(0)
            })
            .optional()?
        {
            serde_json::from_str::<Settings>(&body).context("Cannot migrate settings")?;
        }
    }
    // v2 through v5 already have revisions and delivery evidence. Validate it without
    // rewriting any settings, decisions, job bodies or receipt bindings.
    if matches!(version, 2..=5) {
        let mut q = tx.prepare("SELECT id,state,revision,body FROM jobs")?;
        let mut rows = q.query([])?;
        while let Some(row) = rows.next()? {
            let job: JobRecord = serde_json::from_str(&row.get::<_, String>(3)?)
                .context("Cannot migrate job record")?;
            uuid::Uuid::parse_str(&job.id)?;
            job.input.validate_paths()?;
            ensure!(
                job.id == row.get::<_, String>(0)?
                    && serde_json::to_string(&job.state)? == row.get::<_, String>(1)?
                    && job.lifecycle.revision == row.get::<_, u64>(2)?,
                "Inconsistent job during upgrade"
            );
        }
        if let Some(body) = tx
            .query_row("SELECT body FROM settings WHERE id=1", [], |r| {
                r.get::<_, String>(0)
            })
            .optional()?
        {
            serde_json::from_str::<Settings>(&body).context("Cannot migrate settings")?;
        }
    }
    tx.execute_batch(reports::SCHEMA_SQL)?;
    tx.pragma_update(None, "user_version", SCHEMA)?;
    tx.commit()?;
    Ok(())
}

impl Store {
    pub fn open(paths: AppPaths) -> Result<Self> {
        Self::open_with_owner(paths, None)
    }
    pub fn open_owned(paths: AppPaths, owner: &DataOwner) -> Result<Self> {
        ensure!(paths.root == owner.root, "Mismatched database owner");
        Self::open_with_owner(paths, Some(owner))
    }
    fn open_with_owner(paths: AppPaths, owner: Option<&DataOwner>) -> Result<Self> {
        let mut connection = Connection::open(paths.database())?;
        connection.busy_timeout(Duration::from_secs(10))?;
        let version: u32 = connection.pragma_query_value(None, "user_version", |r| r.get(0))?;
        ensure!(
            version <= SCHEMA,
            "Database was created by a newer application version"
        );
        let _ownership = if matches!(version, 1..=5) && owner.is_none() {
            Some(DataOwner::acquire(&paths)?)
        } else {
            None
        };
        connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")?;
        if version != SCHEMA {
            migrate(&mut connection, &paths, version)?;
        }
        connection.execute_batch(recovery::NOTICES)?;
        Ok(Self {
            connection,
            paths,
            selected_engine: None,
        })
    }

    /// Admission can use the already-probed identity even while a new engine
    /// waits for existing leases. It never waits behind a long-running render.
    pub fn with_engine(mut self, identity: Option<crate::engine::protocol::Identity>) -> Self {
        self.selected_engine = identity;
        self
    }

    pub fn settings(&self) -> Result<Settings> {
        let value: Option<String> = self
            .connection
            .query_row("SELECT body FROM settings WHERE id=1", [], |r| r.get(0))
            .optional()?;
        value
            .map(|v| serde_json::from_str(&v).map_err(Into::into))
            .unwrap_or_else(|| Ok(Settings::default()))
    }
    pub fn save_settings(&self, settings: &Settings) -> Result<()> {
        settings.validate_for(None)?;
        self.connection.execute("INSERT INTO settings(id,body) VALUES(1,?1) ON CONFLICT(id) DO UPDATE SET body=excluded.body",
            [serde_json::to_string(settings)?])?;
        Ok(())
    }
    /// A stale worker, retry or confirmation may not overwrite a newer
    /// decision. Persist the indexed state and the record in a single write.
    pub fn put(&self, job: &mut JobRecord) -> Result<()> {
        self.put_notice(job, None)
    }
    pub(crate) fn put_notice(&self, job: &mut JobRecord, notice: Option<&str>) -> Result<()> {
        self.write_job(job, notice, None)
    }
    fn write_job(
        &self,
        job: &mut JobRecord,
        notice: Option<&str>,
        report: Option<&engine::protocol::JobReportV2>,
    ) -> Result<()> {
        if job.state == JobState::Queued && job.transport_complete {
            job.lifecycle
                .target
                .get_or_insert_with(|| delivery::Target::capture(&job.settings.output_dir));
            if job.engine.as_ref().is_some_and(|e| e.supports_jobs())
                && !matches!(
                    job.input,
                    PrintJobInput::LabelFile {
                        language: document::DocumentKind::Design,
                        ..
                    }
                )
            {
                job.settings
                    .job_policy
                    .clock_unix_ms
                    .get_or_insert_with(|| Utc::now().timestamp_millis());
            }
        }
        if job.state == JobState::Queued
            && job.transport_complete
            && job.lifecycle.input_sha256.is_none()
        {
            job.lifecycle.input_sha256 = Some(job.input_digest(&self.paths)?);
        }
        let expected = job.lifecycle.revision;
        job.lifecycle.revision = expected.checked_add(1).context("Job revision exhausted")?;
        let write = (|| -> Result<()> {
            let tx = self.connection.unchecked_transaction()?;
            let state = serde_json::to_string(&job.state)?;
            let body = serde_json::to_string(job)?;
            if expected == 0 {
                tx.execute(
                    "INSERT INTO jobs(id,state,created,body,revision) VALUES(?1,?2,?3,?4,1)",
                    params![job.id, state, job.created_at, body],
                )?;
            } else {
                let changed = tx.execute(
                    "UPDATE jobs SET state=?1,body=?2,revision=revision+1 WHERE id=?3 AND revision=?4",
                    params![state, body, job.id, expected],
                )?;
                ensure!(changed == 1, "Job changed while handling this request");
            }
            if let Some(report) = report {
                reports::insert(&tx, job, report)?;
            }
            recovery::notify(&tx, job, notice)?;
            tx.commit()?;
            Ok(())
        })();
        if write.is_err() {
            job.lifecycle.revision = expected;
        }
        write
    }
    pub(crate) fn known_job(&self, id: &str) -> Result<Option<JobRecord>> {
        let body: Option<String> = self
            .connection
            .query_row("SELECT body FROM jobs WHERE id=?1", [id], |r| r.get(0))
            .optional()?;
        body.map(|s| serde_json::from_str(&s).map_err(Into::into))
            .transpose()
    }
    pub fn job(&self, id: &str) -> Result<JobRecord> {
        self.known_job(id)?.context("Print job not found")
    }
    pub fn jobs(&self, limit: usize) -> Result<Vec<JobRecord>> {
        let mut stmt = self
            .connection
            .prepare("SELECT body FROM jobs ORDER BY created DESC LIMIT ?1")?;
        let rows = stmt.query_map([limit as i64], |r| r.get::<_, String>(0))?;
        rows.map(|r| Ok(serde_json::from_str(&r?)?)).collect()
    }
    /// Page in the database, before the recent-jobs limit. Never truncate a
    /// warning list. Cut the page short at a record boundary for bounded IPC.
    pub fn list_jobs(&self, filter: JobFilter, offset: usize) -> Result<JobList> {
        let condition = match filter {
            JobFilter::All => "1",
            JobFilter::Active => {
                "state IN ('\"receiving\"','\"queued\"','\"processing\"','\"committing\"')"
            }
            JobFilter::Failed => "state='\"failed\"'",
            JobFilter::Saved => "state='\"saved\"'",
            JobFilter::Held => "state='\"held\"'",
        };
        let tx = self.connection.unchecked_transaction()?;
        let total: usize = tx.query_row(
            &format!("SELECT COUNT(*) FROM jobs WHERE {condition}"),
            [],
            |r| r.get(0),
        )?;
        let held = tx.query_row(
            "SELECT COUNT(*) FROM jobs WHERE state='\"held\"'",
            [],
            |r| r.get(0),
        )?;
        let offset = offset.min(total.saturating_sub(1));
        let mut query=tx.prepare(&format!("SELECT body FROM jobs WHERE {condition} ORDER BY created DESC,id DESC LIMIT 100 OFFSET ?1"))?;
        let mut bytes = 0;
        let mut jobs = Vec::new();
        for record in query.query_map([offset], |r| r.get::<_, String>(0))? {
            let body = record?;
            bytes += body.len();
            if !jobs.is_empty() && bytes > 3 * 1024 * 1024 {
                break;
            }
            jobs.push(serde_json::from_str(&body)?);
        }
        Ok(JobList {
            total,
            held,
            offset,
            jobs,
        })
    }

    pub fn hold_review(&self, job: &mut JobRecord, review: &approval::Review) -> Result<()> {
        ensure!(
            job.state == JobState::Processing
                && job.transport_complete
                && !review.notices.is_empty(),
            "Only complete jobs with warnings can be reviewed"
        );
        job.state = JobState::Held;
        job.lifecycle.hold = Some(HoldReason::Approval);
        job.lifecycle.warning_key = Some(review.key.clone());
        job.lifecycle.warnings = review.notices.clone();
        job.lifecycle.approval = None;
        job.error = None;
        job.updated_at = Utc::now().to_rfc3339();
        self.put(job)
    }

    pub fn queued(&self) -> Result<Option<JobRecord>> {
        let body: Option<String> = self
            .connection
            .query_row(
                "SELECT body FROM jobs WHERE state='\"queued\"' ORDER BY created LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        body.map(|s| serde_json::from_str(&s).map_err(Into::into))
            .transpose()
    }
    pub fn has_active_jobs(&self) -> Result<bool> {
        Ok(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM jobs WHERE state IN ('\"receiving\"','\"queued\"','\"processing\"','\"committing\"'))",
            [], |r| r.get(0),
        )?)
    }
    pub fn create(
        &self,
        title: &str,
        source: &str,
        input: PrintJobInput,
        state: JobState,
    ) -> Result<JobRecord> {
        let mut job = self.new_record(
            uuid::Uuid::new_v4().to_string(),
            title,
            source,
            input,
            state,
        )?;
        self.put(&mut job)?;
        Ok(job)
    }
    fn new_record(
        &self,
        id: String,
        title: &str,
        source: &str,
        input: PrintJobInput,
        state: JobState,
    ) -> Result<JobRecord> {
        let now = Utc::now().to_rfc3339();
        let dir = self.paths.job_dir(&id)?;
        private_dir(&dir)?;
        crate::paths::sync_parent(&dir)?;
        let settings = self.settings()?;
        settings.validate_for(None)?;
        let mut job = JobRecord {
            lifecycle: Lifecycle::default(),
            engine: if matches!(input, PrintJobInput::RasterPages { .. }) {
                None
            } else {
                self.selected_engine.clone()
            },
            id,
            title: title.chars().take(200).collect(),
            source: source.into(),
            created_at: now.clone(),
            updated_at: now,
            state,
            input,
            settings,
            transport_complete: false,
            page_count: 0,
            output_files: Vec::new(),
            error: None,
            attempts: 0,
        };
        job.reset_protocol();
        Ok(job)
    }
    pub fn transition(
        &self,
        id: &str,
        state: JobState,
        error: Option<String>,
    ) -> Result<JobRecord> {
        let mut job = self.job(id)?;
        ensure!(
            !matches!(
                job.state,
                JobState::Saved | JobState::Cancelled | JobState::Held | JobState::Committing
            ) && !matches!(
                state,
                JobState::Saved | JobState::Committing | JobState::Held | JobState::Cancelled
            ),
            "This state requires a verified decision or receipt"
        );
        if state == JobState::Processing {
            self.claim(&mut job)?;
            return Ok(job);
        }
        if job.state == JobState::Failed && state == JobState::Queued {
            job.reset_protocol();
            job.lifecycle.approval = None;
            job.lifecycle.confirmation = None;
            job.lifecycle.report = None;
            job.lifecycle.problem = None;
            job.lifecycle.warning_key = None;
            job.lifecycle.warnings.clear();
            // A user retry selects the current engine; crash recovery retains its pin.
            job.engine = None;
        }
        job.state = state;
        job.error = error;
        job.updated_at = Utc::now().to_rfc3339();
        self.put(&mut job)?;
        Ok(job)
    }
    pub fn import_zpl(&self, path: &Path, title: &str, source: &str) -> Result<JobRecord> {
        let meta = fs::metadata(path).context("Cannot read ZPL input")?;
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_INPUT_BYTES {
            bail!("ZPL input must be 1 byte to 64 MiB");
        }
        let mut job = self.create(
            title,
            source,
            PrintJobInput::Zpl {
                file: "input.zpl".into(),
            },
            JobState::Receiving,
        )?;
        let result = (|| -> Result<()> {
            let dest = self.paths.job_dir(&job.id)?.join("input.zpl");
            copy_bounded(path, &dest, MAX_INPUT_BYTES)?;
            job.state = JobState::Queued;
            job.transport_complete = true;
            self.put(&mut job)
        })();
        if let Err(e) = result {
            self.transition(
                &job.id,
                JobState::Failed,
                Some(format!("Input import failed: {e:#}")),
            )?;
            return Err(e);
        }
        Ok(job)
    }
    /// Snapshot document options per job without changing the queue settings.
    pub fn import_document(
        &self,
        path: &Path,
        title: &str,
        language: crate::document::DocumentKind,
        settings: Settings,
    ) -> Result<JobRecord> {
        self.import_document_with_engine(path, title, language, settings, None)
    }
    pub fn import_document_with_engine(
        &self,
        path: &Path,
        title: &str,
        language: crate::document::DocumentKind,
        settings: Settings,
        engine: Option<crate::engine::protocol::Identity>,
    ) -> Result<JobRecord> {
        if let Some(engine) = &engine {
            engine.validate()?;
        }
        settings.validate_for(Some(language))?;
        let metadata = fs::metadata(path).context("Cannot read label input")?;
        anyhow::ensure!(
            metadata.is_file() && metadata.len() > 0 && metadata.len() <= MAX_INPUT_BYTES,
            "Label input must be a regular file of 1 byte to 64 MiB"
        );
        let mut job = self.create(
            title,
            "document",
            PrintJobInput::LabelFile {
                file: "input.label".into(),
                language,
            },
            JobState::Receiving,
        )?;
        job.settings = settings;
        job.engine = engine.or(job.engine);
        let result = (|| -> Result<()> {
            copy_bounded(
                path,
                &self.paths.job_dir(&job.id)?.join("input.label"),
                MAX_INPUT_BYTES,
            )?;
            anyhow::ensure!(
                fs::metadata(self.paths.job_dir(&job.id)?.join("input.label"))?.len() > 0,
                "Empty document"
            );
            job.transport_complete = true;
            job.state = JobState::Queued;
            self.put(&mut job)
        })();
        if let Err(error) = result {
            self.transition(
                &job.id,
                JobState::Failed,
                Some(format!("Document import failed: {error:#}")),
            )?;
            return Err(error);
        }
        Ok(job)
    }
    pub fn accept_v5(&self, submission: &DocumentSubmission) -> Result<JobRecord> {
        let direct = submission.language == document::DocumentKind::Design;
        ensure!(
            if direct {
                submission.engine.supports_design_output() && submission.bound_design.is_none()
            } else {
                submission.engine.supports_bound_output()
                    && submission
                        .bound_design
                        .as_ref()
                        .is_some_and(|b| b.map_sha256.is_some())
            } && submission
                .confirmation
                .as_ref()
                .is_none_or(|p| p.policy_version == 5 && p.template == submission.bound_design),
            "This export requires the matching design, binding and coverage-aware engine"
        );
        self.accept_submission(submission, submission.confirmation.is_some())
    }
    pub fn accept_document(&self, submission: &DocumentSubmission) -> Result<JobRecord> {
        ensure!(
            submission.bound_design.is_none(),
            "This bound design requires a checked admission"
        );
        self.accept_submission(submission, false)
    }
    pub fn accept_v3(&self, submission: &DocumentSubmission) -> Result<JobRecord> {
        // Only acknowledge an existing admission. A previous host cannot
        // grant a fresh export using an older review.
        ensure!(
            submission
                .confirmation
                .as_ref()
                .is_some_and(|proof| proof.policy_version == 3)
                && self.known_job(&submission.id)?.is_some(),
            "Review this job with the current Studio version"
        );
        self.accept_submission(submission, true)
    }
    pub fn accept_v4(&self, submission: &DocumentSubmission) -> Result<JobRecord> {
        ensure!(
            submission.bound_design.is_none()
                && submission
                    .confirmation
                    .as_ref()
                    .is_some_and(|proof| proof.policy_version == 4),
            "Review this job with version 4 diagnostics"
        );
        self.accept_submission(submission, true)
    }
    fn accept_submission(
        &self,
        submission: &DocumentSubmission,
        reviewed: bool,
    ) -> Result<JobRecord> {
        ensure!(
            reviewed == submission.confirmation.is_some(),
            "Wrong submission protocol"
        );
        let id = &submission.id;
        let input = submission.input_path(&self.paths)?;
        let fingerprint = submission.fingerprint()?;
        let existing = || -> Result<Option<JobRecord>> {
            let Some(job) = self.known_job(id)? else {
                return Ok(None);
            };
            ensure!(
                job.lifecycle.request_fingerprint.as_ref() == Some(&fingerprint),
                "Request ID reused with different content or settings"
            );
            Ok(Some(job))
        };
        if let Some(job) = existing()? {
            return Ok(job);
        }
        submission.engine.validate()?;
        ensure!(
            submission.approval.is_none(),
            "Legacy approval cannot authorize a new export. Review this job again"
        );
        if reviewed {
            ensure!(
                submission.engine.supports_diagnostics_v4()
                    && submission.settings.job_policy.clock_unix_ms.is_some()
                    && submission.approval.is_none()
                    && (submission.language != document::DocumentKind::Design
                        || submission.engine.supports_design_output()),
                "This export requires a compatible diagnostics engine"
            );
        }
        submission
            .settings
            .validate_for(Some(submission.language))?;
        ensure!(
            fs::symlink_metadata(&input)?.is_file(),
            "Invalid submission input"
        );
        let mut job = self.new_record(
            id.clone(),
            &submission.title,
            "document",
            PrintJobInput::LabelFile {
                file: "input.label".into(),
                language: submission.language,
            },
            JobState::Receiving,
        )?;
        job.settings = submission.settings.clone();
        job.engine = Some(submission.engine.clone());
        job.lifecycle.request_fingerprint = Some(fingerprint.clone());
        job.lifecycle.approval = submission.approval.clone();
        if let Some(binding) = &submission.bound_design {
            job.lifecycle.version = 7;
            job.lifecycle.template = Some(binding.clone());
        }
        if let Some(proof) = &submission.confirmation {
            job.lifecycle.input_sha256 = Some(submission.input_sha256.clone());
            job.lifecycle.template = proof.template.clone();
            job.reset_protocol();
            proof.verify(&job)?;
            job.lifecycle.confirmation = Some(proof.clone());
            if proof.consent != approval::Consent::NoWarnings {
                job.lifecycle.decisions.push(DecisionRecord {
                    at: job.created_at.clone(),
                    decision: Decision::Approve,
                    attempt: None,
                    engine: job.engine.clone(),
                    previous_intent: None,
                    detail: None,
                    confirmation: Some(proof.clone()),
                });
            }
        }
        if let Err(error) = self.put(&mut job) {
            if let Some(known) = existing()? {
                return Ok(known);
            }
            return Err(error);
        }
        let result = (|| -> Result<()> {
            let dest = self.paths.job_dir(id)?.join("input.label");
            copy_bounded(&input, &dest, MAX_INPUT_BYTES)?;
            let digest = crate::engine::hash(&dest)?;
            ensure!(
                digest == submission.input_sha256,
                "Document changed during submission"
            );
            job.lifecycle.input_sha256 = Some(digest);
            if let Some(map) = job.template_map_digest() {
                use crate::engine::protocol::{TemplateMap, TEMPLATE_MAP};
                TemplateMap::copy_checked(
                    &input.with_file_name(TEMPLATE_MAP),
                    &dest.with_file_name(TEMPLATE_MAP),
                    map,
                )?;
                job.verify_template_map(&self.paths)?;
            }
            job.transport_complete = true;
            job.state = JobState::Queued;
            self.put(&mut job)
        })();
        if let Err(error) = result {
            self.transition(
                id,
                JobState::Failed,
                Some(format!("Document import failed: {error:#}")),
            )?;
            return Err(error);
        }
        Ok(job)
    }
    pub fn import_raster(&self, manifest_path: &Path) -> Result<JobRecord> {
        let data = fs::read(manifest_path)?;
        if data.len() > 1024 * 1024 {
            bail!("Raster manifest is too large");
        }
        let mut manifest: RasterManifest = serde_json::from_slice(&data)?;
        if (manifest.pages.is_empty() && manifest.error.is_none())
            || manifest.pages.len() > MAX_PAGES
        {
            bail!("Raster job must contain 1 to 1000 pages");
        }
        let parent = fs::canonicalize(
            manifest_path
                .parent()
                .context("Invalid manifest location")?,
        )?;
        // Only the local adapter's private incoming directory may supply raster paths.
        let incoming = fs::canonicalize(self.paths.root.join("incoming"))?;
        if !parent.starts_with(&incoming) {
            bail!("Raster manifest must be inside the private incoming directory");
        }
        let source = format!("ipp:{}", manifest.source_job_id);
        let mut job = if let Some(id) = &manifest.job_id {
            let job = self.job(id)?;
            anyhow::ensure!(
                job.source == source,
                "Raster receipt belongs to another task"
            );
            if job.state != JobState::Receiving {
                return Ok(job);
            }
            job
        } else {
            self.create(
                &manifest.title,
                &source,
                PrintJobInput::RasterPages { pages: Vec::new() },
                JobState::Receiving,
            )?
        };
        if let Some(error) = manifest.error {
            return self.transition(
                &job.id,
                JobState::Failed,
                Some(format!("{error}; retained input: {}", parent.display())),
            );
        }
        let result = (|| -> Result<()> {
            let mut total = 0u64;
            for (i, page) in manifest.pages.iter_mut().enumerate() {
                validate_media(page.width_mm, page.height_mm)?;
                if !page.dpi_x.is_finite()
                    || !page.dpi_y.is_finite()
                    || page.dpi_x <= 0.0
                    || page.dpi_y <= 0.0
                {
                    bail!("Invalid raster resolution");
                }
                let src = fs::canonicalize(parent.join(&page.file))?;
                if !src.starts_with(&parent) {
                    bail!("Raster page escapes the job directory");
                }
                total = total
                    .checked_add(fs::metadata(&src)?.len())
                    .context("Raster input size overflow")?;
                if total > MAX_INPUT_BYTES {
                    bail!("Raster job exceeds 64 MiB");
                }
                let local = format!("page-{:04}.pgm", i + 1);
                copy_bounded(
                    &src,
                    &self.paths.job_dir(&job.id)?.join(&local),
                    MAX_INPUT_BYTES,
                )?;
                page.file = local.into();
            }
            job.input = PrintJobInput::RasterPages {
                pages: manifest.pages,
            };
            job.state = JobState::Queued;
            job.transport_complete = true;
            self.put(&mut job)
        })();
        if let Err(e) = result {
            self.transition(
                &job.id,
                JobState::Failed,
                Some(format!("Raster import failed: {e:#}")),
            )?;
            return Err(e);
        }
        Ok(job)
    }
    pub fn retry(&self, id: &str) -> Result<JobRecord> {
        let job = self.job(id)?;
        if job.state != JobState::Failed || job.lifecycle.intent.is_some() {
            bail!("Only failed jobs can be retried");
        }
        if !job.transport_complete {
            bail!("Incomplete transport: resubmit the original print job");
        }
        let mut job = job;
        self.reset_retry(&mut job)?;
        self.put(&mut job)?;
        Ok(job)
    }
}

fn copy_bounded(src: &Path, dest: &Path, maximum: u64) -> Result<()> {
    use std::io::{Read, Write};
    let mut input = fs::File::open(src)?.take(maximum + 1);
    let tmp = dest.with_extension("receiving");
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)?;
    let copied = std::io::copy(&mut input, &mut output)?;
    anyhow::ensure!(
        copied > 0 && copied <= maximum,
        "Input exceeds size limit or is empty"
    );
    output.flush()?;
    output.sync_all()?;
    drop(output);
    fs::rename(tmp, dest)?;
    crate::paths::sync_parent(dest)?;
    Ok(())
}
