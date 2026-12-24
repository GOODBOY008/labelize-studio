//! A local Studio session can inspect data and change preferences without
//! starting the scheduler or creating a printer listener.
use crate::{
    engine, ipc, maintenance, platform, AppPaths, DataOwner, JobFilter, JobRecord, JobState,
    PlatformStatus, Request, Settings, Snapshot, Store, WORKER_TIMEOUT_SECONDS,
};
use anyhow::{bail, ensure, Context, Result};
use std::{
    fs,
    time::{Duration, Instant},
};

/// Desktop and CLI users wait for the same persisted result. A waiting
/// client owns neither the queue nor the deadline of a render attempt.
pub fn wait_for_job(paths: &AppPaths, id: &str) -> Result<JobRecord> {
    wait_until(
        paths,
        id,
        Instant::now() + Duration::from_secs(WORKER_TIMEOUT_SECONDS + 30),
    )
}

fn wait_until(paths: &AppPaths, id: &str, deadline: Instant) -> Result<JobRecord> {
    loop {
        let job = Store::open(paths.clone())?.job(id)?;
        match job.state {
            JobState::Saved => return Ok(job),
            JobState::Held if job.lifecycle.hold == Some(crate::HoldReason::Approval) => {
                bail!("Waiting for confirmation")
            }
            JobState::Cancelled => bail!("Cancelled"),
            JobState::Failed | JobState::Held => {
                bail!("{}", job.error.unwrap_or_else(|| "Output failed".into()))
            }
            _ => {}
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            bail!("The job is still in the background queue. Check Recent jobs before submitting again.");
        }
        std::thread::sleep(remaining.min(Duration::from_millis(200)));
    }
}

pub fn snapshot(
    store: &Store,
    status: Option<engine::Status>,
    platform: PlatformStatus,
    raw_listening: bool,
) -> Result<Snapshot> {
    let page = store.list_jobs(JobFilter::All, 0)?;
    Ok(Snapshot {
        version: env!("CARGO_PKG_VERSION").into(),
        notices: store.notices()?,
        engine: status,
        settings: store.settings()?,
        jobs: page.jobs,
        held_count: page.held,
        job_total: page.total,
        job_offset: page.offset,
        job_filter: JobFilter::All,
        raw_listening,
        platform,
    })
}

/// Keep the executable probe and platform diagnostics off the UI thread and
/// outside the one-second polling path.
#[derive(Default)]
pub struct LocalSession {
    platform: Option<PlatformStatus>,
    bundled: Option<engine::protocol::Identity>,
    cache: engine::StatusCache,
    probed: bool,
}

impl LocalSession {
    pub fn read(&mut self, paths: &AppPaths, refresh: bool) -> Result<Snapshot> {
        let request = if refresh {
            Request::RefreshPlatform
        } else {
            Request::Status
        };
        if let Ok(reply) = ipc::request(paths, request) {
            let mut status: Snapshot = reply.decode()?;
            // A short-lived export runner has no printer observations. Keep
            // the user's explicit setup scan across its start and exit.
            if !refresh
                && !status.settings.setup_complete
                && status.platform == PlatformStatus::default()
            {
                if let Some(known) = self.platform.as_ref().filter(|p| !p.queue_installed) {
                    status.platform = known.clone();
                }
            }
            let mut observed = status.platform.clone();
            observed.ipp_running = false;
            self.platform = Some(observed);
            return Ok(status);
        }
        let store = Store::open(paths.clone())?;
        if refresh || self.platform.is_none() {
            let settings = store.settings()?;
            self.platform = Some(if refresh {
                platform::verified_diagnostics(paths, &settings)
            } else {
                platform::startup_diagnostics(paths, &settings)
            });
        }
        if refresh || !self.probed {
            self.probed = true;
            self.bundled = engine::bundled_binary()
                .and_then(|p| engine::inspect(&p))
                .ok();
        }
        let status = self.cache.status(paths, self.bundled.as_ref()).ok();
        snapshot(
            &store,
            status,
            self.platform.clone().unwrap_or_default(),
            false,
        )
    }
}

/// Return the same identity for interactive and command-line changes. Engine
/// selection already owns the cross-process installation and render leases.
pub fn engine_request(paths: &AppPaths, request: &Request) -> Result<engine::Status> {
    let startup = platform::startup_lock(paths)?;
    fs2::FileExt::lock_exclusive(&startup)?;
    let Ok(_owner) = DataOwner::acquire(paths) else {
        // Queue the connection before permitting the owner's final accept.
        // Release the startup lock before activation waits on render leases:
        // a local submission must still be able to enter the spool.
        let stream = ipc::connect(paths)?;
        drop(startup);
        return ipc::exchange(paths, stream, request.clone())?.decode();
    };
    match request {
        Request::EngineStatus => engine::status(paths),
        Request::ActivateEngine {
            package_id,
            expected_generation,
        } => engine::activate_if_current(paths, Some(package_id), *expected_generation),
        Request::RollbackEngine => engine::rollback(paths),
        Request::RestoreBundledEngine => engine::activate(paths, None),
        _ => bail!("Expected an engine command"),
    }
}

