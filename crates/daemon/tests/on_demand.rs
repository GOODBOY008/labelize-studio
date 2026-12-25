//! The same packaged CLI drives cold starts and concurrent admission. No
//! printer, login item, external service or system preference is required.
use anyhow::{ensure, Result};
use labelize_printer_core::{
    ipc, AppPaths, DataOwner, JobFilter, JobRecord, JobState, Request, Settings, Snapshot, Store,
};
use std::{
    collections::HashSet,
    fs,
    net::TcpListener,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

fn command(paths: &AppPaths) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_labelize-printer-daemon"));
    cmd.arg("--data-dir").arg(&paths.root);
    cmd
}
fn submit(paths: &AppPaths, file: &Path, paper: &str) -> Result<JobRecord> {
    let out = command(paths)
        .arg("submit")
        .arg(file)
        .args(["--paper", paper])
        .output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}

fn drain(paths: &AppPaths) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(100);
    loop {
        if let Ok(reply) = ipc::request(paths, Request::Status) {
            let snapshot: Snapshot = reply.decode()?;
            ensure!(
                !snapshot.raw_listening && !snapshot.platform.ipp_running,
                "Unexpected printer listener"
            );
        } else if DataOwner::acquire(paths).is_ok()
            && !Store::open(paths.clone())?.has_active_jobs()?
        {
            return Ok(());
        }
        ensure!(Instant::now() < deadline, "Runner did not drain");
        thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn cold_concurrent_exports_finish_and_held_jobs_do_not_keep_the_runner_alive() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let paths = AppPaths::new(temp.path().join("data"))?;
    let store = Store::open(paths.clone())?;
    // Keep both configured ports occupied. A local export must not probe,
    // open, auto-increment or permanently change either listener.
    let raw = TcpListener::bind("127.0.0.1:0")?;
    let ipp = TcpListener::bind("127.0.0.1:0")?;
    let settings = Settings {
        raw_port: raw.local_addr()?.port(),
        ipp_port: ipp.local_addr()?.port(),
        autostart: false,
        output_dir: temp.path().join("out"),
        ..Default::default()
    };
    store.save_settings(&settings)?;
    let history = command(&paths).arg("history").output()?;
    assert!(history.status.success());
    let status: Snapshot = serde_json::from_slice(&history.stdout)?;
    assert!(!status.raw_listening && !status.platform.ipp_running);
    assert!(!paths.root.join("ipc.token").exists());
    // Removing the application must also work for users who have
    // never installed a printer, without touching a system queue.
    let result = command(&paths).arg("uninstall").output()?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let removed: Snapshot = serde_json::from_slice(&result.stdout)?;
    assert!(!removed.settings.setup_complete && !removed.platform.queue_installed);
    drain(&paths)?;
    let input = temp.path().join("twenty.zpl");
    fs::write(&input, b"^XA^PW240^LL128^FO4,4^GB8,8,2^FS^PQ20^XZ")?;
    let warning = temp.path().join("warn.epl");
    fs::write(&warning, b"N\nQbad,24\nLO4,4,4,4\nP1\n")?;
    let pending = submit(&paths, &warning, "fixed")?;
    let mut exports = Vec::new();
    for _ in 0..4 {
        let paths = paths.clone();
        let input = input.clone();
        exports.push(thread::spawn(move || submit(&paths, &input, "follow")));
    }
    let mut ids = HashSet::new();
    for handle in exports {
        assert!(ids.insert(handle.join().unwrap()?.id));
    }
    // Every submitting client has exited at this point.
    drain(&paths)?;
    assert_eq!(store.settings()?, settings);
    assert_eq!(store.job(&pending.id)?.state, JobState::Held);
    assert_eq!(store.list_jobs(JobFilter::Held, 0)?.total, 1);
    assert_eq!(fs::read_dir(&settings.output_dir)?.count(), 4);
    for id in ids {
        let job = store.job(&id)?;
        assert_eq!(job.state, JobState::Saved, "{job:?}");
        assert_eq!(job.page_count, 20);
        assert_eq!(job.attempts, 1);
        assert_eq!(job.output_files.len(), 1);
        assert!(fs::read(&job.output_files[0])?.starts_with(b"%PDF-"));
    }
    let held = store.job(&pending.id)?;
    let result = command(&paths)
        .args([
            "cancel",
            &held.id,
            "--revision",
            &held.lifecycle.revision.to_string(),
        ])
        .output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    drain(&paths)?;
    assert_eq!(store.job(&pending.id)?.state, JobState::Cancelled);
    assert_eq!(store.jobs(100)?.len(), 5);
    Ok(())
}

