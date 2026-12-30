//! The renderer can prepare an attempt, but only the scheduler can publish it.
//! Evidence is kept both with the output and in the private spool.
#[cfg(feature = "render")]
mod legacy;
mod publish;
use crate::{
    engine, paths::sync_parent, AppPaths, CommitIntent, HoldReason, JobRecord, JobState,
    OutputFormat, OutputReceipt, PrintJobInput, Store, MAX_INPUT_BYTES, MAX_PAGES,
};
#[cfg(feature = "render")]
use crate::{paths::atomic_write, FileProof};
use anyhow::{ensure, Context, Result};
use chrono::Utc;
use fs2::FileExt;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

pub const RECEIPT: &str = ".labelize-job.json";
const MAX_RECEIPT: u64 = 8 * 1024 * 1024;

/// A missing previously available output directory can mean that a removable
/// volume was detached. Never recreate it on the volume underneath.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Target {
    existing: bool,
    device: Option<u64>,
}
impl Target {
    pub fn capture(dir: &Path) -> Self {
        let existing = dir.is_dir();
        #[cfg(unix)]
        let device = {
            use std::os::unix::fs::MetadataExt;
            dir.ancestors()
                .find_map(|p| std::fs::metadata(p).ok().map(|m| m.dev()))
        };
        #[cfg(windows)]
        let device = dir
            .ancestors()
            .find(|p| p.exists())
            .and_then(windows_volume);
        #[cfg(not(any(windows, unix)))]
        let device = None;
        Self { existing, device }
    }
    pub fn check(&self, dir: &Path) -> Result<()> {
        let now = Self::capture(dir);
        ensure!(
            !self.existing || now.existing,
            "The saved output folder is unavailable"
        );
        ensure!(
            self.device.is_none() || self.device == now.device,
            "The output volume changed"
        );
        Ok(())
    }
}

#[cfg(windows)]
fn windows_volume(path: &Path) -> Option<u64> {
    use std::{
        os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
        ptr::null_mut,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        GetVolumeInformationByHandleW, FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES,
    };
    let handle = fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .ok()?;
    let mut serial = 0;
    // SAFETY: The directory handle remains open, the serial output is writable
    // and all other, optional volume information is omitted.
    let ok = unsafe {
        GetVolumeInformationByHandleW(
            handle.as_raw_handle(),
            null_mut(),
            0,
            &mut serial,
            null_mut(),
            null_mut(),
            null_mut(),
            0,
        )
    };
    (ok != 0).then_some(u64::from(serial))
}

fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn regular(path: &Path) -> Result<u64> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file() && metadata.len() > 0,
        "Expected a nonempty regular job file"
    );
    Ok(metadata.len())
}

impl JobRecord {
    pub fn check_target(&self) -> Result<()> {
        if let Some(target) = &self.lifecycle.target {
            target.check(&self.settings.output_dir)?;
        }
        Ok(())
    }

    pub fn discard_staged(&self) -> Result<()> {
        // Only a matched receipt proves that all files are ours. An
        // incomplete folder without proof is left for manual inspection.
        let dir = self.staging()?;
        if dir.try_exists()? {
            let (receipt, _) = read_receipt(&dir.join(RECEIPT))?;
            receipt.validate_identity(self)?;
            receipt.verify_contents(&dir)?;
            for item in receipt.manifest {
                fs::remove_file(dir.join(item.name))?;
            }
            fs::remove_file(dir.join(RECEIPT))?;
            fs::remove_dir(dir)?;
        }
        Ok(())
    }

    pub fn input_digest(&self, paths: &AppPaths) -> Result<String> {
        self.input.validate_paths()?;
        let dir = paths.job_dir(&self.id)?;
        let mut total = 0_u64;
        let mut hash = |name: &Path| -> Result<String> {
            let file = dir.join(name);
            total = total
                .checked_add(regular(&file)?)
                .context("Input size overflow")?;
            ensure!(total <= MAX_INPUT_BYTES, "Input exceeds 64 MiB");
            engine::hash(&file)
        };
        match &self.input {
            PrintJobInput::LabelFile { file, .. } | PrintJobInput::Zpl { file } => hash(file),
            PrintJobInput::RasterPages { pages } => {
                ensure!(
                    (1..=MAX_PAGES).contains(&pages.len()),
                    "Invalid raster page count"
                );
                let contents = pages
                    .iter()
                    .map(|p| hash(&p.file))
                    .collect::<Result<Vec<_>>>()?;
                Ok(digest(&serde_json::to_vec(&(pages, contents))?))
            }
        }
    }