/// Use the running owner's admission gate when present. A disconnected client
/// can write offline only after acquiring the exact same data-directory lock.
pub fn save(paths: &AppPaths, settings: Settings) -> Result<()> {
    let startup = platform::startup_lock(paths)?;
    fs2::FileExt::lock_exclusive(&startup)?;
    maintenance::require_ready(paths)?;
    match ipc::request(
        paths,
        Request::SaveSettings {
            settings: settings.clone(),
        },
    ) {
        Ok(reply) => {
            reply.decode::<Settings>()?;
            Ok(())
        }
        Err(_) => {
            let owner = DataOwner::acquire(paths)?;
            let store = Store::open_owned(paths.clone(), &owner)?;
            save_owned(&store, &settings)
        }
    }
}

pub fn save_owned(store: &Store, settings: &Settings) -> Result<()> {
    settings.validate_for(None)?;
    let _install = engine::installation_lock(&store.paths)?;
    maintenance::require_ready(&store.paths)?;
    let old = store.settings()?;
    ensure!(
        settings.setup_complete == old.setup_complete,
        "Printer registration changed. Refresh settings"
    );
    ensure!(
        settings.raw_port == old.raw_port && settings.ipp_port == old.ipp_port,
        "Listener ports are assigned during printer setup"
    );
    fs::create_dir_all(&settings.output_dir).context("Cannot create output directory")?;
    let probe = tempfile::Builder::new()
        .prefix(".labelize-write-check-")
        .tempfile_in(&settings.output_dir)?;
    probe.as_file().sync_all()?;
    probe.close()?;
    let change_login = old.setup_complete && old.autostart != settings.autostart;
    if change_login {
        platform::set_autostart(&store.paths, settings.autostart)?;
    }
    if let Err(error) = store.save_settings(settings) {
        if change_login {
            platform::set_autostart(&store.paths, old.autostart)
                .context("Could not restore the previous login setting")?;
        }
        return Err(error);
    }
    Ok(())
}

pub fn start_if_needed(paths: &AppPaths) -> Result<()> {
    if maintenance::pending(paths).exists() {
        return Ok(());
    }
    let store = Store::open(paths.clone())?;
    if store.has_active_jobs()? || platform::has_managed_queue(&store.settings()?).unwrap_or(false)
    {
        platform::ensure_daemon(paths)?;
    }
    Ok(())
}

pub fn dismiss(paths: &AppPaths, through: u64) -> Result<()> {
    let startup = platform::startup_lock(paths)?;
    fs2::FileExt::lock_exclusive(&startup)?;
    if let Ok(owner) = DataOwner::acquire(paths) {
        maintenance::require_ready(paths)?;
        let store = Store::open_owned(paths.clone(), &owner)?;
        let _install = engine::installation_lock(paths)?;
        maintenance::require_ready(paths)?;
        store.acknowledge_notices(through)
    } else {
        ipc::request(paths, Request::AcknowledgeNotices { through })?
            .decode::<serde_json::Value>()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_after_scheduler_loss_is_bounded_and_never_requeues() -> Result<()> {
        let home = tempfile::tempdir()?;
        let paths = AppPaths::new(home.path().join("profile"))?;
        let store = Store::open(paths.clone())?;
        let file = home.path().join("test.zpl");
        fs::write(&file, b"^XA^FO4,4^GB8,8,2^FS^XZ")?;
        let job = store.import_zpl(&file, "pending", "local-zpl")?;
        assert_eq!(job.state, JobState::Queued);
        let error = wait_until(&paths, &job.id, Instant::now()).unwrap_err();
        assert!(error.to_string().contains("background queue"));
        let pending = store.job(&job.id)?;
        assert_eq!(pending.state, JobState::Queued);
        assert_eq!(pending.lifecycle.revision, job.lifecycle.revision);
        assert_eq!(store.jobs(2)?.len(), 1);
        store.transition(&job.id, JobState::Failed, Some("render failed".into()))?;
        let error = wait_until(&paths, &job.id, Instant::now()).unwrap_err();
        assert_eq!(error.to_string(), "render failed");
        let mut held = store.job(&job.id)?;
        held.error = None;
        held.state = JobState::Held;
        held.lifecycle.hold = Some(crate::HoldReason::Approval);
        store.put(&mut held)?;
        assert_eq!(
            wait_for_job(&paths, &job.id).unwrap_err().to_string(),
            "Waiting for confirmation"
        );
        store.decide(&job.id, held.lifecycle.revision, crate::Decision::Cancel)?;
        assert_eq!(
            wait_for_job(&paths, &job.id).unwrap_err().to_string(),
            "Cancelled"
        );
        Ok(())
    }
}
