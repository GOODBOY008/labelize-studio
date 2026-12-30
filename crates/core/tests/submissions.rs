use anyhow::Result;
use labelize_printer_core::{
    document::DocumentKind,
    engine::protocol::{target, Identity, CAPABILITIES, PROTOCOL},
    paths::atomic_write,
    submission::recover_submissions,
    AppPaths, DataOwner, DocumentSubmission, HoldReason, JobState, Settings, Store,
};
use rusqlite::{params, Connection};
use std::fs;

fn setup() -> Result<(tempfile::TempDir, AppPaths, DocumentSubmission)> {
    let temp = tempfile::tempdir()?;
    let paths = AppPaths::new(temp.path().join("studio"))?;
    let engine = Identity {
        protocol: PROTOCOL,
        labelize_version: "1.13.0".into(),
        revision: 1,
        target: target().into(),
        capabilities: CAPABILITIES.iter().map(|s| s.to_string()).collect(),
        design_versions: (1..=4).collect(),
    };
    let mut submission = DocumentSubmission {
        bound_design: None,
        id: uuid::Uuid::new_v4().to_string(),
        title: "Batch".into(),
        language: DocumentKind::Epl,
        settings: Settings {
            output_dir: temp.path().join("out"),
            ..Default::default()
        },
        engine: engine.clone(),
        input_sha256: String::new(),
        approval: None,
        confirmation: None,
    };
    submission.stage(&paths, |dest| {
        atomic_write(dest, b"N\nq384\nQ256,24\nLO4,4,4,4\nP1\n")?;
        Ok(engine)
    })?;
    Ok((temp, paths, submission))
}

#[test]
fn lost_reply_reuses_the_original_job_and_settings() -> Result<()> {
    let (_temp, paths, mut request) = setup()?;
    let store = Store::open(paths.clone())?;
    let first = store.accept_document(&request)?;
    assert!(first.transport_complete);
    assert_eq!(first.state, JobState::Queued);
    assert_eq!(first, store.accept_document(&request)?);
    drop(store);
    let store = Store::open(paths.clone())?;
    assert_eq!(recover_submissions(&store)?, 1);
    assert_eq!(recover_submissions(&store)?, 0);
    assert_eq!(store.accept_document(&request)?, first);
    assert_eq!(store.jobs(10)?.len(), 1);
    request.settings.dpmm = 12;
    assert!(store.accept_document(&request).is_err());
    request.settings.dpmm = 8;
    request.input_sha256 = "x".repeat(64);
    assert!(store.accept_document(&request).is_err());
    assert_eq!(store.job(&first.id)?, first);
    Ok(())
}

#[test]
fn stale_updates_and_partial_input_are_rejected() -> Result<()> {
    let (_temp, paths, request) = setup()?;
    let store = Store::open(paths.clone())?;
    fs::write(request.input_path(&paths)?, b"edited after staging")?;
    assert!(store.accept_document(&request).is_err());
    let mut stale = store.job(&request.id)?;
    assert_eq!(stale.state, JobState::Failed);
    assert!(!stale.transport_complete);
    assert!(store.retry(&request.id).is_err());
    let mut other = stale.clone();
    other.error = Some("updated".into());
    store.put(&mut other)?;
    assert!(store.put(&mut stale).is_err());
    assert_eq!(store.job(&request.id)?.error, other.error);
    Ok(())
}

