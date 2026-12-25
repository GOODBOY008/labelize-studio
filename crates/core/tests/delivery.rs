#![cfg(feature = "render")]
use anyhow::Result;
use labelize_printer_core::{
    delivery::{JobLock, RECEIPT},
    output, AppPaths, HoldReason, JobRecord, JobState, OutputFormat, OutputReceipt, Settings,
    Store,
};
use std::fs;

fn claimed(format: OutputFormat) -> Result<(tempfile::TempDir, Store, JobRecord, JobLock)> {
    let tmp = tempfile::tempdir()?;
    let paths = AppPaths::new(tmp.path().join("private"))?;
    let store = Store::open(paths.clone())?;
    store.save_settings(&Settings {
        output_dir: tmp.path().join("out"),
        format,
        ..Default::default()
    })?;
    let input = tmp.path().join("input.zpl");
    fs::write(&input, b"^XA^PW100^LL80^FO1,1^GB10,10,1^FS^PQ3^XZ")?;
    let mut job = store.import_zpl(&input, "Three", "test")?;
    store.claim(&mut job)?;
    let guard = JobLock::acquire(&paths, &job.id)?;
    Ok((tmp, store, job, guard))
}

#[test]
fn a_partial_batch_or_modified_manifest_cannot_be_committed() -> Result<()> {
    for tear in ["last_page", "receipt", "unrelated", "spool", "input"] {
        let (_tmp, store, mut job, guard) = claimed(OutputFormat::Png)?;
        output::prepare(&store, &guard, &mut job)?;
        let dir = job.staging()?;
        assert!(!job.destination()?.exists());
        assert_eq!(fs::read_dir(&dir)?.count(), 4);
        let copy = dir.join(RECEIPT);
        let receipt: OutputReceipt = serde_json::from_slice(&fs::read(&copy)?)?;
        assert_eq!(receipt.manifest.len(), 3);
        match tear {
            "last_page" => fs::remove_file(dir.join(&receipt.manifest[2].name))?,
            "receipt" => fs::write(copy, b"truncated")?,
            "unrelated" => fs::write(dir.join("foreign"), b"keep")?,
            "spool" => fs::write(
                store
                    .paths
                    .job_dir(&job.id)?
                    .join(format!("attempt-{}.json", job.attempt()?)),
                b"{}",
            )?,
            _ => fs::write(store.paths.job_dir(&job.id)?.join("input.zpl"), b"changed")?,
        }
        assert!(guard.record_intent(&store, &mut job).is_err(), "{tear}");
        assert_eq!(store.job(&job.id)?.state, JobState::Processing);
        assert!(!job.destination()?.exists());
    }
    Ok(())
}

#[test]
fn failed_intent_write_cannot_authorize_rename() -> Result<()> {
    let (_tmp, store, mut job, guard) = claimed(OutputFormat::Pdf)?;
    output::prepare(&store, &guard, &mut job)?;
    let db = rusqlite::Connection::open(store.paths.database())?;
    db.execute_batch("CREATE TRIGGER simulate_full BEFORE UPDATE ON jobs BEGIN SELECT RAISE(FAIL,'disk full'); END;")?;
    assert!(guard.record_intent(&store, &mut job).is_err());
    assert!(guard.publish(&store, &job).is_err());
    assert!(store.job(&job.id)?.lifecycle.intent.is_none());
    assert!(!job.destination()?.exists());
    Ok(())
}

#[test]
fn a_destination_created_after_intent_is_never_replaced() -> Result<()> {
    for occupied in [false, true] {
        let (_tmp, store, mut job, guard) = claimed(OutputFormat::Pdf)?;
        output::prepare(&store, &guard, &mut job)?;
        guard.record_intent(&store, &mut job)?;
        let dest = job.destination()?;
        fs::create_dir(&dest)?;
        if occupied {
            fs::write(dest.join("mine"), b"unrelated")?;
        }
        assert!(guard.publish(&store, &job).is_err());
        assert_eq!(fs::read_dir(&dest)?.count(), usize::from(occupied));
        if occupied {
            assert_eq!(fs::read(dest.join("mine"))?, b"unrelated");
        }
        assert!(job.staging()?.is_dir());
        drop(guard);
        store.recover()?;
        assert_eq!(
            store.job(&job.id)?.lifecycle.hold,
            Some(HoldReason::VerifyDelivery)
        );
        assert!(store.retry(&job.id).is_err());
    }
    Ok(())
}

