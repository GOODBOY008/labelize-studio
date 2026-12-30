//! Recovery of local document submissions whose IPC reply may have been lost.
//! RAW streams intentionally never deduplicate by content.
use crate::{
    engine, ipc,
    paths::{atomic_write, private_dir, sync_parent},
    platform, AppPaths, DocumentSubmission, JobRecord, JobState, Request, Store,
};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf};

impl DocumentSubmission {
    fn directory(&self, paths: &AppPaths) -> Result<PathBuf> {
        let id = uuid::Uuid::parse_str(&self.id)?;
        ensure!(id.to_string() == self.id, "Invalid request ID");
        Ok(paths.root.join("incoming").join(format!("submit-{id}")))
    }
    pub fn input_path(&self, paths: &AppPaths) -> Result<PathBuf> {
        Ok(self.directory(paths)?.join("input"))
    }
    pub fn fingerprint(&self) -> Result<String> {
        Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(self)?)))
    }
    /// Publish the request last, after syncing the immutable input. A crash
    /// during staging never exposes an incomplete request to the scheduler.
    pub fn stage(
        &mut self,
        paths: &AppPaths,
        write: impl FnOnce(&std::path::Path) -> Result<engine::protocol::Identity>,
    ) -> Result<()> {
        let dir = self.directory(paths)?;
        fs::create_dir(&dir)?;
        let staged = (|| -> Result<()> {
            private_dir(&dir)?;
            self.settings.validate_for(Some(self.language))?;
            let input = dir.join("input");
            self.engine = write(&input)?;
            self.engine.validate()?;
            let file = fs::OpenOptions::new().write(true).open(&input)?;
            ensure!(
                (1..=crate::MAX_INPUT_BYTES).contains(&file.metadata()?.len()),
                "Invalid submission input size"
            );
            file.sync_all()?;
            self.input_sha256 = engine::hash(&input)?;
            atomic_write(&dir.join("request.json"), &serde_json::to_vec(self)?)?;
            sync_parent(&dir)?;
            Ok(())
        })();
        if staged.is_err() {
            let _ = fs::remove_dir_all(&dir);
        }
        staged
    }

    fn cleanup(&self, paths: &AppPaths) -> Result<()> {
        let dir = self.directory(paths)?;
        if fs::remove_file(dir.join("request.json")).is_ok() {
            let _ = fs::remove_file(dir.join("input"));
            let _ = fs::remove_file(dir.join(engine::protocol::TEMPLATE_MAP));
            let _ = fs::remove_file(dir.join(engine::protocol::SYMBOL_MASKS));
            let _ = fs::remove_dir(dir);
        }
        Ok(())
    }

    fn acknowledge(&self, paths: &AppPaths, job: &JobRecord) -> Result<()> {
        ensure!(
            job.id == self.id
                && job.lifecycle.request_fingerprint.as_ref() == Some(&self.fingerprint()?),
            "Mismatched submission acknowledgement"
        );
        ensure!(
            job.transport_complete && job.state != JobState::Receiving,
            "Document reception incomplete"
        );
        // Never invalidate a durable acknowledgement because cleanup failed.
        self.cleanup(paths)
    }

    pub fn send(&self, paths: &AppPaths) -> Result<JobRecord> {
        let send = || {
            platform::request_work(
                paths,
                if self.bound_design.is_some()
                    || self.language == crate::document::DocumentKind::Design
                    || self
                        .confirmation
                        .as_ref()
                        .is_some_and(|p| p.policy_version == 5)
                {
                    Request::SubmitDocumentV5 {
                        submission: Box::new(self.clone()),
                    }
                } else if self
                    .confirmation
                    .as_ref()
                    .is_some_and(|proof| proof.policy_version == 4)
                {
                    Request::SubmitDocumentV4 {
                        submission: Box::new(self.clone()),
                    }
                } else if self.confirmation.is_some() {
                    Request::SubmitDocumentV3 {
                        submission: Box::new(self.clone()),
                    }
                } else {
                    Request::SubmitDocumentV2 {
                        submission: Box::new(self.clone()),
                    }
                },
            )
        };
        let reply = match send() {
            Ok(reply) => reply,
            Err(_) => {
                // Query the exact UUID before resending. A retry always uses
                // the same UUID, engine, bytes, settings and approval.
                match ipc::request(
                    paths,
                    Request::Job {
                        id: self.id.clone(),
                    },
                ) {
                    Ok(found) if found.ok => found,
                    _ => {
                        send().context("Submission pending. Check Jobs before submitting again.")?
                    }
                }
            }
        };
        if !reply.ok {
            // Explicit refusal (e.g. update admission). Never queue it later.
            let _ = self.cleanup(paths);
        }
        let mut job: JobRecord = reply.decode()?;
        let start = std::time::Instant::now();
        while job.state == JobState::Receiving && start.elapsed().as_secs() < 30 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            job = ipc::request(
                paths,
                Request::Job {
                    id: self.id.clone(),
                },
            )?
            .decode()?;
        }
        self.acknowledge(paths, &job)?;
        Ok(job)
    }
}

pub fn recover_submissions(store: &Store) -> Result<usize> {
    let mut count = 0;
    for entry in fs::read_dir(store.paths.root.join("incoming"))? {
        let dir = entry?;
        if !dir.file_type()?.is_dir() || !dir.file_name().to_string_lossy().starts_with("submit-") {
            continue;
        }
        let path = dir.path().join("request.json");
        if !path.is_file() {
            continue;
        }
        let recover = (|| -> Result<()> {
            let request: DocumentSubmission =
                serde_json::from_slice(&engine::read_metadata(&path)?)?;
            ensure!(
                dir.path() == request.directory(&store.paths)?,
                "Inconsistent submission directory"
            );
            // A staging file alone is never evidence of acceptance. It can
            // precede an explicit admission refusal or a failed disk write.
            let Some(job) = store.known_job(&request.id)? else {
                return Ok(());
            };
            if job.state == JobState::Failed && !job.transport_complete {
                request.cleanup(&store.paths)?;
                return Ok(());
            }
            request.acknowledge(&store.paths, &job)?;
            count += 1;
            Ok(())
        })();
        if let Err(e) = recover {
            eprintln!("Cannot recover document submission: {e:#}");
        }
    }
    Ok(count)
}