#[test]
fn v1_migration_includes_wal_and_is_blocked_by_an_old_owner() -> Result<()> {
    let (_temp, paths, request) = setup()?;
    let store = Store::open(paths.clone())?;
    let job = store.accept_document(&request)?;
    drop(store);
    let old = Connection::open(paths.database())?;
    old.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
        ALTER TABLE jobs DROP COLUMN revision; PRAGMA user_version=1;",
    )?;
    let mut body = serde_json::to_value(&job)?;
    body.as_object_mut().unwrap().remove("lifecycle");
    body["state"] = "processing".into();
    old.execute(
        "UPDATE jobs SET body=?1,state=?2",
        params![body.to_string(), "\"processing\""],
    )?;
    let owner = DataOwner::acquire(&paths)?;
    assert!(Store::open(paths.clone()).is_err());
    drop(owner);
    let maintenance = labelize_printer_core::engine::installation_lock(&paths)?;
    assert!(Store::open(paths.clone()).is_err());
    drop(maintenance);
    let worker = fs::File::create(paths.job_dir(&job.id)?.join("render.lock"))?;
    fs2::FileExt::try_lock_exclusive(&worker)?;
    assert!(Store::open(paths.clone()).is_err());
    drop(worker);
    let store = Store::open(paths.clone())?;
    let upgraded = store.job(&job.id)?;
    assert_eq!(upgraded.settings, job.settings);
    assert_eq!(upgraded.lifecycle.hold, Some(HoldReason::VerifyDelivery));
    assert_eq!(upgraded.state, JobState::Held);
    assert!(!store.has_active_jobs()?);
    let backup = fs::read_dir(&paths.root)?
        .flatten()
        .find(|e| e.file_name().to_string_lossy().starts_with("printer-v1-"))
        .unwrap();
    let old_snapshot = Connection::open(backup.path())?;
    let saved: String = old_snapshot.query_row("SELECT body FROM jobs", [], |row| row.get(0))?;
    assert_eq!(saved, body.to_string());
    let version: u32 = old.pragma_query_value(None, "user_version", |r| r.get(0))?;
    assert_eq!(version, 6);
    drop(store);
    assert_eq!(Store::open(paths.clone())?.job(&job.id)?, upgraded);
    old.execute_batch("PRAGMA user_version=7")?;
    assert!(Store::open(paths).is_err());
    Ok(())
}

#[test]
fn corrupt_v1_data_rolls_back_the_entire_migration() -> Result<()> {
    let (_temp, paths, _) = setup()?;
    let connection = Connection::open(paths.database())?;
    connection.execute_batch(
        "CREATE TABLE jobs(id TEXT PRIMARY KEY,state TEXT,created TEXT,body TEXT);
        CREATE TABLE settings(id INTEGER PRIMARY KEY,body TEXT);
        INSERT INTO jobs VALUES ('bad','queued','now','partial'); PRAGMA user_version=1;",
    )?;
    assert!(Store::open(paths).is_err());
    let version: u32 = connection.pragma_query_value(None, "user_version", |r| r.get(0))?;
    assert_eq!(version, 1);
    assert!(connection.prepare("SELECT revision FROM jobs").is_err());
    assert_eq!(
        connection.query_row("SELECT body FROM jobs", [], |r| r.get::<_, String>(0))?,
        "partial"
    );
    Ok(())
}

#[test]
fn a_staged_or_rejected_request_is_not_a_queued_job() -> Result<()> {
    let (_temp, paths, mut request) = setup()?;
    let store = Store::open(paths.clone())?;
    assert_eq!(recover_submissions(&store)?, 0);
    assert!(store.jobs(10)?.is_empty());
    fs::write(request.input_path(&paths)?, b"corrupt")?;
    assert!(store.accept_document(&request).is_err());
    assert_eq!(store.job(&request.id)?.state, JobState::Failed);
    assert!(store.retry(&request.id).is_err());
    assert_eq!(recover_submissions(&store)?, 0);
    assert!(store.queued()?.is_none());
    request.id = uuid::Uuid::new_v4().to_string();
    let path = request.input_path(&paths)?;
    let error = request
        .stage(&paths, |dest| {
            fs::write(dest, b"partial")?;
            Err(std::io::Error::from_raw_os_error(libc::ENOSPC).into())
        })
        .unwrap_err();
    assert!(error.downcast_ref::<std::io::Error>().is_some());
    assert!(!path.parent().unwrap().exists());
    assert_eq!(store.jobs(10)?.len(), 1);
    Ok(())
}

