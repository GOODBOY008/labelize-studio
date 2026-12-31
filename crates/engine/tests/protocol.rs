//! Real-process contract and cross-process lease regressions for an unchanged host.
use anyhow::{Context, Result};
use labelize_printer_core::{
    engine::{
        self,
        protocol::{Envelope, Operation, PROTOCOL},
        Client, Installed,
    },
    paths::atomic_write,
    AppPaths,
};
use std::{
    fs,
    sync::{atomic::AtomicBool, mpsc},
    thread,
    time::Duration,
};

// Match distributable packages rather than archiving hundreds of MiB of ELF
// debug sections. Keep the application's original bundled executable untouched.
fn distribution_binary() -> &'static std::path::Path {
    static FIXTURE: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    let directory = FIXTURE.get_or_init(|| {
        let directory = tempfile::tempdir().unwrap();
        let binary = directory.path().join(engine::BINARY);
        fs::copy(env!("CARGO_BIN_EXE_labelize-studio-engine"), &binary).unwrap();
        #[cfg(unix)]
        if cfg!(debug_assertions) {
            assert!(std::process::Command::new("strip")
                .arg("-S")
                .arg(&binary)
                .status()
                .unwrap()
                .success());
            #[cfg(target_os = "macos")]
            assert!(std::process::Command::new("codesign")
                .args(["--force", "--sign", "-"])
                .arg(&binary)
                .status()
                .unwrap()
                .success());
        }
        directory
    });
    // The single binary path has the lifetime of the process-wide fixture.
    static BINARY: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    BINARY
        .get_or_init(|| directory.path().join(engine::BINARY))
        .as_path()
}

fn install_copy(paths: &AppPaths) -> Installed {
    let binary = distribution_binary();
    let installed = Installed {
        identity: engine::inspect(binary).unwrap(),
        binary_sha256: engine::hash(binary).unwrap(),
    };
    let directory = engine::package_dir(paths, &installed.identity);
    fs::create_dir_all(&directory).unwrap();
    fs::copy(binary, directory.join(engine::BINARY)).unwrap();
    atomic_write(
        &directory.join("installed.json"),
        &serde_json::to_vec(&installed).unwrap(),
    )
    .unwrap();
    installed
}

#[test]
fn actual_engine_health_and_unknown_protocol_are_checked() {
    let binary = distribution_binary();
    let identity = engine::health_check(binary, &AtomicBool::new(false)).unwrap();
    assert_eq!(identity.protocol, PROTOCOL);
    assert_eq!(identity.labelize_version, labelize::VERSION);
    let temp = tempfile::tempdir().unwrap();
    let request = temp.path().join("request.json");
    let response = temp.path().join("response.json");
    let envelope = Envelope {
        protocol: PROTOCOL + 1,
        device_feedback: None,
        operation: Operation::Detect {
            input: temp.path().join("missing"),
            source_name: "label.zpl".into(),
        },
    };
    fs::write(&request, serde_json::to_vec(&envelope).unwrap()).unwrap();
    let output = std::process::Command::new(binary)
        .args(["run", "--request"])
        .arg(request)
        .arg("--response")
        .arg(&response)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!response.exists());
    assert!(String::from_utf8_lossy(&output.stderr).contains("protocol"));
}

#[test]
fn activation_waits_for_readers_and_resumes_new_work() -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let paths = AppPaths::new(temporary.path().join("data"))?;
    let installed = install_copy(&paths);
    let reader = Client::new(&paths)?;
    let before = engine::status(&paths)?;
    let (done, result) = mpsc::channel();
    let background = paths.clone();
    let package = installed.identity.package_id();
    let worker = thread::spawn(move || {
        done.send(engine::activate(&background, Some(&package)).map_err(|e| e.to_string()))
            .unwrap();
    });
    assert!(result.recv_timeout(Duration::from_millis(150)).is_err());
    // The receiving/status path does not wait on the render barrier.
    assert_eq!(engine::status(&paths)?.generation, 0);
    drop(reader);
    let status = result
        .recv_timeout(Duration::from_secs(15))?
        .map_err(anyhow::Error::msg)?;
    assert_eq!(status.generation, 1);
    assert!(!before.is_current(&paths));
    assert!(status.is_current(&paths));
    assert!(status.rollback_available);
    assert_eq!(Client::new(&paths)?.identity, installed.identity);
    worker.join().unwrap();
    assert_eq!(
        engine::activate(&paths, Some(&installed.identity.package_id()))?.generation,
        1,
        "Repeating activation must preserve the previous selection"
    );
    assert_eq!(engine::rollback(&paths)?.generation, 2);
    Ok(())
}

