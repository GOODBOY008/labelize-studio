//! A review for saving one native template, never a delivery decision.
use super::{hash, protocol::*, Client, Identity, Operation};
use crate::{
    approval::Consent,
    design::{DesignDocument, TemplateLanguage},
    document::{read_input, TemplateRecord, FILLED_JOB},
    paths::atomic_write,
    AppPaths,
};
use anyhow::{ensure, Context, Result};
use std::{
    collections::VecDeque,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub struct TemplateCandidate {
    bytes: Vec<u8>,
    source: String,
    engine: Identity,
    language: TemplateLanguage,
    dpmm: i32,
    fixed: Option<JobReportV2>,
    sample: Option<JobReportV2>,
}

pub struct TemplateSave {
    candidate: TemplateCandidate,
    path: PathBuf,
    previous: Option<String>,
    nonce: String,
    review_id: String,
}

impl Client {
    pub fn prepare_template(
        &self,
        bytes: &[u8],
        language: TemplateLanguage,
        dpmm: i32,
    ) -> Result<TemplateCandidate> {
        ensure!(
            self.identity.supports_template_export(),
            "Restore an engine that can check the template before saving"
        );
        let doc: DesignDocument = serde_json::from_slice(bytes)?;
        let inventory = SourceSymbol::inventory(bytes)?;
        let fixed: Vec<_> = inventory.iter().filter(|s| !s.variable).cloned().collect();
        let record = TemplateRecord {
            language,
            values: doc.print_samples()?,
        };
        let temp = tempfile::tempdir()?;
        let input = temp.path().join("input");
        let directory = temp.path().join("private");
        atomic_write(&input, bytes)?;
        let done = self.call(
            Operation::PrepareTemplateV1 {
                input,
                language: language.extension().into(),
                dpmm,
                directory: directory.clone(),
            },
            None,
        )?;
        ensure!(
            done == true && fs::symlink_metadata(&directory)?.is_dir(),
            "Incomplete template preparation"
        );
        let file = directory.join("template");
        ensure!(fs::symlink_metadata(&file)?.is_file(), "Missing template");
        let candidate = read_input(&file)?;
        let source = JobReportV2::input_digest(bytes);
        let sha = JobReportV2::input_digest(&candidate);
        let inspect = |name: &str,
                       version: u32,
                       values: &[u8],
                       expected: &[SourceSymbol]|
         -> Result<JobReportV2> {
            let dir = directory.join(name);
            ensure!(
                fs::symlink_metadata(&dir)?.is_dir(),
                "Missing template inspection"
            );
            let file = dir.join(TEMPLATE_MAP);
            let digest = JobReportV2::input_digest(&super::read_metadata(&file)?);
            let map = TemplateMap::load(&file, &digest)?;
            ensure!(
                map.version == version
                    && map.source_sha256 == source
                    && map.values_sha256 == JobReportV2::input_digest(values)
                    && map.template_sha256 == sha
                    && map.template_len == candidate.len()
                    && map
                        .symbols
                        .as_ref()
                        .is_some_and(|s| s.inventory == expected),
                "Template or design inventory changed"
            );
            let req = JobRequestV2 {
                input: dir.join(FILLED_JOB),
                directory: dir.join("inspect"),
                kind: language.document_kind(),
                output: JobOutput::Inspect,
                settings: proof_settings(doc.width_mm, doc.height_mm, dpmm),
                expected_report_id: None,
            };
            let reply = self.bound_output(&req, &digest, None)?;
            let report = reply.report()?;
            ensure!(
                report.complete && report.pages.len() == 1,
                "Incomplete template inspection"
            );
            Ok(report.clone())
        };
        let fixed = (!fixed.is_empty())
            .then(|| inspect("fixed", FIXED_MAP_VERSION, &[], &fixed))
            .transpose()?;
        let sample = (!record.values.is_empty())
            .then(|| {
                inspect(
                    "sample",
                    SYMBOL_MAP_VERSION,
                    &serde_json::to_vec(&record)?,
                    &inventory,
                )
            })
            .transpose()?;
        ensure!(
            sample.is_some() || inventory.iter().all(|s| !s.variable),
            "Missing sample barcode check"
        );
        Ok(TemplateCandidate {
            bytes: candidate,
            source,
            engine: self.identity.clone(),
            language,
            dpmm,
            fixed,
            sample,
        })
    }
}

fn previous(path: &Path) -> Result<Option<String>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    ensure!(metadata.is_file(), "Choose a regular template file");
    Ok(Some(hash(path)?))
}

fn destination(path: &Path) -> Result<PathBuf> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    Ok(fs::canonicalize(parent)?.join(path.file_name().context("Choose a template name")?))
}

impl TemplateCandidate {
    pub fn select(self, path: &Path, editable: Option<&Path>) -> Result<TemplateSave> {
        let path = destination(path)?;
        if let Some(src) = editable {
            ensure!(
                destination(src)? != path
                    && !(src.try_exists()?
                        && path.try_exists()?
                        && fs::canonicalize(src)? == fs::canonicalize(&path)?),
                "Choose a different path from the editable design"
            );
        }
        let previous = previous(&path)?;
        let mut review = TemplateSave {
            candidate: self,
            path,
            previous,
            nonce: uuid::Uuid::new_v4().simple().to_string(),
            review_id: String::new(),
        };
        review.review_id = review.digest()?;
        Ok(review)
    }
}