#[test]
fn interruption_after_publication_only_updates_accounting() -> Result<()> {
    for format in [OutputFormat::Pdf, OutputFormat::Png] {
        let (_tmp, store, mut job, guard) = claimed(format)?;
        output::prepare(&store, &guard, &mut job)?;
        guard.record_intent(&store, &mut job)?;
        guard.publish(&store, &job)?;
        let receipt = OutputReceipt::committed(&job)?;
        let db = rusqlite::Connection::open(store.paths.database())?;
        db.execute_batch("CREATE TRIGGER simulate_full BEFORE UPDATE ON jobs BEGIN SELECT RAISE(FAIL,'disk full'); END;")?;
        assert!(store.record_receipt(&job.id, &receipt).is_err());
        assert_eq!(store.job(&job.id)?.state, JobState::Committing);
        db.execute_batch("DROP TRIGGER simulate_full")?;
        drop(guard);
        let paths = store.paths.clone();
        drop(store);
        let store = Store::open(paths)?;
        store.recover()?;
        store.recover()?;
        let saved = store.job(&job.id)?;
        assert_eq!(saved.state, JobState::Saved);
        assert_eq!(saved.attempts, 1);
        assert_eq!(saved.output_files, receipt.files);
        assert_eq!(saved.page_count, 3);
        assert_eq!(fs::read_dir(&saved.settings.output_dir)?.count(), 1);
        assert_eq!(OutputReceipt::committed(&saved)?, receipt);
        fs::remove_dir_all(saved.destination()?)?;
        store.recover()?;
        assert_eq!(store.job(&job.id)?, saved);
        assert!(output::render_job(&store.paths, &saved).is_err());
        assert!(!saved.destination()?.exists());
    }
    Ok(())
}

#[test]
fn missing_or_inconsistent_delivery_is_never_replayed() -> Result<()> {
    for failure in ["before_rename", "taken", "damaged", "different_receipt"] {
        let (_tmp, store, mut job, guard) = claimed(OutputFormat::Png)?;
        output::prepare(&store, &guard, &mut job)?;
        guard.record_intent(&store, &mut job)?;
        let dir = job.destination()?;
        if failure != "before_rename" {
            guard.publish(&store, &job)?;
            match failure {
                "taken" => fs::remove_dir_all(dir)?,
                "damaged" => {
                    let receipt = OutputReceipt::committed(&job)?;
                    let mut bytes = fs::read(&receipt.files[1])?;
                    bytes[30] ^= 1;
                    fs::write(&receipt.files[1], bytes)?;
                }
                _ => fs::write(dir.join(RECEIPT), b"{}")?,
            }
        }
        store.recover()?;
        assert_eq!(store.job(&job.id)?.state, JobState::Committing, "live lock");
        drop(guard);
        store.recover()?;
        let held = store.job(&job.id)?;
        assert_eq!(held.state, JobState::Held, "{failure}");
        assert_eq!(held.lifecycle.hold, Some(HoldReason::VerifyDelivery));
        assert!(store.retry(&job.id).is_err());
        assert!(store.queued()?.is_none());
        assert_eq!(held.attempts, 1);
    }
    Ok(())
}

#[test]
fn restart_preserves_engine_and_settings_and_is_bounded_after_repeated_crashes() -> Result<()> {
    let (_tmp, store, mut job, guard) = claimed(OutputFormat::Pdf)?;
    output::prepare(&store, &guard, &mut job)?;
    let prior = job.attempt()?.to_owned();
    let staged = job.staging()?;
    store.recover()?;
    assert_eq!(store.job(&job.id)?.state, JobState::Processing);
    drop(guard);
    store.recover_workers()?;
    let mut queued = store.job(&job.id)?;
    assert_eq!(queued.settings, job.settings);
    assert_eq!(queued.engine, job.engine);
    assert!(queued.engine.is_some());
    assert_eq!(queued.state, JobState::Queued);
    assert!(!staged.exists());
    assert_eq!(store.notices()?.resumed, 1);
    let notification = store.notices()?.through;
    store.claim(&mut queued)?;
    assert_ne!(queued.attempt()?, prior);
    store.attempt_failed(&job, "stale process".into())?;
    assert_eq!(store.job(&job.id)?, queued);
    store.recover_workers()?;
    let held = store.job(&job.id)?;
    assert_eq!(held.lifecycle.hold, Some(HoldReason::Dependency));
    assert_eq!(held.attempts, 2);
    store.acknowledge_notices(notification)?;
    assert_eq!(store.notices()?.dependency, 1);
    store.acknowledge_notices(store.notices()?.through)?;
    store.recover()?;
    assert_eq!(store.notices()?.through, 0);
    let resumed = store.decide(
        &held.id,
        held.lifecycle.revision,
        labelize_printer_core::Decision::ResumeOriginal,
    )?;
    assert_eq!(resumed.engine, job.engine);
    assert_eq!(resumed.lifecycle.automatic_retries, 0);
    Ok(())
}