#[test]
fn damaged_active_engine_falls_back_and_installation_lock_is_shared() -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let paths = AppPaths::new(temporary.path().join("data"))?;
    let installed = install_copy(&paths);
    let original = engine::activate(&paths, Some(&installed.identity.package_id()))?;
    let mut monitor = engine::StatusCache::default();
    assert_eq!(monitor.status(&paths, Some(&original.identity))?, original);
    fs::write(
        engine::package_dir(&paths, &installed.identity).join(engine::BINARY),
        b"damaged executable",
    )?;
    let fallback = engine::status(&paths)?;
    assert_eq!(monitor.status(&paths, Some(&original.identity))?, fallback);
    assert_eq!(fallback.identity, original.identity);
    assert!(fallback.recovery.as_deref().unwrap().contains("checksum"));
    assert!(Client::new(&paths)?.recovery.is_some());
    let _installer = engine::installation_lock(&paths)?;
    assert!(engine::activate(&paths, None).is_err());
    Ok(())
}

#[test]
fn finished_download_cannot_override_a_later_engine_selection() -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let paths = AppPaths::new(temporary.path().join("data"))?;
    let offered_at = engine::status(&paths)?.generation;
    let staged = install_copy(&paths).identity.package_id();
    let selected = engine::activate(&paths, None)?;
    assert!(engine::activate_if_current(&paths, Some(&staged), Some(offered_at)).is_err());
    assert_eq!(engine::status(&paths)?, selected);
    assert!(engine::state(&paths)?.active.is_none());

    let updated = engine::activate_if_current(&paths, Some(&staged), Some(selected.generation))?;
    assert_eq!(updated.generation, selected.generation + 1);
    Ok(())
}

#[test]
fn cancelled_request_reaps_the_renderer_and_releases_the_lease() -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let paths = AppPaths::new(temporary.path().join("data"))?;
    let client = Client::new(&paths)?;
    let error = client
        .call(
            Operation::Detect {
                input: temporary.path().join("missing"),
                source_name: "label.zpl".into(),
            },
            Some(&AtomicBool::new(true)),
        )
        .unwrap_err();
    assert!(error.to_string().contains("cancelled"));
    drop(client);
    assert_eq!(engine::activate(&paths, None)?.generation, 1);
    Ok(())
}

#[test]
fn v1_wire_fixture_is_still_understood_and_contains_no_database_contract() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let paths = AppPaths::new(temp.path().join("data"))?;
    let input = temp.path().join("input.zpl");
    fs::write(&input, b"^XA^FO8,8^FDHello^FS^XZ")?;
    let fixture = serde_json::json!({"protocol":1,"operation":{"operation":"detect","input":input,"source_name":"label.zpl"}});
    let decoded: Envelope = serde_json::from_value(fixture)?;
    let client = Client::new(&paths)?;
    assert_eq!(
        client.call(decoded.operation, None)?,
        serde_json::json!("zpl")
    );
    assert!(!paths.database().exists());
    Ok(())
}