    pub fn verify_input(&self, paths: &AppPaths) -> Result<()> {
        ensure!(self.transport_complete, "Incomplete input");
        let expected = self
            .lifecycle
            .input_sha256
            .as_deref()
            .context("Missing input digest")?;
        ensure!(
            self.input_digest(paths)? == expected,
            "Input changed after acceptance"
        );
        self.verify_template_map(paths)
    }

    /// A mapped job cannot become an ordinary printer file when an interrupted
    /// update loses its metadata. Delivery receipts use the original snapshot.
    pub(crate) fn verify_template_map(&self, paths: &AppPaths) -> Result<()> {
        use crate::engine::protocol::{TemplateMap, TEMPLATE_MAP};
        let Some(digest) = self.template_map_digest() else {
            ensure!(
                !self.expects_template_map()
                    && !paths
                        .job_dir(&self.id)?
                        .join(crate::engine::protocol::SYMBOL_MASKS)
                        .try_exists()?,
                "This job is missing its template evidence"
            );
            return Ok(());
        };
        let binding = self
            .lifecycle
            .template
            .as_ref()
            .context("Missing template binding")?;
        let (file, kind) = self.label_input(paths)?.context("Missing template input")?;
        let map = TemplateMap::load(&paths.job_dir(&self.id)?.join(TEMPLATE_MAP), digest)?;
        ensure!(
            self.expects_template_map()
                && map.version != crate::engine::protocol::FIXED_MAP_VERSION
                && self.requires_design_coverage() == map.symbols.is_some()
                && self
                    .engine
                    .as_ref()
                    .is_some_and(|id| id.supports_field_origins())
                && map.dpmm == self.settings.dpmm
                && map.kind == kind
                && fs::metadata(&file)?.len() == map.input_len as u64
                && Some(&map.input_sha256) == self.lifecycle.input_sha256.as_ref()
                && map.source_sha256 == binding.source_sha256
                && map.values_sha256 == binding.values_sha256,
            "Template evidence no longer matches the job"
        );
        if let Some(symbols) = map.symbols {
            symbols.read_masks(&file)?;
        }
        Ok(())
    }

    pub fn attempt(&self) -> Result<&str> {
        let token = self
            .lifecycle
            .attempt
            .as_deref()
            .context("Missing attempt identifier")?;
        ensure!(
            uuid::Uuid::parse_str(token)?.to_string() == token,
            "Invalid attempt identifier"
        );
        Ok(token)
    }

    pub fn output_base(&self) -> Result<String> {
        uuid::Uuid::parse_str(&self.id)?;
        let stamp = chrono::DateTime::parse_from_rfc3339(&self.created_at)?
            .format("%Y%m%d-%H%M%S")
            .to_string();
        let generation = self.lifecycle.delivery_generation;
        if generation == 0 {
            Ok(format!("{stamp}_{}", self.id))
        } else {
            Ok(format!("{stamp}_{}_reissue-{generation}", self.id))
        }
    }

    pub fn destination(&self) -> Result<PathBuf> {
        Ok(self.settings.output_dir.join(self.output_base()?))
    }

    pub fn staging(&self) -> Result<PathBuf> {
        Ok(self.settings.output_dir.join(format!(
            ".{}.{}.partial",
            self.output_base()?,
            self.attempt()?
        )))
    }

    fn evidence(&self, paths: &AppPaths) -> Result<PathBuf> {
        Ok(paths
            .job_dir(&self.id)?
            .join(format!("attempt-{}.json", self.attempt()?)))
    }