#[test]
fn manual_verification_records_the_decision_and_reissue_never_overwrites() -> Result<()> {
    use labelize_printer_core::Decision;
    for decision in [Decision::Reissue, Decision::ConfirmDelivered] {
        let (_tmp, store, mut job, guard) = claimed(OutputFormat::Pdf)?;
        output::prepare(&store, &guard, &mut job)?;
        guard.record_intent(&store, &mut job)?;
        guard.publish(&store, &job)?;
        let previous = OutputReceipt::committed(&job)?;
        fs::remove_file(job.destination()?.join(RECEIPT))?;
        let bytes = fs::read(&previous.files[0])?;
        drop(guard);
        store.recover()?;
        assert_eq!(store.notices()?.verify, 1);
        let held = store.job(&job.id)?;
        let revision = held.lifecycle.revision;
        for other in [
            Decision::Cancel,
            Decision::Approve,
            Decision::ResumeOriginal,
            Decision::RetryCurrent,
        ] {
            assert!(store.decide(&job.id, revision, other).is_err());
        }
        let resolved = store.decide(&job.id, revision, decision)?;
        assert!(store.decide(&job.id, revision, decision).is_err());
        let history = &resolved.lifecycle.decisions[0];
        assert_eq!(history.previous_intent, job.lifecycle.intent);
        assert_eq!(history.decision, decision);
        assert_eq!(store.notices()?.verify, 0);
        if decision == Decision::Reissue {
            assert_eq!(resolved.state, JobState::Queued);
            assert_ne!(resolved.destination()?, job.destination()?);
            let receipt = output::render_job(&store.paths, &resolved)?;
            assert_eq!(receipt.attempt_number, 2);
            assert_ne!(receipt.files, previous.files);
        } else {
            assert_eq!(resolved.state, JobState::Saved);
            assert_eq!(resolved.attempts, 1);
            assert_eq!(resolved.page_count, 3);
            assert!(resolved.output_files.is_empty());
        }
        assert_eq!(fs::read(&previous.files[0])?, bytes);
    }
    Ok(())
}

#[test]
fn missing_folder_changed_input_and_unavailable_engine_pause_separately() -> Result<()> {
    use labelize_printer_core::Decision;
    for issue in ["folder", "input", "engine"] {
        let (_tmp, store, mut job, guard) = claimed(OutputFormat::Pdf)?;
        let dir = &job.settings.output_dir.clone();
        if issue == "engine" {
            job.engine.as_mut().unwrap().revision += 123;
        } else if issue == "folder" {
            fs::create_dir(dir)?;
            job.lifecycle.target = Some(labelize_printer_core::delivery::Target::capture(dir));
            fs::remove_dir(dir)?;
        } else {
            fs::write(store.paths.job_dir(&job.id)?.join("input.zpl"), b"changed")?;
        }
        store.put(&mut job)?;
        assert!(output::prepare(&store, &guard, &mut job).is_err());
        drop(guard);
        let paused = store.job(&job.id)?;
        assert_eq!(
            paused.lifecycle.hold,
            Some(HoldReason::Dependency),
            "{issue}"
        );
        assert!(store.queued()?.is_none());
        assert!(!dir.exists());
        if issue == "engine" {
            let queued =
                store.decide(&job.id, paused.lifecycle.revision, Decision::RetryCurrent)?;
            let saved = output::render_job(&store.paths, &queued)?;
            assert_ne!(saved.engine, paused.engine);
        } else {
            assert!(store
                .decide(&job.id, paused.lifecycle.revision, Decision::ResumeOriginal)
                .is_err());
        }
    }
    Ok(())
}