#[test]
fn v2_upgrade_preserves_accepted_rows_and_validates_the_wal_before_switching_writers() -> Result<()>
{
    let (_temp, paths, request) = setup()?;
    let store = Store::open(paths.clone())?;
    let job = store.accept_document(&request)?;
    drop(store);
    let db = Connection::open(paths.database())?;
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; DROP TABLE job_reports; PRAGMA user_version=2;")?;
    let original: String = db.query_row("SELECT body FROM jobs", [], |r| r.get(0))?;
    let version = || db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0));
    let owner = DataOwner::acquire(&paths)?;
    assert!(Store::open(paths.clone()).is_err());
    drop(owner);
    db.execute("UPDATE jobs SET revision=revision+1", [])?;
    assert!(Store::open(paths.clone()).is_err());
    assert_eq!(version()?, 2);
    assert!(db.prepare("SELECT body FROM job_reports").is_err());
    db.execute("UPDATE jobs SET revision=revision-1", [])?;
    let upgraded = Store::open(paths.clone())?;
    assert_eq!(version()?, 6);
    assert_eq!(upgraded.job(&job.id)?, job);
    assert_eq!(
        db.query_row("SELECT body FROM jobs", [], |r| r.get::<_, String>(0))?,
        original
    );
    let backups = fs::read_dir(&paths.root)?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("printer-v2-"))
        .collect::<Vec<_>>();
    assert_eq!(backups.len(), 2);
    for backup in backups {
        let snapshot = Connection::open(backup.path())?;
        assert_eq!(
            snapshot.query_row("SELECT body FROM jobs", [], |r| r.get::<_, String>(0))?,
            original
        );
        assert_eq!(
            snapshot.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))?,
            2
        );
    }
    Ok(())
}

#[test]
fn v3_migration_backs_up_wal_and_requires_new_consent_without_rewriting_history() -> Result<()> {
    use labelize_printer_core::{approval::Consent, Decision};
    let (_temp, paths, request) = setup()?;
    let store = Store::open(paths.clone())?;
    let job = store.accept_document(&request)?;
    drop(store);
    let db = Connection::open(paths.database())?;
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; PRAGMA user_version=3;",
    )?;
    let mut body = serde_json::to_value(&job)?;
    let old_id = "d".repeat(64);
    body["state"] = "held".into();
    body["lifecycle"]["version"] = 3.into();
    body["lifecycle"]["hold"] = "approval".into();
    body["lifecycle"]["report"] = serde_json::json!({
        "version":2, "report_id":old_id, "pages":1,
        "summary":labelize_printer_core::engine::protocol::FindingSummary {
            warnings:1, affected_pages:1, outside_barcodes:1, outside:1, ..Default::default()
        },
    });
    body["lifecycle"]["confirmation"] = serde_json::json!({
        "policy_version": 2, "report_id":old_id, "consent":"missing_barcodes", "key":"e".repeat(64)
    });
    db.execute(
        "UPDATE jobs SET state=?1,body=?2",
        params!["\"held\"", body.to_string()],
    )?;
    let version = || db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0));
    let guard = DataOwner::acquire(&paths)?;
    assert!(Store::open(paths.clone()).is_err());
    assert_eq!(version()?, 3);
    drop(guard);

    // Transaction failure leaves the original version and rows in place.
    db.execute("UPDATE jobs SET revision=revision+1", [])?;
    assert!(Store::open(paths.clone()).is_err());
    assert_eq!(version()?, 3);
    db.execute("UPDATE jobs SET revision=revision-1", [])?;
    let store = Store::open(paths.clone())?;
    assert_eq!(version()?, 6);
    let snapshots = fs::read_dir(&paths.root)?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("printer-v3-"))
        .collect::<Vec<_>>();
    assert_eq!(snapshots.len(), 2);
    for entry in snapshots {
        let snap = Connection::open(entry.path())?;
        assert_eq!(
            snap.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))?,
            3
        );
        assert_eq!(
            snap.query_row("SELECT body FROM jobs", [], |row| row.get::<_, String>(0))?,
            body.to_string()
        );
    }
    let prior = store.job(&job.id)?;
    assert_eq!(serde_json::to_value(&prior)?, body);
    assert!(prior.needs_fresh_review());
    let revision = prior.lifecycle.revision;
    assert!(store
        .confirm_report(&job.id, revision, &old_id, Consent::MissingBarcodes)
        .is_err());
    assert!(store.decide(&job.id, revision, Decision::Approve).is_err());
    assert!(store.queued()?.is_none());
    let fresh = store.decide(&job.id, revision, Decision::RetryCurrent)?;
    assert_eq!(fresh.id, job.id);
    assert_eq!(fresh.settings, job.settings);
    assert_eq!(fresh.lifecycle.version, 5);
    assert!(fresh.lifecycle.report.is_none() && fresh.lifecycle.confirmation.is_none());
    Ok(())
}