    fn snapshot_digest(&self) -> Result<String> {
        if self.lifecycle.version >= 3 && self.requires_diagnostics_v3() {
            let reference = self
                .lifecycle
                .report
                .as_ref()
                .context("Missing export report")?;
            let snapshot = serde_json::to_vec(&(
                match self.lifecycle.version {
                    3 => "delivery-v3",
                    4 => "delivery-v4",
                    5 => "delivery-v5",
                    6 => "delivery-v6",
                    7 => "delivery-v7",
                    _ => anyhow::bail!("Unsupported delivery evidence version"),
                },
                &self.id,
                &self.created_at,
                &self.input,
                &self.lifecycle.input_sha256,
                &self.settings,
                &self.engine,
                self.lifecycle.delivery_generation,
                &self.lifecycle.confirmation,
                reference,
            ))?;
            if self.expects_template_map() {
                let source = self
                    .lifecycle
                    .template
                    .as_ref()
                    .context("Missing template evidence")?;
                return Ok(digest(&serde_json::to_vec(&(snapshot, source))?));
            }
            return Ok(digest(&snapshot));
        }
        Ok(digest(&serde_json::to_vec(&(
            &self.id,
            &self.created_at,
            &self.input,
            &self.lifecycle.input_sha256,
            &self.settings,
            &self.engine,
            &self.lifecycle.approval,
        ))?))
    }

    pub fn file_name(&self, index: usize) -> Result<String> {
        let base = self.output_base()?;
        Ok(match self.settings.format {
            OutputFormat::Png => format!("{base}-{:04}.png", index + 1),
            OutputFormat::Pdf => format!("{base}.pdf"),
            OutputFormat::Zpl => format!("{base}.zpl"),
        })
    }
}

fn read_receipt(file: &Path) -> Result<(OutputReceipt, String)> {
    ensure!(regular(file)? <= MAX_RECEIPT, "Output receipt is too large");
    let mut bytes = Vec::new();
    fs::File::open(file)?
        .take(MAX_RECEIPT + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_RECEIPT,
        "Output receipt is too large"
    );
    Ok((serde_json::from_slice(&bytes)?, digest(&bytes)))
}

impl OutputReceipt {
    #[cfg(feature = "render")]
    pub(crate) fn prepare(
        job: &JobRecord,
        paths: &AppPaths,
        page_count: usize,
        files: Vec<PathBuf>,
    ) -> Result<Self> {
        let directory = job.staging()?;
        let mut manifest = Vec::new();
        for i in 0..files.len() {
            let name = job.file_name(i)?;
            let file = directory.join(&name);
            let bytes = regular(&file)?;
            match job.settings.format {
                OutputFormat::Pdf => {
                    let doc = lopdf::Document::load(&file)?;
                    ensure!(doc.get_pages().len() == page_count, "Incomplete PDF");
                }
                OutputFormat::Png => {
                    let (width, height) = image::image_dimensions(&file)?;
                    crate::validate_pixels(width, height)?;
                }
                OutputFormat::Zpl => {
                    let data = fs::read(&file)?;
                    ensure!(
                        data.starts_with(b"^XA") && data.trim_ascii_end().ends_with(b"^XZ"),
                        "Incomplete design output"
                    );
                }
            }
            manifest.push(FileProof {
                name,
                bytes,
                sha256: engine::hash(&file)?,
            });
        }
        job.verify_input(paths)?;
        let receipt = Self {
            version: 2,
            job_id: job.id.clone(),
            attempt: job.attempt()?.into(),
            attempt_number: job.attempts,
            input_sha256: job
                .lifecycle
                .input_sha256
                .clone()
                .context("Missing input")?,
            snapshot_sha256: job.snapshot_digest()?,
            page_count,
            files,
            engine: job.engine.clone(),
            manifest,
        };
        receipt.validate_identity(job)?;
        let data = serde_json::to_vec(&receipt)?;
        ensure!(
            data.len() as u64 <= MAX_RECEIPT,
            "Output receipt is too large"
        );
        atomic_write(&directory.join(RECEIPT), &data)?;
        sync_parent(&directory)?;
        let spool = job.evidence(paths)?;
        ensure!(!spool.try_exists()?, "Attempt evidence already exists");
        atomic_write(&spool, &data)?;
        Ok(receipt)
    }