#[test]
fn legacy_delivery_requires_original_receipt_and_complete_files() -> Result<()> {
    for (format, fault) in [
        (OutputFormat::Pdf, "intact"),
        (OutputFormat::Png, "intact"),
        (OutputFormat::Pdf, "vector_intact"),
        (OutputFormat::Png, "empty_container"),
        (OutputFormat::Pdf, "empty_container"),
        (OutputFormat::Png, "corrupt_pixels"),
        (OutputFormat::Pdf, "wrong_page_count"),
        (OutputFormat::Pdf, "corrupt_raster"),
        (OutputFormat::Png, "truncated"),
        (OutputFormat::Pdf, "truncated"),
        (OutputFormat::Pdf, "disagreement"),
        (OutputFormat::Png, "missing"),
    ] {
        let (_tmp, store, mut job, guard) = claimed(format)?;
        if fault == "vector_intact" {
            job.settings.render_mode = labelize_printer_core::RenderMode::Vector;
            store.put(&mut job)?;
        }
        output::prepare(&store, &guard, &mut job)?;
        guard.record_intent(&store, &mut job)?;
        guard.publish(&store, &job)?;
        let receipt = OutputReceipt::committed(&job)?;
        let paths = store.paths.clone();
        drop(guard);
        drop(store);
        // Reproduce the v1 crash gap after the whole directory was published
        // but before the scheduler could persist its final bookkeeping.
        let old = serde_json::json!({
            "job_id": job.id, "engine": job.engine,
            "page_count": receipt.page_count + usize::from(fault == "wrong_page_count"),
            "files": receipt.files,
        });
        fs::write(job.destination()?.join(RECEIPT), serde_json::to_vec(&old)?)?;
        let last = receipt.files.last().unwrap();
        match fault {
            "truncated" => fs::OpenOptions::new().write(true).open(last)?.set_len(12)?,
            "missing" => fs::remove_file(last)?,
            "empty_container" if format == OutputFormat::Png => {
                fs::write(last, b"\x89PNG\r\n\x1a\n\0\0\0\0IEND\xaeB\x60\x82")?;
            }
            "empty_container" => fs::write(last, b"%PDF-1.7\n%%EOF\n")?,
            "corrupt_pixels" => {
                let mut bytes = fs::read(last)?;
                let pos = bytes.windows(4).position(|b| b == b"IDAT").unwrap();
                bytes[pos + 4] ^= 0xff;
                fs::write(last, bytes)?;
            }
            "corrupt_raster" => {
                let mut pdf = lopdf::Document::load(last)?;
                let image = pdf
                    .objects
                    .values_mut()
                    .filter_map(|obj| obj.as_stream_mut().ok())
                    .find(|s| {
                        s.dict
                            .get(b"Subtype")
                            .is_ok_and(|name| name.as_name().ok() == Some(b"Image"))
                    })
                    .unwrap();
                image.set_content(vec![0; 8]);
                pdf.save(last)?;
            }
            "disagreement" => {
                let mut copy = old.clone();
                copy["page_count"] = 4.into();
                fs::write(
                    paths.job_dir(&job.id)?.join("receipt.json"),
                    serde_json::to_vec(&copy)?,
                )?;
            }
            _ => (),
        }
        let db = rusqlite::Connection::open(paths.database())?;
        db.execute_batch("ALTER TABLE jobs DROP COLUMN revision; PRAGMA user_version=1;")?;
        let mut body = serde_json::to_value(&job)?;
        body.as_object_mut().unwrap().remove("lifecycle");
        body["state"] = "processing".into();
        db.execute(
            "UPDATE jobs SET state=?1,body=?2",
            ["\"processing\"", &body.to_string()],
        )?;
        drop(db);
        let store = Store::open(paths)?;
        store.recover()?;
        store.recover()?;
        let migrated = store.job(&job.id)?;
        assert_eq!(migrated.attempts, 1);
        assert_eq!(fs::read_dir(&job.settings.output_dir)?.count(), 1);
        assert!(store.queued()?.is_none());
        if matches!(fault, "intact" | "vector_intact") {
            assert_eq!(migrated.state, JobState::Saved);
            assert_eq!(migrated.output_files, receipt.files);
            assert_eq!(store.notices()?.reconciled, 1);
        } else {
            assert_eq!(
                migrated.lifecycle.hold,
                Some(HoldReason::VerifyDelivery),
                "{fault}"
            );
            assert_eq!(store.notices()?.verify, 1);
        }
    }
    Ok(())
}

