#[cfg(unix)]
mod cups;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

use crate::{ipc, AppPaths, PlatformStatus, Request, Settings};
use anyhow::{bail, Context, Result};
use std::{
    fs,
    path::PathBuf,
    process::{Command, Stdio},
};

pub const QUEUE_NAME: &str = "LabelizePrinter";
// The queue, IPC, data and service identifiers also identify older installations.
pub const DRIVER_URL: &str =
    "https://www.zebra.com/us/en/support-downloads/printers/printer-drivers.html";

pub fn sibling_binary(name: &str) -> Result<PathBuf> {
    let parent = std::env::current_exe()?
        .parent()
        .context("Executable has no directory")?
        .to_path_buf();
    let filename = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.into()
    };
    Ok(parent.join(filename))
}

pub fn asset(name: &str) -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let parent = exe.parent().context("Executable has no directory")?;
    let candidates = [
        parent.join("platform").join(name),
        parent.join("../Resources/platform").join(name),
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../platform")
            .join(name),
    ];
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .context(format!("Missing platform resource: {name}"))
}

fn checked(command: &mut Command) -> Result<String> {
    #[cfg(windows)]
    windows::hide_console(command);
    let output = command.output().context("Cannot start platform utility")?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().into())
}

pub fn diagnostics(paths: &AppPaths) -> PlatformStatus {
    let mut status = PlatformStatus::default();
    #[cfg(unix)]
    cups::diagnostics(&mut status);
    #[cfg(target_os = "macos")]
    {
        status.autostart_installed = macos::autostart_installed();
    }
    #[cfg(target_os = "linux")]
    {
        status.autostart_installed = linux::autostart_installed();
    }
    #[cfg(windows)]
    windows::diagnostics(paths, &mut status);
    let _ = paths;
    status
}

/// Cold local exports and workspace queries do not need CUPS or the
/// Windows print spooler. Setup can explicitly request a full refresh.
pub fn startup_diagnostics(paths: &AppPaths, settings: &Settings) -> PlatformStatus {
    if settings.setup_complete {
        verified_diagnostics(paths, settings)
    } else {
        PlatformStatus::default()
    }
}

pub fn verified_diagnostics(paths: &AppPaths, settings: &Settings) -> PlatformStatus {
    let mut p = diagnostics(paths);
    if !settings.setup_complete {
        p.queue_installed = false;
    } else if !has_managed_queue(settings).unwrap_or(false) {
        p.queue_installed = false;
        p.notes.push(
            "Printer registration could not be verified. Repair the printer in Settings.".into(),
        );
    }
    p
}

/// A matching queue name alone is insufficient. The previous installation
/// must have recorded this exact local endpoint in this profile.
pub fn has_managed_queue(settings: &Settings) -> Result<bool> {
    if !settings.setup_complete {
        return Ok(false);
    }
    #[cfg(unix)]
    return cups::has_managed_queue(settings);
    #[cfg(windows)]
    return windows::has_managed_queue(settings);
}

pub fn install_queue(paths: &AppPaths, settings: &Settings) -> Result<()> {
    settings.validate()?;
    #[cfg(unix)]
    cups::install_queue(settings)?;
    #[cfg(windows)]
    windows::install_queue(paths, settings)?;
    let _ = paths;
    Ok(())
}

pub fn uninstall_queue(paths: &AppPaths, settings: &Settings) -> Result<()> {
    anyhow::ensure!(
        settings.setup_complete,
        "No registered printer for this profile"
    );
    #[cfg(unix)]
    cups::uninstall_queue(settings)?;
    #[cfg(windows)]
    windows::uninstall_queue(paths, settings)?;
    let _ = paths;
    Ok(())
}

pub fn set_autostart(paths: &AppPaths, enabled: bool) -> Result<()> {
    let daemon = sibling_binary("labelize-printer-daemon")?;
    #[cfg(target_os = "macos")]
    macos::set_autostart(paths, &daemon, enabled)?;
    #[cfg(target_os = "linux")]
    linux::set_autostart(paths, &daemon, enabled)?;
    #[cfg(windows)]
    windows::set_autostart(paths, &daemon, enabled)?;
    Ok(())
}

/// Serialize cold starts with the idle owner's last queue check. A caller
/// keeps the lock until it has its reply, so no request can fall into the
/// gap between "ready" and the final accept.
pub fn startup_lock(paths: &AppPaths) -> Result<fs::File> {
    Ok(fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(paths.root.join("startup.lock"))?)
}

pub fn request_work(paths: &AppPaths, request: Request) -> Result<crate::Response> {
    let guard = startup_lock(paths)?;
    fs2::FileExt::lock_exclusive(&guard)?;
    ensure_running(paths)?;
    ipc::request(paths, request)
}

pub fn ensure_daemon(paths: &AppPaths) -> Result<()> {
    let guard = startup_lock(paths)?;
    fs2::FileExt::lock_exclusive(&guard)?;
    ensure_running(paths)
}

fn ensure_running(paths: &AppPaths) -> Result<()> {
    crate::maintenance::require_ready(paths)?;
    #[cfg(target_os = "macos")]
    {
        let settings = crate::Store::open(paths.clone())?.settings()?;
        if settings.autostart && has_managed_queue(&settings).unwrap_or(false) {
            macos::refresh_studio_launch_agent(paths)?;
        }
    }
    if ipc::request(paths, Request::Status).is_ok() {
        return Ok(());
    }
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(paths.root.join("daemon.log"))?;
    let mut command = Command::new(sibling_binary("labelize-printer-daemon")?);
    command
        .arg("run")
        .env("LABELIZE_PRINTER_HOME", &paths.root)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    #[cfg(windows)]
    windows::hide_console(&mut command);
    let mut child = command
        .spawn()
        .context("Cannot start the background service")?;
    // The desktop can remain open for many short exports. Reap every child.
    let (exited, status) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = exited.send(child.wait());
    });
    let mut exit = None;
    for _ in 0..150 {
        crate::maintenance::require_ready(paths)?;
        if ipc::request(paths, Request::Status).is_ok() {
            return Ok(());
        }
        let interval = std::time::Duration::from_millis(100);
        if let Some(result) = exit {
            // A concurrent login service can own the data directory during
            // recovery, well before its IPC listener is ready. Wait for that
            // owner, but report an unopposed failure promptly.
            if crate::DataOwner::try_acquire(paths)?.is_some() {
                bail!(
                    "Background service exited during startup ({result}); see {}",
                    paths.root.join("daemon.log").display()
                );
            }
            std::thread::sleep(interval);
        } else if let Ok(result) = status.recv_timeout(interval) {
            exit = Some(result?);
        }
    }
    bail!(
        "Background service did not start; see {}",
        paths.root.join("daemon.log").display()
    )
}