    fn validate_paths(&self, job: &JobRecord) -> Result<()> {
        ensure!(
            self.job_id == job.id && (1..=MAX_PAGES).contains(&self.page_count),
            "Receipt job or page count mismatch"
        );
        let count = match job.settings.format {
            OutputFormat::Png => self.page_count,
            OutputFormat::Pdf => 1,
            OutputFormat::Zpl => {
                ensure!(self.page_count == 1, "Invalid ZPL page count");
                1
            }
        };
        ensure!(self.files.len() == count, "Incomplete output file list");
        for (i, path) in self.files.iter().enumerate() {
            ensure!(
                *path == job.destination()?.join(job.file_name(i)?),
                "Unexpected output path"
            );
        }
        Ok(())
    }

    fn validate_identity(&self, job: &JobRecord) -> Result<()> {
        self.validate_paths(job)?;
        ensure!(
            self.version == 2
                && self.attempt == job.attempt()?
                && self.attempt_number == job.attempts
                && self.engine == job.engine
                && Some(&self.input_sha256) == job.lifecycle.input_sha256.as_ref()
                && self.snapshot_sha256 == job.snapshot_digest()?
                && self.manifest.len() == self.files.len(),
            "Receipt does not match this attempt"
        );
        for (i, item) in self.manifest.iter().enumerate() {
            ensure!(
                item.name == job.file_name(i)? && item.bytes > 0,
                "Unexpected manifest entry"
            );
        }
        Ok(())
    }

    fn verify_contents(&self, dir: &Path) -> Result<()> {
        ensure!(
            fs::symlink_metadata(dir)?.is_dir(),
            "Expected an output directory"
        );
        for item in &self.manifest {
            let file = dir.join(&item.name);
            ensure!(
                regular(&file)? == item.bytes && engine::hash(&file)? == item.sha256,
                "Output file changed"
            );
        }
        Ok(())
    }

    /// V1 has no digests or attempt identifier. Credit a positive match only.
    /// Absence alone can never prove non-delivery.
    pub(crate) fn legacy(paths: &AppPaths, job: &JobRecord) -> Result<Self> {
        let dir = job.destination()?;
        ensure!(
            fs::symlink_metadata(&dir)?.is_dir(),
            "Missing original output directory"
        );
        let (receipt, _) = read_receipt(&dir.join(RECEIPT))?;
        ensure!(
            receipt.version == 0
                && job
                    .engine
                    .as_ref()
                    .is_none_or(|id| receipt.engine.as_ref() == Some(id)),
            "Unrecognized legacy receipt"
        );
        receipt.validate_paths(job)?;
        let spool = paths.job_dir(&job.id)?.join("receipt.json");
        if spool.try_exists()? {
            ensure!(
                read_receipt(&spool)?.0 == receipt,
                "Legacy receipts disagree"
            );
        }
        #[cfg(feature = "render")]
        {
            legacy::verify_files(job, &receipt)?;
            Ok(receipt)
        }
        #[cfg(not(feature = "render"))]
        anyhow::bail!("Legacy output needs verification by the rendering host")
    }

    pub fn committed(job: &JobRecord) -> Result<Self> {
        let intent = job
            .lifecycle
            .intent
            .as_ref()
            .context("Missing commit intent")?;
        ensure!(
            job.destination()? == intent.directory && job.attempt()? == intent.attempt,
            "Destination changed"
        );
        let (receipt, sha) = read_receipt(&intent.directory.join(RECEIPT))?;
        ensure!(
            sha == intent.receipt_sha256
                && receipt.files.len() == intent.file_count
                && receipt.page_count == intent.page_count,
            "Committed receipt does not match the recorded intent"
        );
        receipt.validate_identity(job)?;
        receipt.verify_contents(&intent.directory)?;
        Ok(receipt)
    }
}

/// Per-job exclusion spans verification, commit intent and publication. A child
/// acquires it separately, then re-reads the specific attempt under the lock.
pub struct JobLock {
    file: fs::File,
    dir: PathBuf,
}