#[cfg(any(unix, windows))]
#[test]
fn recovery_does_not_write_to_a_replaced_volume() -> Result<()> {
    let (_tmp, store, mut job, guard) = claimed(OutputFormat::Pdf)?;
    let dir = &job.settings.output_dir.clone();
    fs::create_dir(dir)?;
    let mut captured = serde_json::to_value(labelize_printer_core::delivery::Target::capture(dir))?;
    captured["device"] = (captured["device"].as_u64().unwrap() ^ 1).into();
    job.lifecycle.target = Some(serde_json::from_value(captured)?);
    store.put(&mut job)?;
    assert!(output::prepare(&store, &guard, &mut job).is_err());
    drop(guard);
    store.recover()?;
    assert_eq!(
        store.job(&job.id)?.lifecycle.hold,
        Some(HoldReason::Dependency)
    );
    assert_eq!(fs::read_dir(dir)?.count(), 0);
    Ok(())
}

#[test]
fn an_unreadable_legacy_input_releases_the_front_of_the_queue() -> Result<()> {
    for startup in [false, true] {
        let tmp = tempfile::tempdir()?;
        let paths = AppPaths::new(tmp.path().join("profile"))?;
        let store = Store::open(paths.clone())?;
        store.save_settings(&Settings {
            output_dir: tmp.path().join("out"),
            ..Default::default()
        })?;
        let input = tmp.path().join("label.zpl");
        fs::write(&input, b"^XA^FO4,4^GB4,4,1^FS^XZ")?;
        let mut first = store.import_zpl(&input, "old input", "test")?;
        first.lifecycle.input_sha256 = None;
        let db = rusqlite::Connection::open(paths.database())?;
        db.execute(
            "UPDATE jobs SET body=?1, created='0' WHERE id=?2",
            rusqlite::params![serde_json::to_string(&first)?, first.id],
        )?;
        fs::remove_file(paths.job_dir(&first.id)?.join("input.zpl"))?;
        let later = store.import_zpl(&input, "later", "test")?;
        let mut selected = store.queued()?.unwrap();
        assert_eq!(selected.id, first.id);
        if startup {
            store.recover()?;
            assert_eq!(store.notices()?.interrupted, 1);
            assert!(store.retry(&first.id).is_err());
        } else {
            assert!(store.claim(&mut selected).is_err());
        }
        let failed = store.job(&first.id)?;
        assert_eq!(failed.state, JobState::Failed);
        assert!(failed.error.is_some());
        assert_eq!(failed.attempts, 0);
        assert_eq!(store.queued()?.unwrap().id, later.id);
        output::render_job(&paths, &store.job(&later.id)?)?;
        assert_eq!(store.job(&later.id)?.state, JobState::Saved);
        assert!(!store.has_active_jobs()?);
    }
    Ok(())
}

#[test]
fn legacy_approved_work_cannot_bypass_the_new_report_on_restart() -> Result<()> {
    use labelize_printer_core::Decision;
    let (_tmp, store, mut job, guard) = claimed(OutputFormat::Png)?;
    job.lifecycle.version = 2;
    job.lifecycle.approval = Some("old-generic-approval".into());
    store.put(&mut job)?;
    assert!(output::prepare(&store, &guard, &mut job).is_err());
    assert_eq!(job.state, JobState::Held);
    assert_eq!(job.lifecycle.hold, Some(HoldReason::Dependency));
    assert!(job.lifecycle.intent.is_none());
    assert!(!job.destination()?.exists());
    drop(guard);
    assert!(store
        .decide(&job.id, job.lifecycle.revision, Decision::ResumeOriginal)
        .is_err());
    let retried = store.decide(&job.id, job.lifecycle.revision, Decision::RetryCurrent)?;
    assert!(retried.requires_diagnostics_v2() && retried.lifecycle.approval.is_none());
    assert_eq!(retried.id, job.id);
    assert_eq!(output::render_job(&store.paths, &retried)?.page_count, 3);
    Ok(())
}
