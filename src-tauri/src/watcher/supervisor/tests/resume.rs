use super::*;
use crate::{
    events::{FolderScanProgress, ScanStatus::*},
    watcher::scan,
};
use std::fs;
use tauri::Listener;

impl Env {
    fn rescan(&self) -> Result<(), AppError> {
        scan_on_add(
            self.folder_id,
            &self.root,
            &self.config,
            &self.db,
            &self.cas,
            self.app.handle(),
            false,
            &AtomicBool::new(false),
        )
    }
    fn checkpoint(&self) -> FolderScanProgress {
        let c = self.db.lock().unwrap();
        let folder = repo::get_folder(&c, self.folder_id).unwrap().unwrap();
        scan::progress(&c, &folder).unwrap().unwrap()
    }
}

#[test]
fn old_log_and_malformed_checkpoints_are_not_completion_proofs() {
    let e = setup();
    let c = e.db.lock().unwrap();
    let mut f = repo::get_folder(&c, e.folder_id).unwrap().unwrap();
    repo::log_activity(&c, f.id, 0, "scan_complete", None, None, None).unwrap();
    assert!(!scan::is_complete(&c, &f).unwrap());
    let key = scan::key(f.id);
    let mut p = scan::queue(&c, &f).unwrap();
    p.status = Complete;
    let valid = serde_json::to_value(&p).unwrap();
    for (field, value) in [
        ("folder_id", 9),
        ("created_at", 1),
        ("generation", 0),
        ("failed", 1),
        ("scanned", 1),
        ("skipped", 1),
        ("total", 1),
        ("extra", 0),
    ] {
        let mut bad = valid.clone();
        bad[field] = value.into();
        repo::set_setting(&c, &key, &bad.to_string()).unwrap();
        assert!(!scan::is_complete(&c, &f).unwrap());
    }
    repo::set_setting(&c, &key, "{").unwrap();
    assert!(!scan::is_complete(&c, &f).unwrap());
    repo::set_setting(&c, &key, &valid.to_string()).unwrap();
    c.execute_batch("PRAGMA query_only=ON").unwrap();
    assert!(scan::is_complete(&c, &f).unwrap());
    f.config.trigger = BackupTrigger::Manual;
    assert!(!scan::is_complete(&c, &f).unwrap());
}

#[test]
fn malformed_checkpoint_values_are_local_but_query_errors_propagate() {
    let e = setup();
    let c = e.db.lock().unwrap();
    let f = repo::get_folder(&c, e.folder_id).unwrap().unwrap();
    let key = scan::key(f.id);
    let mut p = scan::progress(&c, &f).unwrap().unwrap();
    assert_eq!(p.status, Pending);
    p.status = Complete;
    let valid = serde_json::to_string(&p).unwrap();
    repo::set_setting(&c, &key, &valid).unwrap();
    assert!(scan::is_complete(&c, &f).unwrap());
    for expr in [
        "CAST(value AS BLOB)",
        "CAST(X'7BFF7D' AS TEXT)",
        "X'7BFF7D'",
    ] {
        c.execute(
            &format!("UPDATE app_settings SET value={expr} WHERE key=?"),
            [&key],
        )
        .unwrap();
        c.execute_batch("PRAGMA query_only=ON").unwrap();
        assert!(!scan::is_complete(&c, &f).unwrap());
        assert_eq!(scan::progress(&c, &f).unwrap().unwrap().status, Pending);
        assert!(repo::get_setting(&c, &key).is_err());
        c.execute_batch("PRAGMA query_only=OFF").unwrap();
    }
    c.execute_batch("DROP TABLE app_settings").unwrap();
    assert!(matches!(
        scan::is_complete(&c, &f),
        Err(AppError::Database(_))
    ));
    assert!(matches!(scan::progress(&c, &f), Err(AppError::Database(_))));
}

#[test]
fn reconcile_content_with_identical_size_and_time_preserves_history_and_notes() {
    let e = setup();
    let first = e.save("memo", "old");
    let gone = e.save("gone", "gone");
    let path = e.root.join("memo");
    let mtime = path.metadata().unwrap().modified().unwrap();
    repo::set_snapshot_note(&e.db.lock().unwrap(), first.id, Some("manual note")).unwrap();
    fs::remove_file(e.root.join("gone")).unwrap();
    fs::write(&path, "new").unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    assert_eq!(mtime, path.metadata().unwrap().modified().unwrap());
    fs::write(e.root.join("unseen"), "unseen").unwrap();
    fs::write(e.root.join("ignored.tmp"), "ignore").unwrap();
    for _ in 0..2 {
        e.rescan().unwrap();
        assert_eq!(e.listed(), ["memo", "unseen"]);
        assert_eq!(e.checkpoint().status, Complete);
        let c = e.db.lock().unwrap();
        assert_eq!(repo::list_snapshots(&c, first.file_id).unwrap().len(), 2);
        let latest = repo::get_latest_snapshot(&c, first.file_id)
            .unwrap()
            .unwrap();
        assert_eq!(e.cas.get_verified(&latest.content_hash).unwrap(), b"new");
        assert_eq!(
            repo::get_snapshot(&c, first.id)
                .unwrap()
                .unwrap()
                .note
                .as_deref(),
            Some("manual note")
        );
        assert_eq!(e.cas.get_verified(&gone.content_hash).unwrap(), b"gone");
    }
}

