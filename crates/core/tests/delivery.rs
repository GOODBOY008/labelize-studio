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
fn an_unreadable_legacy_input_releases_the_front_of_the_queue() -> Result<()> {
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
    assert!(store.claim(&mut selected).is_err());
    let failed = store.job(&first.id)?;
    assert_eq!(failed.state, JobState::Failed);
    assert!(failed.error.is_some());
    assert_eq!(failed.attempts, 0);
    assert_eq!(store.queued()?.unwrap().id, later.id);
    output::render_job(&paths, &later)?;
    assert_eq!(store.job(&later.id)?.state, JobState::Saved);
    assert!(!store.has_active_jobs()?);
    Ok(())
}