impl Drop for JobLock {
    fn drop(&mut self) {
        // A concurrent spawn can briefly inherit a handle before exec.
        // A close alone would keep this attempt locked until that last
        // duplicate disappears, even after its owner finished rendering.
        let _ = FileExt::unlock(&self.file);
    }
}

impl JobLock {
    pub fn acquire(paths: &AppPaths, id: &str) -> Result<Self> {
        Self::try_acquire(paths, id)?.context("Another worker owns this job")
    }
    pub fn try_acquire(paths: &AppPaths, id: &str) -> Result<Option<Self>> {
        let dir = paths.job_dir(id)?;
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join("render.lock"))?;
        match file.try_lock_exclusive() {
            Ok(()) => Ok(Some(Self { file, dir })),
            Err(e) if e.raw_os_error() == fs2::lock_contended_error().raw_os_error() => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn check(&self, store: &Store, job: &JobRecord) -> Result<()> {
        ensure!(
            store.paths.job_dir(&job.id)? == self.dir && store.job(&job.id)? == *job,
            "Stale print attempt"
        );
        Ok(())
    }

    pub fn record_intent(&self, store: &Store, job: &mut JobRecord) -> Result<()> {
        self.check(store, job)?;
        ensure!(
            job.state == JobState::Processing && job.lifecycle.intent.is_none(),
            "Invalid commit state"
        );
        job.verify_input(&store.paths)?;
        ensure!(
            !job.needs_fresh_review(),
            "Review the older job with the current engine"
        );
        if job.requires_diagnostics_v3() {
            let report = store.job_report(&job.id, job.lifecycle.revision)?;
            ensure!(
                job.permits_report(&report)?,
                "Review the current job before committing"
            );
        }
        let dir = job.staging()?;
        let (receipt, sha) = read_receipt(&job.evidence(&store.paths)?)?;
        receipt.validate_identity(job)?;
        ensure!(
            read_receipt(&dir.join(RECEIPT))?.1 == sha,
            "Staged receipt differs from spool"
        );
        receipt.verify_contents(&dir)?;
        ensure!(
            fs::read_dir(&dir)?.count() == receipt.files.len() + 1,
            "Unexpected files in the staging directory"
        );
        job.check_target()?;
        let destination = job.destination()?;
        ensure!(!destination.try_exists()?, "The destination already exists");
        job.lifecycle.intent = Some(CommitIntent {
            attempt: receipt.attempt,
            directory: destination,
            receipt_sha256: sha,
            file_count: receipt.files.len(),
            page_count: receipt.page_count,
        });
        job.state = JobState::Committing;
        job.updated_at = Utc::now().to_rfc3339();
        store.put(job)
    }

    /// An error after this point cannot be handled by the ordinary retry path.
    pub fn publish(&self, store: &Store, job: &JobRecord) -> Result<()> {
        self.check(store, job)?;
        ensure!(job.state == JobState::Committing, "Missing commit state");
        let intent = job
            .lifecycle
            .intent
            .as_ref()
            .context("Missing commit intent")?;
        let directory = job.staging()?;
        let (receipt, sha) = read_receipt(&directory.join(RECEIPT))?;
        ensure!(
            sha == intent.receipt_sha256
                && intent.directory == job.destination()?
                && intent.attempt == job.attempt()?,
            "Staged receipt changed after commit intent"
        );
        receipt.validate_identity(job)?;
        receipt.verify_contents(&directory)?;
        ensure!(
            fs::read_dir(&directory)?.count() == receipt.files.len() + 1,
            "Unexpected files in the staging directory"
        );
        job.check_target()?;
        publish::exclusive(&directory, &intent.directory)
            .context("Cannot publish output exclusively")?;
        sync_parent(&intent.directory)?;
        Ok(())
    }

    pub fn commit(&self, store: &Store, job: &mut JobRecord) -> Result<OutputReceipt> {
        self.record_intent(store, job)?;
        self.publish(store, job)?;
        let receipt = OutputReceipt::committed(job)?;
        store.mark_verified(job, &receipt, false)?;
        Ok(receipt)
    }
}

impl Store {
    pub fn claim(&self, job: &mut JobRecord) -> Result<()> {
        ensure!(job.state == JobState::Queued, "Job cannot be claimed");
        if job.lifecycle.intent.is_some() {
            job.state = JobState::Held;
            job.lifecycle.hold = Some(HoldReason::VerifyDelivery);
            job.error = Some("Check the previous delivery before printing".into());
            self.put(job)?;
            anyhow::bail!("Queued job already has commit intent");
        }
        // A v1 queue entry may have no digest. If validation fails before a
        // worker is launched, persist that outcome so it cannot starve later jobs.
        let checked = (|| -> Result<u32> {
            ensure!(job.transport_complete, "Incomplete transport");
            if job.lifecycle.input_sha256.is_none() {
                job.lifecycle.input_sha256 = Some(job.input_digest(&self.paths)?);
            }
            job.attempts
                .checked_add(1)
                .context("Print attempts exhausted")
        })();
        let attempts = match checked {
            Ok(n) => n,
            Err(error) => {
                job.state = JobState::Failed;
                job.updated_at = Utc::now().to_rfc3339();
                job.error = Some(
                    format!("Cannot claim print job. {error:#}")
                        .chars()
                        .take(4096)
                        .collect(),
                );
                self.put(job)?;
                return Err(error);
            }
        };
        #[cfg(feature = "render")]
        if job.engine.is_none() && !matches!(job.input, PrintJobInput::RasterPages { .. }) {
            match engine::Client::new(&self.paths) {
                Ok(client) => job.engine = Some(client.identity),
                Err(error) => {
                    self.pause_dependency(job, &error)?;
                    return Err(error);
                }
            }
        }
        job.state = JobState::Processing;
        job.attempts = attempts;
        job.lifecycle.attempt = Some(uuid::Uuid::new_v4().to_string());
        job.updated_at = Utc::now().to_rfc3339();
        self.put(job)
    }