#[test]
fn v4_upgrade_takes_a_verified_backup_preserves_original_rows_and_refuses_old_writers() -> Result<()>
{
    let (_temp, paths, submission) = setup()?;
    let store = Store::open(paths.clone())?;
    let mut job = store.accept_document(&submission)?;
    drop(store);
    let db = Connection::open(paths.database())?;
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; PRAGMA user_version=4;",
    )?;
    job.lifecycle.version = 4;
    let body = serde_json::to_string(&job)?;
    db.execute("UPDATE jobs SET body=?1 WHERE id=?2", params![body, job.id])?;
    let owner = DataOwner::acquire(&paths)?;
    assert!(Store::open(paths.clone()).is_err());
    drop(owner);
    db.execute("UPDATE jobs SET body='partial' WHERE id=?1", [&job.id])?;
    assert!(Store::open(paths.clone()).is_err());
    let version = || db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0));
    assert_eq!(version()?, 4);
    db.execute("UPDATE jobs SET body=?1 WHERE id=?2", params![body, job.id])?;
    let restored = Store::open(paths.clone())?;
    assert_eq!(version()?, 6);
    let saved = restored.job(&job.id)?;
    assert_eq!(saved, job);
    assert!(!saved.requires_diagnostics_v4());
    assert_eq!(
        db.query_row("SELECT body FROM jobs WHERE id=?1", [&job.id], |r| r
            .get::<_, String>(0))?,
        body
    );
    let mut found = false;
    for entry in fs::read_dir(&paths.root)?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("printer-v4-"))
    {
        let snapshot =
            Connection::open_with_flags(entry.path(), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        assert_eq!(
            snapshot.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))?,
            4
        );
        found |= snapshot.query_row("SELECT body FROM jobs WHERE id=?1", [&job.id], |r| {
            r.get::<_, String>(0)
        })? == body;
    }
    assert!(found);
    Ok(())
}

#[test]
fn v5_profiles_are_backed_up_before_rejecting_older_design_writers() -> Result<()> {
    let (_tmp, paths, submission) = setup()?;
    let job = Store::open(paths.clone())?.accept_document(&submission)?;
    let db = Connection::open(paths.database())?;
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; PRAGMA user_version=5;",
    )?;
    let ownership = DataOwner::acquire(&paths)?;
    assert!(Store::open(paths.clone()).is_err());
    drop(ownership);
    assert_eq!(Store::open(paths.clone())?.job(&job.id)?, job);
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))?,
        6
    );
    let backup = fs::read_dir(&paths.root)?
        .flatten()
        .find(|e| e.file_name().to_string_lossy().starts_with("printer-v5-"))
        .unwrap();
    let copy =
        Connection::open_with_flags(backup.path(), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    assert_eq!(
        copy.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))?,
        5
    );
    let body: String = copy.query_row("SELECT body FROM jobs WHERE id=?1", [&job.id], |row| {
        row.get(0)
    })?;
    assert_eq!(
        serde_json::from_str::<labelize_printer_core::JobRecord>(&body)?,
        job
    );
    Ok(())
}
