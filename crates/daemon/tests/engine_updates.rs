use anyhow::{ensure, Context, Result};
use labelize_printer_core::{
    engine::Client, ipc, AppPaths, JobRecord, JobState, Request, Settings, Snapshot, Store,
};
use std::{
    fs,
    io::Write,
    net::{Shutdown, TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

struct Service {
    child: Child,
    paths: AppPaths,
}
impl Drop for Service {
    fn drop(&mut self) {
        let _ = ipc::request(&self.paths, Request::Shutdown);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if self.child.try_wait().ok().flatten().is_some() {
                return;
            }
            thread::sleep(Duration::from_millis(25));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
fn port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[test]
fn engine_switch_keeps_raw_and_local_admission_open() -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let paths = AppPaths::new(temporary.path().join("data"))?;
    let settings = Settings {
        output_dir: temporary.path().join("output"),
        raw_port: port(),
        ipp_port: port(),
        autostart: false,
        ..Default::default()
    };
    Store::open(paths.clone())?.save_settings(&settings)?;
    let log = fs::File::create(temporary.path().join("daemon.log"))?;
    let child = Command::new(env!("CARGO_BIN_EXE_labelize-printer-daemon"))
        .arg("--data-dir")
        .arg(&paths.root)
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()?;
    let _service = Service {
        child,
        paths: paths.clone(),
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if ipc::request(&paths, Request::Status).is_ok() {
            break;
        }
        ensure!(Instant::now() < deadline, "Daemon did not start");
        thread::sleep(Duration::from_millis(50));
    }
    let reader = Client::new(&paths)?;
    let background = paths.clone();
    let (sent, result) = mpsc::channel();
    let activation = thread::spawn(move || {
        sent.send(
            ipc::request(&background, Request::RestoreBundledEngine)
                .and_then(|r| r.decode::<labelize_printer_core::engine::Status>())
                .map_err(|e| e.to_string()),
        )
        .unwrap();
    });
    assert!(result.recv_timeout(Duration::from_millis(150)).is_err());
    let source = temporary.path().join("input.zpl");
    fs::write(&source, b"^XA^FO8,8^FDLocal^FS^XZ")?;
    let local_paths = paths.clone();
    let (sent, submitted) = mpsc::channel();
    thread::spawn(move || {
        sent.send(
            ipc::request(
                &local_paths,
                Request::SubmitDocument {
                    path: source,
                    title: "During engine update".into(),
                    language: labelize_printer_core::document::DocumentKind::Zpl,
                    settings,
                    engine: None,
                },
            )
            .and_then(|r| r.decode::<JobRecord>())
            .map_err(|e| e.to_string()),
        )
        .unwrap();
    });
    let local = submitted
        .recv_timeout(Duration::from_secs(3))
        .context("Engine switch blocked local admission")?
        .map_err(anyhow::Error::msg)?;
    let raw_port = Store::open(paths.clone())?.settings()?.raw_port;
    let mut raw = TcpStream::connect(("127.0.0.1", raw_port))?;
    raw.write_all(b"^XA^FO8,8^FDRaw^FS^XZ")?;
    raw.shutdown(Shutdown::Write)?;
    drop(raw);
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let snapshot: Snapshot = ipc::request(&paths, Request::Status)?.decode()?;
        if snapshot.jobs.len() == 2 && snapshot.jobs.iter().all(|j| j.transport_complete) {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "RAW input was not spooled during activation"
        );
        thread::sleep(Duration::from_millis(50));
    }
    drop(reader);
    assert_eq!(
        result
            .recv_timeout(Duration::from_secs(15))?
            .map_err(anyhow::Error::msg)?
            .generation,
        1
    );
    activation.join().unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let snapshot: Snapshot = ipc::request(&paths, Request::Status)?.decode()?;
        ensure!(
            !snapshot.jobs.iter().any(|j| j.state == JobState::Failed),
            "Output failed: {:?}",
            snapshot.jobs
        );
        if snapshot.jobs.len() == 2 && snapshot.jobs.iter().all(|j| j.state == JobState::Saved) {
            assert!(snapshot
                .jobs
                .iter()
                .all(|j| j.engine.is_some() && j.output_files.iter().all(|p| p.is_file())));
            assert!(snapshot.jobs.iter().any(|j| j.id == local.id));
            break;
        }
        ensure!(Instant::now() < deadline, "Queued jobs did not resume");
        thread::sleep(Duration::from_millis(50));
    }
    // An explicit CLI data directory also selects the engine used for detection.
    let cli = Command::new(env!("CARGO_BIN_EXE_labelize-printer-daemon"))
        .env("LABELIZE_PRINTER_HOME", temporary.path().join("input.zpl"))
        .arg("--data-dir")
        .arg(&paths.root)
        .arg("submit")
        .arg(temporary.path().join("input.zpl"))
        .arg("--wait")
        .output()?;
    ensure!(
        cli.status.success(),
        "{}",
        String::from_utf8_lossy(&cli.stderr)
    );
    let submitted: JobRecord = serde_json::from_slice(&cli.stdout)?;
    assert_eq!(submitted.state, JobState::Saved);
    Ok(())
}