#[test]
fn verified_package_installs_renders_and_rolls_back_without_replacing_the_host() -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let paths = AppPaths::new(temporary.path().join("data"))?;
    let binary = distribution_binary();
    let installed = Installed {
        identity: engine::inspect(binary)?,
        binary_sha256: engine::hash(binary)?,
    };
    let archive = temporary.path().join("engine.tar.gz");
    let gzip =
        flate2::write::GzEncoder::new(fs::File::create(&archive)?, flate2::Compression::default());
    let mut bundle = tar::Builder::new(gzip);
    bundle.sparse(false);
    bundle.append_path_with_name(binary, engine::BINARY)?;
    let metadata = serde_json::to_vec(&installed)?;
    let mut header = tar::Header::new_gnu();
    header.set_size(metadata.len() as u64);
    header.set_mode(0o600);
    header.set_cksum();
    bundle.append_data(&mut header, "engine.json", &metadata[..])?;
    bundle.into_inner()?.finish()?;
    let cancel = AtomicBool::new(false);
    assert!(labelize_printer_updater::engine::install_archive(
        &paths,
        &archive,
        &"0".repeat(64),
        &installed,
        &cancel
    )
    .is_err());
    assert_eq!(engine::status(&paths)?.generation, 0);
    let package = labelize_printer_updater::engine::install_archive(
        &paths,
        &archive,
        &engine::hash(&archive)?,
        &installed,
        &cancel,
    )?;
    assert_eq!(
        engine::status(&paths)?.generation,
        0,
        "Staging must not activate the engine"
    );
    engine::activate(&paths, Some(&package))?;
    let client = Client::new(&paths)?;
    let design = labelize_printer_core::design::DesignDocument::default();
    assert!(client
        .design_zpl(&serde_json::to_vec(&design)?, 8)?
        .starts_with("^XA"));
    drop(client);
    assert_eq!(engine::rollback(&paths)?.generation, 2);
    assert_eq!(
        engine::hash(binary)?,
        installed.binary_sha256,
        "Installing an engine must not replace the bundled binary"
    );
    Ok(())
}

#[test]
#[ignore = "Requires the package generated by scripts/engine/release.py"]
fn published_archive_round_trip() -> Result<()> {
    let bundled = engine::inspect(&engine::bundled_binary()?)?;
    let archive = std::path::PathBuf::from(std::env::var("LABELIZE_ENGINE_PACKAGE")?);
    let archive = if archive.is_absolute() {
        archive
    } else {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(archive)
    };
    let manifest = archive
        .parent()
        .context("Missing package directory")?
        .join(format!("engine-{}.json", engine::protocol::target()));
    let expected: Installed = serde_json::from_slice(&fs::read(manifest)?)?;
    let temporary = tempfile::tempdir()?;
    let paths = AppPaths::new(temporary.path().join("data"))?;
    let package = labelize_printer_updater::engine::install_archive(
        &paths,
        &archive,
        &engine::hash(&archive)?,
        &expected,
        &AtomicBool::new(false),
    )?;
    let status = engine::activate(&paths, Some(&package))?;
    assert_eq!(status.identity, expected.identity);
    assert_eq!(
        engine::activate(&paths, Some(&package))?.generation,
        status.generation
    );
    assert_eq!(engine::activate(&paths, None)?.identity, bundled);
    Ok(())
}

#[test]
fn explicit_bundled_selection_takes_precedence_over_previous_downloads() -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let paths = AppPaths::new(temporary.path().join("data"))?;
    let bundled = engine::inspect(&engine::bundled_binary()?)?;
    let mut previous = install_copy(&paths);
    previous.identity.revision += 100;
    let state = engine::State {
        active: None,
        previous: Some(previous),
        generation: 7,
    };
    atomic_write(
        &engine::root(&paths).join("active.json"),
        &serde_json::to_vec(&state)?,
    )?;
    let status = engine::status_from_metadata(&paths, Some(&bundled))?;
    assert_eq!(status.identity, bundled);
    assert!(status.recovery.is_none());
    let client = Client::new(&paths)?;
    assert_eq!(client.identity, bundled);
    assert!(client.recovery.is_none());
    Ok(())
}

