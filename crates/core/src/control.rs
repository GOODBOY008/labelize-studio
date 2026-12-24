//! A local Studio session can inspect data and change preferences without
//! starting the scheduler or creating a printer listener.
use crate::{
    engine, ipc, maintenance, platform, AppPaths, DataOwner, JobFilter, PlatformStatus, Request,
    Settings, Snapshot, Store,
};
use anyhow::{bail, ensure, Context, Result};
use std::fs;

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
            let status: Snapshot = reply.decode()?;
            let mut observed = status.platform.clone();
            observed.ipp_running = false;
            self.platform = Some(observed);
            return Ok(status);
        }
        let store = Store::open(paths.clone())?;
        if refresh || self.platform.is_none() {
            self.platform = Some(platform::diagnostics(paths));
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
    let Ok(_owner) = DataOwner::acquire(paths) else {
        return ipc::request(paths, request.clone())?.decode();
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
    if store.settings()?.setup_complete || store.has_active_jobs()? {
        platform::ensure_daemon(paths)?;
    }
    Ok(())
}

pub fn dismiss(paths: &AppPaths, through: u64) -> Result<()> {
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