    pub fn record_receipt(&self, id: &str, receipt: &OutputReceipt) -> Result<JobRecord> {
        let mut job = self.job(id)?;
        ensure!(
            matches!(job.state, JobState::Committing | JobState::Saved)
                && OutputReceipt::committed(&job)? == *receipt,
            "Receipt is not from the current committed attempt"
        );
        if job.state != JobState::Saved {
            self.mark_verified(&mut job, receipt, false)?;
        }
        Ok(job)
    }
    fn mark_verified(
        &self,
        job: &mut JobRecord,
        receipt: &OutputReceipt,
        recovered: bool,
    ) -> Result<()> {
        job.state = JobState::Saved;
        job.page_count = receipt.page_count;
        job.output_files = receipt.files.clone();
        job.updated_at = Utc::now().to_rfc3339();
        job.error = None;
        self.put_notice(job, recovered.then_some("reconciled"))
    }

    pub fn attempt_failed(&self, attempt: &JobRecord, error: String) -> Result<()> {
        let mut current = self.job(&attempt.id)?;
        if current.lifecycle.attempt != attempt.lifecycle.attempt {
            return Ok(());
        }
        match current.state {
            JobState::Committing => self.reconcile_commit(&mut current)?,
            JobState::Processing => {
                current.state = JobState::Failed;
                current.error = Some(error.chars().take(4096).collect());
                current.updated_at = Utc::now().to_rfc3339();
                self.put(&mut current)?;
            }
            _ => {}
        }
        Ok(())
    }

    pub fn reconcile_commit(&self, job: &mut JobRecord) -> Result<()> {
        ensure!(job.state == JobState::Committing, "No commit to reconcile");
        match OutputReceipt::committed(job) {
            Ok(receipt) => {
                self.mark_verified(job, &receipt, true)?;
            }
            Err(error) => {
                job.state = JobState::Held;
                job.lifecycle.hold = Some(HoldReason::VerifyDelivery);
                job.updated_at = Utc::now().to_rfc3339();
                job.error = Some(format!("Verify delivery before printing again. {error:#}"));
                self.put(job)?;
            }
        }
        Ok(())
    }
}