#[test]
fn submissions_across_idle_exit_return_the_original_id_and_no_listener() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let paths = AppPaths::new(temp.path().join("profile"))?;
    let store = Store::open(paths.clone())?;
    store.save_settings(&Settings {
        output_dir: temp.path().join("out"),
        ..Default::default()
    })?;
    let input = temp.path().join("stock.epl");
    fs::write(&input, b"N\nq384\nQ256,24\nLO16,16,80,24\nP1\n")?;
    let mut ids = HashSet::new();
    for delay in [0, 1175, 1195, 1225] {
        thread::sleep(Duration::from_millis(delay));
        let job = submit(&paths, &input, "follow")?;
        assert!(job.transport_complete);
        assert!(ids.insert(job.id));
    }
    drain(&paths)?;
    assert_eq!(store.jobs(100)?.len(), 4);
    for id in ids {
        let job = store.job(&id)?;
        assert_eq!(job.state, JobState::Saved);
        assert_eq!(job.attempts, 1);
    }
    assert_eq!(fs::read_dir(store.settings()?.output_dir)?.count(), 4);
    Ok(())
}

/// An ordinary history query or file export must not depend on a running
/// print system. An explicit offline refresh still detects the environment.
#[cfg(unix)]
#[test]
fn a_local_profile_probes_the_system_only_on_request() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir()?;
    let paths = AppPaths::new(temp.path().join("profile"))?;
    Store::open(paths.clone())?.save_settings(&Settings {
        output_dir: temp.path().join("out"),
        ..Default::default()
    })?;
    let probe = temp.path().join("lpstat");
    let marker = temp.path().join("probed");
    fs::write(&probe, "#!/bin/sh\n: > \"$PROBE_MARKER\"\nexit 1\n")?;
    fs::set_permissions(&probe, fs::Permissions::from_mode(0o700))?;
    let run = |args: &[&str]| -> Result<()> {
        let result = command(&paths)
            .env("PATH", temp.path())
            .env("PROBE_MARKER", &marker)
            .args(args)
            .output()?;
        ensure!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        Ok(())
    };
    run(&["history"])?;
    run(&["test-print", "--wait"])?;
    drain(&paths)?;
    assert!(!marker.exists());
    run(&["refresh"])?;
    assert!(marker.is_file());
    assert!(DataOwner::acquire(&paths).is_ok());
    Ok(())
}

