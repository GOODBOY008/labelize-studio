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
            labelize_printer_core::control::engine_request(
                &background,
                &Request::RestoreBundledEngine,
            )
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
            labelize_printer_core::platform::request_work(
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

fn start_service(paths: &AppPaths) -> Result<Service> {
    let child = Command::new(env!("CARGO_BIN_EXE_labelize-printer-daemon"))
        .arg("--data-dir")
        .arg(&paths.root)
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()?;
    let service = Service {
        child,
        paths: paths.clone(),
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    while ipc::request(paths, Request::Status).is_err() {
        ensure!(Instant::now() < deadline, "Daemon did not start");
        thread::sleep(Duration::from_millis(50));
    }
    Ok(service)
}

fn finished(paths: &AppPaths, id: &str) -> Result<JobRecord> {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let job: JobRecord = ipc::request(paths, Request::Job { id: id.to_owned() })?.decode()?;
        if matches!(
            job.state,
            JobState::Saved | JobState::Failed | JobState::Cancelled | JobState::Held
        ) {
            return Ok(job);
        }
        ensure!(Instant::now() < deadline, "Job did not finish {job:?}");
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn warnings_release_the_worker_and_survive_restart_and_pagination() -> Result<()> {
    use labelize_printer_core::{
        document::DocumentKind, engine::protocol::PaperMode, Decision, HoldReason, JobFilter,
        JobList, PrintJobInput,
    };
    let temp = tempfile::tempdir()?;
    let paths = AppPaths::new(temp.path().join("studio"))?;
    let mut settings = Settings {
        output_dir: temp.path().join("outputs"),
        raw_port: port(),
        ipp_port: port(),
        autostart: false,
        ..Default::default()
    };
    while settings.raw_port == settings.ipp_port {
        settings.ipp_port = port();
    }
    let store = Store::open(paths.clone())?;
    store.save_settings(&settings)?;
    let service = start_service(&paths)?;
    settings.job_policy.paper = PaperMode::Fixed;
    let submit = |name: &str, bytes: &[u8]| -> Result<JobRecord> {
        let path = temp.path().join(name);
        fs::write(&path, bytes)?;
        ipc::request(
            &paths,
            Request::SubmitDocument {
                path,
                title: name.into(),
                language: DocumentKind::Epl,
                settings: settings.clone(),
                engine: None,
            },
        )?
        .decode()
    };
    let a = submit("Warning.epl", b"N\nQbad,24\nLO4,4,4,4\nP1\n")?;
    let b = submit("Exact.epl", b"N\nq384\nQ256,24\nLO4,4,4,4\nP1\n")?;
    let held = finished(&paths, &a.id)?;
    assert_eq!(held.lifecycle.hold, Some(HoldReason::Approval), "{held:?}");
    assert_eq!(
        store.job_report(&held.id, held.lifecycle.revision)?.pages[0].findings[0]
            .declaration
            .as_deref(),
        Some("Qbad,24")
    );
    assert!(held.output_files.is_empty());
    let ready = finished(&paths, &b.id)?;
    assert_eq!(ready.state, JobState::Saved, "{ready:?}");
    assert!(ready.output_files[0].is_file());
    let bad = submit("Truncated.epl", b"N\nQbad,24\nGW4,4,9,5,data\nP1\n")?;
    let failed = finished(&paths, &bad.id)?;
    assert_eq!(failed.state, JobState::Failed);
    assert!(store
        .decide(&bad.id, failed.lifecycle.revision, Decision::Approve)
        .is_err());
    assert_eq!(fs::read_dir(&settings.output_dir)?.count(), 1);
    drop(service);
    for _ in 0..105 {
        store.create(
            "Older",
            "test",
            PrintJobInput::Zpl {
                file: "unused".into(),
            },
            JobState::Cancelled,
        )?;
    }
    let _service = start_service(&paths)?;
    let status: Snapshot = ipc::request(&paths, Request::Status)?.decode()?;
    assert!(!status.jobs.iter().any(|job| job.id == a.id));
    assert_eq!(status.held_count, 1);
    let page: JobList = ipc::request(
        &paths,
        Request::Jobs {
            filter: JobFilter::Held,
            offset: 0,
        },
    )?
    .decode()?;
    assert_eq!(page.total, 1);
    assert_eq!(page.jobs[0], held);
    let report = held.review_preview(&paths, temp.path().join("preview"))?;
    assert_eq!(report.pages[0].width_mm, settings.width_mm);
    let approve = || {
        ipc::request(
            &paths,
            Request::DecideV2 {
                id: a.id.clone(),
                revision: held.lifecycle.revision,
                report_id: held.lifecycle.report.as_ref().unwrap().report_id.clone(),
                consent: labelize_printer_core::approval::Consent::Warnings,
            },
        )?
        .decode::<JobRecord>()
    };
    assert_eq!(approve()?.state, JobState::Queued);
    assert!(approve().is_err());
    let delivered = finished(&paths, &a.id)?;
    assert_eq!(delivered.state, JobState::Saved, "{delivered:?}");
    assert_eq!(delivered.attempts, 2);
    assert_eq!(fs::read_dir(&settings.output_dir)?.count(), 2);
    let c = submit("Cancel.epl", b"N\nQbad,24\nLO4,4,4,4\nP1\n")?;
    let pending = finished(&paths, &c.id)?;
    let cancelled = store.decide(&c.id, pending.lifecycle.revision, Decision::Cancel)?;
    assert_eq!(cancelled.state, JobState::Cancelled);
    assert!(store.retry(&c.id).is_err());
    assert_eq!(fs::read_dir(&settings.output_dir)?.count(), 2);
    Ok(())
}

#[test]
fn a_lost_submission_reply_cannot_admit_two_jobs_or_skip_review() -> Result<()> {
    use interprocess::local_socket::{prelude::*, Stream};
    use labelize_printer_core::{
        document::DocumentKind, engine::protocol::PaperMode, AuthenticatedRequest,
        DocumentSubmission, HoldReason,
    };
    let tmp = tempfile::tempdir()?;
    let paths = AppPaths::new(tmp.path().join("profile"))?;
    let mut settings = Settings {
        output_dir: tmp.path().join("output"),
        raw_port: port(),
        ipp_port: port(),
        autostart: false,
        ..Default::default()
    };
    while settings.raw_port == settings.ipp_port {
        settings.ipp_port = port();
    }
    let store = Store::open(paths.clone())?;
    store.save_settings(&settings)?;
    let _service = start_service(&paths)?;
    let engine = Client::new(&paths)?.identity.clone();
    settings.job_policy.paper = PaperMode::Fixed;
    let mut submission = DocumentSubmission {
        bound_design: None,
        id: uuid::Uuid::new_v4().to_string(),
        title: "Lost reply".into(),
        language: DocumentKind::Epl,
        settings,
        engine: engine.clone(),
        input_sha256: String::new(),
        approval: None,
        confirmation: None,
    };
    submission.stage(&paths, |input| {
        fs::write(input, b"N\nQbad,24\nLO4,4,4,4\nP1\n")?;
        Ok(engine)
    })?;
    let mut stream = Stream::connect(ipc::endpoint(&paths)?)?;
    ipc::write_json(
        &mut stream,
        &AuthenticatedRequest {
            token: paths.token()?,
            request: Request::SubmitDocumentV2 {
                submission: Box::new(submission.clone()),
            },
        },
    )?;
    // The client disappears without reading a byte of the reply.
    drop(stream);
    let deadline = Instant::now() + Duration::from_secs(30);
    while store.job(&submission.id).is_err() {
        ensure!(Instant::now() < deadline, "Submission was not persisted");
        thread::sleep(Duration::from_millis(50));
    }
    let held = finished(&paths, &submission.id)?;
    assert_eq!(held.lifecycle.hold, Some(HoldReason::Approval));
    assert_eq!(submission.send(&paths)?, held);
    assert_eq!(store.jobs(10)?.len(), 1);
    assert!(!submission.input_path(&paths)?.exists());
    let _: JobRecord = ipc::request(
        &paths,
        Request::DecideV2 {
            id: held.id.clone(),
            revision: held.lifecycle.revision,
            report_id: held.lifecycle.report.as_ref().unwrap().report_id.clone(),
            consent: labelize_printer_core::approval::Consent::Warnings,
        },
    )?
    .decode()?;
    let saved = finished(&paths, &held.id)?;
    assert_eq!(saved.state, JobState::Saved);
    assert_eq!(saved.output_files.len(), 1);
    assert_eq!(fs::read_dir(saved.settings.output_dir)?.count(), 1);
    assert_eq!(store.jobs(10)?.len(), 1);
    Ok(())
}

#[test]
fn scheduler_revisits_a_surviving_worker_without_interrupting_live_reception() -> Result<()> {
    use labelize_printer_core::{delivery::JobLock, PrintJobInput};
    let tmp = tempfile::tempdir()?;
    let paths = AppPaths::new(tmp.path().join("state"))?;
    let store = Store::open(paths.clone())?;
    let mut settings = Settings {
        output_dir: tmp.path().join("out"),
        autostart: false,
        raw_port: port(),
        ipp_port: port(),
        ..Default::default()
    };
    while settings.raw_port == settings.ipp_port {
        settings.ipp_port = port();
    }
    store.save_settings(&settings)?;
    let source = tmp.path().join("queue.zpl");
    fs::write(&source, b"^XA^FO4,4^GB10,10,2^FS^XZ")?;
    let mut abandoned = store.import_zpl(&source, "previous", "test")?;
    store.claim(&mut abandoned)?;
    let previous = JobLock::acquire(&paths, &abandoned.id)?;
    let _service = start_service(&paths)?;
    let receiving = store.create(
        "live",
        "test",
        PrintJobInput::Zpl {
            file: "input.zpl".into(),
        },
        JobState::Receiving,
    )?;
    let later = store.import_zpl(&source, "later", "test")?;
    assert_eq!(finished(&paths, &later.id)?.state, JobState::Saved);
    assert_eq!(store.job(&abandoned.id)?.state, JobState::Processing);
    drop(previous);
    let deadline = Instant::now() + Duration::from_secs(10);
    while store.job(&abandoned.id)?.lifecycle.revision == abandoned.lifecycle.revision {
        ensure!(
            Instant::now() < deadline,
            "Released attempt was never revisited"
        );
        thread::sleep(Duration::from_millis(50));
    }
    let recovered = finished(&paths, &abandoned.id)?;
    assert_eq!(recovered.state, JobState::Saved, "{recovered:?}");
    assert_eq!(recovered.attempts, 2);
    assert_eq!(fs::read_dir(&settings.output_dir)?.count(), 2);
    assert_eq!(store.job(&receiving.id)?.state, JobState::Receiving);
    store.transition(&receiving.id, JobState::Failed, Some("Test stopped".into()))?;
    assert!(!store.has_active_jobs()?);
    Ok(())
}

#[test]
fn engine_commands_cross_an_idle_shutdown_without_replaying_activation() -> Result<()> {
    use labelize_printer_core::{control, platform};
    let home = tempfile::tempdir()?;
    let paths = AppPaths::new(home.path().join("profile"))?;
    let child = Command::new(env!("CARGO_BIN_EXE_labelize-printer-daemon"))
        .arg("--data-dir")
        .arg(&paths.root)
        .arg("run")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()?;
    let mut service = Service {
        child,
        paths: paths.clone(),
    };
    let ready = Instant::now() + Duration::from_secs(30);
    while ipc::request(&paths, Request::Status).is_err() {
        ensure!(Instant::now() < ready, "Local runner did not start");
        thread::sleep(Duration::from_millis(25));
    }
    // Hold the startup lock past the idle deadline. The pending command
    // competes with the last accept; either owner may handle it, only once.
    let lock = platform::startup_lock(&paths)?;
    fs2::FileExt::lock_exclusive(&lock)?;
    thread::sleep(Duration::from_millis(1300));
    let active = paths.clone();
    let change =
        thread::spawn(move || control::engine_request(&active, &Request::RestoreBundledEngine));
    thread::sleep(Duration::from_millis(50));
    assert!(service.child.try_wait()?.is_none());
    drop(lock);
    assert_eq!(change.join().unwrap()?.generation, 1);
    let end = Instant::now() + Duration::from_secs(15);
    while service.child.try_wait()?.is_none() {
        ensure!(
            Instant::now() < end,
            "Idle engine check kept scheduler alive"
        );
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        control::engine_request(&paths, &Request::EngineStatus)?.generation,
        1
    );
    Ok(())
}

#[test]
fn missing_barcode_holds_the_whole_job_and_requires_a_specific_current_decision() -> Result<()> {
    use labelize_printer_core::{
        approval::Consent,
        document::DocumentKind,
        engine::protocol::{JobReportV2, PaperMode},
        Decision, HoldReason, JobFilter, JobList, OutputFormat, PrintJobInput,
    };
    let temp = tempfile::tempdir()?;
    let paths = AppPaths::new(temp.path().join("profile"))?;
    let mut settings = Settings {
        output_dir: temp.path().join("printed"),
        format: OutputFormat::Png,
        raw_port: port(),
        ipp_port: port(),
        autostart: false,
        width_mm: 60.,
        height_mm: 40.,
        ..Default::default()
    };
    while settings.ipp_port == settings.raw_port {
        settings.ipp_port = port();
    }
    settings.job_policy.paper = PaperMode::Fixed;
    let engine = Client::new(&paths)?.identity;
    let store = Store::open(paths.clone())?.with_engine(Some(engine));
    store.save_settings(&settings)?;
    let submit = |title: &str, data: &[u8]| -> Result<JobRecord> {
        let file = temp.path().join(title);
        fs::write(&file, data)?;
        let job = store.import_document(&file, title, DocumentKind::Epl, settings.clone())?;
        assert!(job.requires_diagnostics_v3());
        Ok(job)
    };
    let first = "N\nq640\nQ320,24\nLO10,10,80,24\nP1\n";
    let missing = "N\nQbad,24\nQ320,24\nLO10,10,80,24\nB520,30,0,1,2,2,50,N,\"A123\"\nP1\n";
    let a = submit(
        "a.epl",
        format!("{first}{missing}{}", first.repeat(18)).as_bytes(),
    )?;
    let b = submit("b.epl", first.as_bytes())?;
    let service = start_service(&paths)?;
    let held = finished(&paths, &a.id)?;
    assert_eq!(held.lifecycle.hold, Some(HoldReason::Approval), "{held:?}");
    assert!(held.lifecycle.warnings.is_empty() && held.lifecycle.approval.is_none());
    assert!(
        held.output_files.is_empty() && !held.destination()?.exists() && !held.staging()?.exists()
    );
    let reference = held.lifecycle.report.as_ref().unwrap();
    assert_eq!(reference.pages, 20);
    assert_eq!(
        (reference.summary.info, reference.summary.outside_barcodes),
        (19, 1)
    );
    let detail: JobReportV2 = ipc::request(
        &paths,
        Request::JobReport {
            id: held.id.clone(),
            revision: held.lifecycle.revision,
        },
    )?
    .decode()?;
    assert_eq!(
        detail.pages[1].findings[0].declaration.as_deref(),
        Some("Qbad,24")
    );
    assert_eq!(detail.pages[1].summary.outside_barcodes, 1);
    assert_eq!(detail.report_id, reference.report_id);
    let saved = finished(&paths, &b.id)?;
    assert_eq!(saved.state, JobState::Saved, "{saved:?}");
    assert_eq!(saved.lifecycle.report.unwrap().summary.info, 1);
    assert_eq!(fs::read_dir(&settings.output_dir)?.count(), 1);
    drop(service);
    for _ in 0..105 {
        store.create(
            "Recent",
            "test",
            PrintJobInput::Zpl {
                file: "unused".into(),
            },
            JobState::Cancelled,
        )?;
    }
    let _service = start_service(&paths)?;
    let list: JobList = ipc::request(
        &paths,
        Request::Jobs {
            filter: JobFilter::Held,
            offset: 0,
        },
    )?
    .decode()?;
    assert_eq!(list.jobs, vec![held.clone()]);
    assert!(!serde_json::to_string(&list)?.contains("Qbad,24"));
    let preview = held.review_preview(&paths, temp.path().join("review-preview"))?;
    assert_eq!(preview.pages.len(), 20);
    assert!(store.retry(&held.id).is_err());
    let rev = held.lifecycle.revision;
    assert!(store.decide(&held.id, rev, Decision::Approve).is_err());
    let approve = |id: &str, revision, consent| -> Result<JobRecord> {
        ipc::request(
            &paths,
            Request::DecideV2 {
                id: held.id.clone(),
                revision,
                report_id: id.into(),
                consent,
            },
        )?
        .decode()
    };
    assert!(approve(&detail.report_id, rev, Consent::Warnings).is_err());
    assert!(approve(&"a".repeat(64), rev, Consent::MissingBarcodes).is_err());
    assert!(approve(&detail.report_id, rev - 1, Consent::MissingBarcodes).is_err());
    assert_eq!(store.job(&held.id)?, held);
    approve(&detail.report_id, rev, Consent::MissingBarcodes)?;
    assert!(approve(&detail.report_id, rev, Consent::MissingBarcodes).is_err());
    let delivered = finished(&paths, &a.id)?;
    assert_eq!(delivered.state, JobState::Saved, "{delivered:?}");
    assert_eq!(delivered.output_files.len(), 20);
    assert_eq!(delivered.lifecycle.decisions.len(), 1);
    assert_eq!(
        delivered.lifecycle.decisions[0]
            .confirmation
            .as_ref()
            .unwrap()
            .consent,
        Consent::MissingBarcodes
    );
    assert_eq!(fs::read_dir(&settings.output_dir)?.count(), 2);
    Ok(())
}

#[test]
fn reviewed_submission_binds_only_this_uuid_destination_and_generation() -> Result<()> {
    use labelize_printer_core::{
        approval::{Confirmation, Consent},
        document::DocumentKind,
        engine::protocol::{JobOutput, JobRequestV2, PaperMode},
        DocumentSubmission, OutputFormat,
    };
    let tmp = tempfile::tempdir()?;
    let paths = AppPaths::new(tmp.path().join("state"))?;
    let store = Store::open(paths.clone())?;
    let client = Client::new(&paths)?;
    let mut settings = Settings {
        output_dir: tmp.path().join("result"),
        format: OutputFormat::Png,
        width_mm: 60.,
        height_mm: 40.,
        ..Default::default()
    };
    settings.job_policy.paper = PaperMode::Fixed;
    settings.job_policy.clock_unix_ms = Some(1700000000123);
    let data = b"N\nq480\nQ320,24\nB520,30,0,1,2,2,50,N,\"A123\"\nP1\n";
    let input = tmp.path().join("job.epl");
    fs::write(&input, data)?;
    let inspect = client.job_v4(
        &JobRequestV2 {
            input,
            kind: DocumentKind::Epl,
            directory: tmp.path().join("scratch"),
            output: JobOutput::Inspect,
            expected_report_id: None,
            settings: settings.clone(),
        },
        None,
    )?;
    let report = inspect.report()?;
    let id = uuid::Uuid::new_v4().to_string();
    assert!(Confirmation::for_report(&id, 0, &settings, report, Consent::Warnings).is_err());
    use labelize_printer_core::approval::TemplateBinding;
    let binding = TemplateBinding::new(b"template", b"record");
    let bound = |evidence| {
        Confirmation::for_input(
            &id,
            0,
            &settings,
            report,
            Consent::MissingBarcodes,
            Some(evidence),
        )
    };
    let proof = bound(binding.clone())?;
    // Equal filled bytes are not authority to reuse a different input's review.
    assert_ne!(
        proof.key,
        bound(TemplateBinding::new(b"different", b"record"))?.key
    );
    assert_ne!(
        proof.key,
        bound(TemplateBinding::new(b"template", b"different"))?.key
    );
    assert_ne!(
        proof.key,
        Confirmation::for_report(&id, 0, &settings, report, Consent::MissingBarcodes)?.key
    );
    assert_ne!(
        proof.key,
        Confirmation::for_input(
            &id,
            1,
            &settings,
            report,
            Consent::MissingBarcodes,
            Some(binding.clone())
        )?
        .key
    );
    let mut req = DocumentSubmission {
        bound_design: None,
        id: id.clone(),
        title: "Export".into(),
        language: DocumentKind::Epl,
        settings: settings.clone(),
        engine: client.identity.clone(),
        input_sha256: report.input_sha256.clone(),
        approval: None,
        confirmation: Some(proof),
    };
    req.stage(&paths, |dest| {
        fs::write(dest, data)?;
        Ok(client.identity.clone())
    })?;
    let mut stale = req.clone();
    stale.confirmation.as_mut().unwrap().template =
        Some(TemplateBinding::new(b"template", b"different"));
    assert!(store.accept_v4(&stale).is_err());
    let mut wrong = req.clone();
    wrong.settings.output_dir = tmp.path().join("other");
    assert!(store.accept_v4(&wrong).is_err());
    assert!(store.accept_document(&req).is_err());
    assert!(store.accept_v3(&req).is_err());
    let accepted = store.accept_v4(&req)?;
    assert!(accepted.requires_diagnostics_v4());
    assert_eq!(accepted.lifecycle.template.as_ref(), Some(&binding));
    assert!(accepted.requires_diagnostics_v3());
    assert_eq!(store.accept_v4(&req)?, accepted);
    assert!(store.accept_v4(&wrong).is_err());
    let receipt = labelize_printer_core::output::render_job(&paths, &accepted)?;
    assert_eq!(receipt.files.len(), 1);
    let acknowledged = store.accept_v4(&req)?;
    assert_eq!(acknowledged.state, JobState::Saved);
    assert_eq!(acknowledged.lifecycle.decisions.len(), 1);
    assert_eq!(store.jobs(10)?.len(), 1);
    assert_eq!(fs::read_dir(&settings.output_dir)?.count(), 1);
    Ok(())
}

#[test]
fn damage_waits_without_blocking_following_jobs_or_reusing_a_decision() -> Result<()> {
    use labelize_printer_core::{
        approval::Consent, document::DocumentKind, Decision, HoldReason, OutputFormat,
    };
    let temp = tempfile::tempdir()?;
    let paths = AppPaths::new(temp.path().join("profile"))?;
    let settings = Settings {
        output_dir: temp.path().join("exports"),
        format: OutputFormat::Png,
        width_mm: 60.,
        height_mm: 40.,
        autostart: false,
        ..Default::default()
    };
    let store = Store::open(paths.clone())?.with_engine(Some(Client::new(&paths)?.identity));
    store.save_settings(&settings)?;
    let submit = |name: &str, bytes: &[u8]| -> Result<JobRecord> {
        let file = temp.path().join(name);
        fs::write(&file, bytes)?;
        store.import_document(&file, name, DocumentKind::Epl, settings.clone())
    };
    let risk = b"N\nB60,60,0,1,2,4,40,N,\"ABC123\"\nLO80,60,20,20\nP1\n";
    let clean = b"N\nB60,60,0,1,2,4,40,N,\"ABC123\"\nP1\n";
    let missing = b"N\nB520,60,0,1,2,4,40,N,\"ABC123\"\nP1\n";
    let a = submit("first.epl", risk)?;
    let b = submit("next.epl", clean)?;
    let mixed = submit("both.epl", &[risk.as_slice(), missing.as_slice()].concat())?;
    let cancel = submit("cancel.epl", risk)?;
    let altered = submit("changed.epl", risk)?;
    let service = start_service(&paths)?;
    let a = finished(&paths, &a.id)?;
    let b = finished(&paths, &b.id)?;
    let mixed = finished(&paths, &mixed.id)?;
    let cancel = finished(&paths, &cancel.id)?;
    let altered = finished(&paths, &altered.id)?;
    assert_eq!(b.state, JobState::Saved);
    for j in [&a, &cancel, &mixed, &altered] {
        assert!(j.requires_diagnostics_v4());
        assert_eq!(j.lifecycle.hold, Some(HoldReason::Approval));
        assert!(j.output_files.is_empty() && !j.destination()?.exists() && !j.staging()?.exists());
    }
    assert_eq!(fs::read_dir(&settings.output_dir)?.count(), 1);
    drop(service);
    let _restarted = start_service(&paths)?;
    let detail = |job: &JobRecord| store.job_report(&job.id, job.lifecycle.revision);
    assert_eq!(store.job(&a.id)?, a);
    assert_eq!(
        a.review_preview(&paths, temp.path().join("preview"))?
            .pages
            .len(),
        1
    );
    let approve = |j: &JobRecord, consent| -> Result<JobRecord> {
        ipc::request(
            &paths,
            Request::DecideV2 {
                id: j.id.clone(),
                revision: j.lifecycle.revision,
                report_id: detail(j)?.report_id,
                consent,
            },
        )?
        .decode()
    };
    assert_eq!(detail(&a)?.required_consent(), Consent::DamagedBarcodes);
    assert_eq!(
        detail(&mixed)?.required_consent(),
        Consent::MissingAndDamagedBarcodes
    );
    assert_eq!(
        a.lifecycle
            .report
            .as_ref()
            .unwrap()
            .quality
            .unwrap()
            .affected_pages,
        1
    );
    for j in [&a, &mixed] {
        assert!(approve(j, Consent::Warnings).is_err());
        assert!(approve(j, Consent::MissingBarcodes).is_err());
        assert!(store
            .decide(&j.id, j.lifecycle.revision, Decision::Approve)
            .is_err());
    }
    assert!(approve(&mixed, Consent::DamagedBarcodes).is_err());
    let (source, _) = altered.label_input(&paths)?.unwrap();
    fs::write(source, clean)?;
    assert!(approve(&altered, Consent::DamagedBarcodes).is_err());
    store.decide(&cancel.id, cancel.lifecycle.revision, Decision::Cancel)?;
    assert!(approve(&cancel, Consent::DamagedBarcodes).is_err());
    for (job, consent) in [
        (&a, Consent::DamagedBarcodes),
        (&mixed, Consent::MissingAndDamagedBarcodes),
    ] {
        approve(job, consent)?;
        assert!(approve(job, consent).is_err());
        let saved = finished(&paths, &job.id)?;
        assert_eq!(saved.state, JobState::Saved, "{saved:?}");
        assert_eq!(saved.lifecycle.decisions.len(), 1);
        let proof = saved.lifecycle.confirmation.unwrap();
        assert_eq!((proof.consent, proof.policy_version), (consent, 4));
    }
    assert_eq!(fs::read_dir(&settings.output_dir)?.count(), 3);
    assert_eq!(store.job(&cancel.id)?.state, JobState::Cancelled);
    assert!(store.job(&altered.id)?.output_files.is_empty());
    Ok(())
}