// Only the CLI crosses a process boundary between review and approval.
// Keep a bounded list of opaque challenges in the private profile. It never
// contains a path, label, order value or permission to deliver a print job.
type Pending = VecDeque<(String, String)>;
const MAX_PENDING: usize = 64;

fn update_pending(paths: &AppPaths, change: impl FnOnce(&mut Pending) -> Result<()>) -> Result<()> {
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(paths.root.join("template-reviews.lock"))?;
    fs2::FileExt::lock_exclusive(&lock)?;
    let path = paths.root.join("template-reviews.json");
    let mut entries = if path.try_exists()? {
        ensure!(
            fs::symlink_metadata(&path)?.is_file(),
            "Invalid pending reviews"
        );
        let data = super::read_bounded_metadata(&path, 16 * 1024)?;
        let entries: Pending = serde_json::from_slice(&data)?;
        ensure!(
            entries.len() <= MAX_PENDING
                && entries
                    .iter()
                    .all(|(id, nonce)| id.len() == 64 && nonce.len() == 32),
            "Invalid pending reviews"
        );
        entries
    } else {
        Pending::new()
    };
    change(&mut entries)?;
    atomic_write(&path, &serde_json::to_vec(&entries)?)
}

impl TemplateSave {
    /// Hand one review to a later CLI invocation. No output is created.
    pub fn defer(self, paths: &AppPaths) -> Result<String> {
        ensure!(
            self.required_consent() != Consent::NoWarnings,
            "No review required"
        );
        update_pending(paths, |pending| {
            if pending.len() == MAX_PENDING {
                pending.pop_front();
            }
            pending.push_back((self.review_id.clone(), self.nonce));
            Ok(())
        })?;
        Ok(self.review_id)
    }

    /// Rebuild and check the candidate before consuming the matching challenge.
    /// Removal is durable before writing, so a retry after failure needs review.
    pub fn resume(mut self, paths: &AppPaths, id: &str) -> Result<Self> {
        update_pending(paths, |pending| {
            let at = pending
                .iter()
                .position(|(key, _)| key == id)
                .context("Template review expired or already used. Review the template again")?;
            let (key, nonce) = pending.remove(at).context("Missing template review")?;
            self.nonce = nonce;
            ensure!(self.digest()? == key, "The template review changed");
            self.review_id = key;
            Ok(())
        })?;
        Ok(self)
    }

    pub fn fixed(&self) -> Option<&JobReportV2> {
        self.candidate.fixed.as_ref()
    }
    pub fn sample(&self) -> Option<&JobReportV2> {
        self.candidate.sample.as_ref()
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn review_id(&self) -> &str {
        &self.review_id
    }
    pub fn required_consent(&self) -> Consent {
        let mut missing = false;
        let mut damaged = false;
        let mut warnings = false;
        for report in self.fixed().into_iter().chain(self.sample()) {
            let c = report.required_consent();
            missing |= c.accepts_missing();
            damaged |= c.accepts_damage();
            warnings |= c != Consent::NoWarnings;
        }
        match (missing, damaged, warnings) {
            (true, true, _) => Consent::MissingAndDamagedBarcodes,
            (true, false, _) => Consent::MissingBarcodes,
            (false, true, _) => Consent::DamagedBarcodes,
            (_, _, true) => Consent::Warnings,
            _ => Consent::NoWarnings,
        }
    }
    fn digest(&self) -> Result<String> {
        let c = &self.candidate;
        Ok(JobReportV2::input_digest(&serde_json::to_vec(&(
            "studio-template-save-v1",
            &self.nonce,
            &c.source,
            c.language,
            c.dpmm,
            &c.engine,
            JobReportV2::input_digest(&c.bytes),
            &self.path,
            &self.previous,
            self.fixed().map(|r| &r.report_id),
            self.sample().map(|r| &r.report_id),
            self.required_consent(),
        ))?))
    }
    /// Consumes the candidate. This receipt cannot be used by a print job.
    pub fn save(self, paths: &AppPaths, review_id: &str, consent: Consent) -> Result<PathBuf> {
        ensure!(
            consent == self.required_consent()
                && self.review_id == review_id
                && self.digest()? == review_id,
            "Review this exact template and its barcode risks"
        );
        let active = Client::new(paths)?;
        ensure!(
            active.identity == self.candidate.engine,
            "The engine changed. Check the template again"
        );
        let mut file = tempfile::NamedTempFile::new_in(
            self.path.parent().context("Missing template directory")?,
        )?;
        file.write_all(&self.candidate.bytes)?;
        file.as_file().sync_all()?;
        ensure!(
            destination(&self.path)? == self.path && previous(&self.path)? == self.previous,
            "The destination changed. Select the template path again"
        );
        if self.previous.is_some() {
            file.persist(&self.path)?;
        } else {
            file.persist_noclobber(&self.path)?;
        }
        crate::paths::sync_parent(&self.path)?;
        Ok(self.path)
    }
}