#[test]
fn host_facades_preserve_native_scaling_templates_and_empty_file_detection() -> Result<()> {
    use labelize_printer_core::{design as host, document::DocumentKind, RenderMode};
    let temporary = tempfile::tempdir()?;
    let paths = AppPaths::new(temporary.path().join("data"))?;
    let client = Client::new(&paths)?;
    let bytes = include_bytes!("../../../examples/print-templates/shipping.labelize.json");
    let host: host::DesignDocument = serde_json::from_slice(bytes)?;
    let native: labelize_studio_engine::design::DesignDocument = serde_json::from_slice(bytes)?;
    client.scope(|| {
        assert_eq!(
            DocumentKind::detect(std::path::Path::new("empty.zpl"), b"")?,
            DocumentKind::Zpl
        );
        for (mode, scale) in [
            (RenderMode::Raster, 1),
            (RenderMode::Vector, 1),
            (RenderMode::Vector, 2),
        ] {
            assert_eq!(
                host.render_pixels(8, mode, scale, false)?,
                native.render_pixels(8, mode, scale, false)?
            );
        }
        for language in host::TemplateLanguage::ALL {
            let expected = native.to_print_template(language.extension().parse()?, 8)?;
            // The historical EPL fixture uses continuous stock, a reviewable
            // approximation. A legacy save cannot authorize that warning.
            if language == host::TemplateLanguage::Epl {
                use labelize_printer_core::approval::Consent;
                assert!(host.to_print_template(language, 8).is_err());
                let path = temporary.path().join("checked.tpl.epl");
                let save = client
                    .prepare_template(bytes, language, 8)?
                    .select(&path, None)?;
                assert_eq!(save.required_consent(), Consent::Warnings);
                assert_eq!(save.sample().unwrap().summary.warnings, 1);
                assert!(!path.exists());
                let id = save.review_id().to_string();
                save.save(&paths, &id, Consent::Warnings)?;
                assert_eq!(fs::read(path)?, expected);
            } else {
                assert_eq!(host.to_print_template(language, 8)?, expected);
            }
        }
        Ok(())
    })
}

#[test]
fn admission_recovery_retry_and_committed_receipts_keep_the_correct_engine() -> Result<()> {
    use labelize_printer_core::{
        document::DocumentKind, output, JobState, OutputFormat, OutputReceipt, Settings, Store,
    };
    let temporary = tempfile::tempdir()?;
    let paths = AppPaths::new(temporary.path().join("data"))?;
    let store = Store::open(paths.clone())?;
    let settings = Settings {
        format: OutputFormat::Png,
        output_dir: temporary.path().join("output"),
        ..Default::default()
    };
    store.save_settings(&settings)?;
    let source = temporary.path().join("input.zpl");
    fs::write(&source, b"^XA^PW80^LL40^FO4,4^GB16,8,1^FS^XZ")?;
    let identity = Client::new(&paths)?.identity;
    let job = store.import_document_with_engine(
        &source,
        "Pinned preview",
        DocumentKind::Zpl,
        settings,
        Some(identity.clone()),
    )?;
    assert_eq!(store.queued()?.unwrap().engine.as_ref(), Some(&identity));
    store.transition(&job.id, JobState::Processing, None)?;
    store.recover()?;
    assert_eq!(
        store.job(&job.id)?.engine.as_ref(),
        Some(&identity),
        "Crash recovery must retain a preview pin"
    );
    let mut job = store.job(&job.id)?;
    assert_eq!(job.state, JobState::Queued);
    store.claim(&mut job)?;
    let lock = labelize_printer_core::delivery::JobLock::acquire(&paths, &job.id)?;
    output::prepare(&store, &lock, &mut job)?;
    lock.record_intent(&store, &mut job)?;
    lock.publish(&store, &job)?;
    drop(lock);
    // Commit is visible but not yet acknowledged. The stored identity wins
    // even when the active engine changes before startup recovery.
    let original = OutputReceipt::committed(&job)?;
    let contents = fs::read(&original.files[0])?;
    let mut forged = original.clone();
    forged.engine.as_mut().unwrap().revision += 100;
    assert!(store.record_receipt(&job.id, &forged).is_err());
    assert!(store.retry(&job.id).is_err());
    store.recover()?;
    let saved = store.job(&job.id)?;
    assert_eq!(saved.state, JobState::Saved);
    assert_eq!(saved.engine.as_ref(), Some(&identity));
    assert_eq!(fs::read(&original.files[0])?, contents);
    // A manual retry of an actual pre-commit failure may select the active engine.
    let mut failed = store.import_document_with_engine(
        &source,
        "retry",
        DocumentKind::Zpl,
        store.settings()?,
        Some(identity),
    )?;
    store.claim(&mut failed)?;
    store.attempt_failed(&failed, "No output yet".into())?;
    assert!(store.retry(&failed.id)?.engine.is_none());
    let legacy: OutputReceipt =
        serde_json::from_value(serde_json::json!({"job_id":job.id,"page_count":1,"files":[]}))?;
    assert!(legacy.engine.is_none());
    Ok(())
}