#[test]
fn local_watch_streams_a_final_result_then_allows_idle_exit() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let paths = AppPaths::new(temp.path().join("local"))?;
    let store = Store::open(paths.clone())?;
    store.save_settings(&Settings {
        output_dir: temp.path().join("out"),
        ..Default::default()
    })?;
    let file = temp.path().join("watch.zpl");
    fs::write(&file, b"^XA^PW160^LL100^FO4,4^GB8,8,2^FS^PQ20^XZ")?;
    // Keep an existing attempt alive until the first streamed snapshot.
    // A small job can otherwise drain before the next CLI process starts.
    let mut job = store.import_zpl(&file, "watch", "test")?;
    store.claim(&mut job)?;
    let previous = labelize_printer_core::delivery::JobLock::acquire(&paths, &job.id)?;
    let mut runner = command(&paths).arg("run").spawn()?;
    let deadline = Instant::now() + Duration::from_secs(60);
    while ipc::request(&paths, Request::Status).is_err() {
        ensure!(
            Instant::now() < deadline && runner.try_wait()?.is_none(),
            "Runner unavailable"
        );
        thread::sleep(Duration::from_millis(25));
    }
    // Write to a file so a slow reader cannot block the subprocess pipe.
    let log = temp.path().join("snapshots");
    let mut watcher = command(&paths)
        .arg("watch")
        .stdout(fs::File::create(&log)?)
        .spawn()?;
    while fs::metadata(&log)?.len() == 0 {
        ensure!(
            Instant::now() < deadline && watcher.try_wait()?.is_none(),
            "No live watch snapshot"
        );
        thread::sleep(Duration::from_millis(25));
    }
    drop(previous);
    loop {
        if let Some(status) = watcher.try_wait()? {
            ensure!(status.success(), "watch failed: {status}");
            break;
        }
        if Instant::now() >= deadline {
            let _ = watcher.kill();
            let _ = watcher.wait();
            anyhow::bail!("Watching local output prevented idle exit");
        }
        thread::sleep(Duration::from_millis(50));
    }
    let mut states = Vec::new();
    for line in fs::read_to_string(&log)?.lines() {
        let response: labelize_printer_core::Response = serde_json::from_str(line)?;
        let snapshot: Snapshot = response.decode()?;
        assert!(!snapshot.raw_listening && !snapshot.platform.ipp_running);
        let observed = snapshot.jobs.iter().find(|j| j.id == job.id).unwrap();
        states.push(observed.state);
    }
    assert_eq!(states.first(), Some(&JobState::Processing));
    assert_eq!(states.last(), Some(&JobState::Saved));
    drain(&paths)?;
    assert!(runner.wait()?.success());
    // Also cover a fast export that finished before watch could connect.
    let late = command(&paths).arg("watch").output()?;
    ensure!(
        late.status.success(),
        "{}",
        String::from_utf8_lossy(&late.stderr)
    );
    let response: labelize_printer_core::Response = serde_json::from_slice(&late.stdout)?;
    let snapshot: Snapshot = response.decode()?;
    assert!(!snapshot.raw_listening && !snapshot.platform.ipp_running);
    assert_eq!(snapshot.jobs.len(), 1);
    assert_eq!(snapshot.jobs[0].id, job.id);
    assert_eq!(snapshot.jobs[0].state, JobState::Saved);
    assert!(DataOwner::acquire(&paths).is_ok());
    Ok(())
}

#[cfg(unix)]
#[test]
fn long_temporary_directory_supports_offline_local_delivery() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let long = temp.path().join("long-directory-".repeat(9));
    fs::create_dir(&long)?;
    let paths = AppPaths::new(temp.path().join("data"))?;
    let store = Store::open(paths.clone())?;
    let settings = Settings {
        output_dir: temp.path().join("out"),
        ..Default::default()
    };
    store.save_settings(&settings)?;
    let source = temp.path().join("order.epl");
    fs::write(&source, b"N\nq384\nQ256,24\nLO10,10,80,24\nP1\n")?;
    let result = command(&paths)
        .env("TMPDIR", &long)
        .arg("submit")
        .arg(&source)
        .args(["--paper", "follow", "--wait"])
        .output()?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    drain(&paths)?;
    let jobs = store.jobs(2)?;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].state, JobState::Saved);
    assert_eq!(jobs[0].attempts, 1);
    assert_eq!(jobs[0].output_files.len(), 1);
    assert!(jobs[0].output_files[0].is_file());
    Ok(())
}

#[test]
fn early_exit_waits_for_a_concurrent_owner_but_not_the_full_timeout() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let paths = AppPaths::new(temp.path().join("data"))?;
    let store = Store::open(paths.clone())?;
    let owner = DataOwner::acquire(&paths)?;
    let input = temp.path().join("print.epl");
    fs::write(&input, b"N\nLO1,1,20,20\nP1\n")?;
    let mut child = command(&paths)
        .arg("submit")
        .arg(input)
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(20);
    while !fs::read_to_string(paths.root.join("daemon.log"))
        .unwrap_or_default()
        .contains("Another background instance owns")
    {
        ensure!(Instant::now() < deadline, "Expected a competing owner");
        thread::sleep(Duration::from_millis(50));
    }
    // A losing startup child must not fail the waiting client while the
    // owner could still be recovering its queue.
    thread::sleep(Duration::from_millis(400));
    assert!(child.try_wait()?.is_none());
    drop(owner);
    let result = child.wait_with_output()?;
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains("exited during startup"), "{error}");
    assert!(!store.has_active_jobs()?);
    Ok(())
}