#[test]
fn skips_failures_and_missing_roots_do_not_claim_success_or_erase_history() {
    let mut e = setup();
    let keep = e.save("keep", "old");
    repo::set_file_override(&e.db.lock().unwrap(), keep.file_id, true).unwrap();
    fs::write(e.root.join("keep"), "new").unwrap();
    fs::write(e.root.join("large.bin"), [0; 20]).unwrap();
    fs::write(e.root.join("ok"), "ok").unwrap();
    e.config.binary_max_mb = 0;
    e.rescan().unwrap();
    let p = e.checkpoint();
    assert_eq!(
        (p.status, p.succeeded, p.skipped, p.failed),
        (Partial, 1, 2, 0)
    );
    assert_eq!(e.file("keep").current_hash, Some(keep.content_hash));
    let detached = e.root.with_file_name("offline");
    fs::rename(&e.root, &detached).unwrap();
    assert!(e.rescan().is_err());
    e.fire(EventKind::Remove(RemoveKind::File), &[&e.root.join("ok")]);
    assert_eq!(e.checkpoint().status, Failed);
    assert_eq!(e.listed(), ["keep", "ok"]);
    let c = e.db.lock().unwrap();
    assert!(!c
        .prepare("SELECT 1 FROM activity_log WHERE action='scan_complete'")
        .unwrap()
        .exists([])
        .unwrap());
}

#[test]
fn a_change_during_final_verification_is_never_complete() {
    let e = setup();
    let path = e.root.join("race");
    fs::write(&path, "before").unwrap();
    let event = e.app.listen("folder:scan-progress", move |event| {
        let p: FolderScanProgress = serde_json::from_str(event.payload()).unwrap();
        if p.status == Running && p.scanned == 1 {
            fs::write(&path, "after").unwrap();
        }
    });
    assert!(e.rescan().is_err());
    assert_eq!(e.checkpoint().status, Failed);
    e.app.unlisten(event);
    e.rescan().unwrap();
    assert_eq!(e.checkpoint().status, Complete);
    assert_eq!(
        e.cas
            .get_verified(e.file("race").current_hash.as_ref().unwrap())
            .unwrap(),
        b"after"
    );
}

#[cfg(windows)]
#[test]
fn exclusive_file_lock_is_a_failure_and_a_retry_deduplicates() {
    use std::os::windows::fs::OpenOptionsExt;
    let e = setup();
    let old = e.save("busy", "old");
    let lock = fs::File::options()
        .read(true)
        .share_mode(0)
        .open(e.root.join("busy"))
        .unwrap();
    e.rescan().unwrap();
    let p = e.checkpoint();
    assert_eq!((p.status, p.failed), (Partial, 1));
    assert_eq!(e.listed(), ["busy"]);
    drop(lock);
    e.rescan().unwrap();
    assert_eq!(e.checkpoint().status, Complete);
    assert_eq!(
        repo::list_snapshots(&e.db.lock().unwrap(), old.file_id)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn rewind_deduplicates_an_older_version_and_zero_retention_cannot_claim_success() {
    let mut e = setup();
    let old = e.save("memo", "a");
    e.save("memo", "b");
    write_snapshot_to_disk(
        &e.db,
        &e.cas,
        old.file_id,
        &e.root.join("memo"),
        &old.content_hash,
    )
    .unwrap();
    e.rescan().unwrap();
    assert_eq!(e.checkpoint().status, Complete);
    assert_eq!(
        repo::list_snapshots(&e.db.lock().unwrap(), old.file_id)
            .unwrap()
            .len(),
        2
    );
    e.config.retention = crate::config::RetentionRule::KeepLast { count: 0 };
    fs::write(e.root.join("memo"), "c").unwrap();
    e.rescan().unwrap();
    assert_eq!(e.checkpoint().status, Partial);
    assert_eq!(
        repo::list_snapshots(&e.db.lock().unwrap(), old.file_id)
            .unwrap()
            .len(),
        2
    );
    e.config.retention = crate::config::RetentionRule::KeepLast { count: 1 };
    e.rescan().unwrap();
    assert_eq!(e.checkpoint().status, Complete);
    assert_eq!(
        repo::list_snapshots(&e.db.lock().unwrap(), old.file_id)
            .unwrap()
            .len(),
        1
    );
}
