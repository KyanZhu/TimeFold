use super::*;
use crate::{
    events::{FolderScanProgress, ScanStatus::*},
    watcher::scan,
};
use tauri::Listener;

#[tokio::test]
async fn pause_at_last_item_reopen_twice_then_reconcile_once() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("library");
    let root = dir.path().join("watched");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("a"), "before").unwrap();
    let app = start(&base);
    let handle = app.handle().clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let listener = app.listen("folder:scan-progress", move |event| {
        let p: FolderScanProgress = serde_json::from_str(event.payload()).unwrap();
        if p.status == Running && p.scanned == 1 {
            tauri::async_runtime::block_on(toggle_folder_pause(
                p.folder_id,
                true,
                handle.clone(),
                handle.state(),
            ))
            .unwrap();
            tx.send(()).unwrap();
        }
    });
    let folder = add_folder(
        root.display().to_string(),
        None,
        app.handle().clone(),
        app.state(),
    )
    .await
    .unwrap();
    let id = folder.id;
    rx.recv_timeout(Duration::from_secs(8)).unwrap();
    app.unlisten(listener);
    close_on_exit(app.handle()).unwrap();
    drop(app);
    fs::write(root.join("b"), "added").unwrap();
    for restart in 1..=2 {
        let app = start(&base);
        let p = get_folder_scan_progress(id, app.state())
            .await
            .unwrap()
            .unwrap();
        assert_eq!((p.status, p.scanned, p.total), (Paused, 1, 1));
        assert_eq!(snapshots::list_files(id, app.state()).unwrap().len(), 1);
        let state = app.state::<AppState>();
        assert!(last_point(&state.db.lock().unwrap(), id) > 0);
        if restart == 2 {
            for _ in 0..5 {
                toggle_folder_pause(id, false, app.handle().clone(), app.state())
                    .await
                    .unwrap();
                toggle_folder_pause(id, true, app.handle().clone(), app.state())
                    .await
                    .unwrap();
            }
            toggle_folder_pause(id, false, app.handle().clone(), app.state())
                .await
                .unwrap();
            wait_until(|| scan::is_complete(&state.db.lock().unwrap(), &folder).unwrap());
            let p = get_folder_scan_progress(id, app.state())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(p.succeeded, 2);
            toggle_folder_pause(id, false, app.handle().clone(), app.state())
                .await
                .unwrap();
            assert_eq!(
                get_folder_scan_progress(id, app.state())
                    .await
                    .unwrap()
                    .unwrap()
                    .generation,
                p.generation
            );
            let files = snapshots::list_files(id, app.state()).unwrap();
            assert_eq!(files.len(), 2);
            assert!(files.iter().all(|f| f.snapshot_count == 1));
        }
        close_on_exit(app.handle()).unwrap();
    }
}

#[test]
fn exit_waits_for_inflight_write_without_finishing_an_open_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("library");
    let app = start(&base);
    let state = app.state::<AppState>();
    let db = state.db_arc();
    let lease = state.supervisor.lock().unwrap().begin_recovery(1).unwrap();
    assert!(close_with_timeout(app.handle(), Duration::from_millis(50)).is_err());
    assert!(state.supervisor.lock().unwrap().begin_recovery(1).is_err());
    drop(lease);
    db.lock().unwrap().execute_batch("BEGIN").unwrap();
    assert!(try_close(app.handle()).is_err());
    assert!(!db.lock().unwrap().is_autocommit());
    db.lock().unwrap().execute_batch("ROLLBACK").unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let writer = std::thread::spawn(move || {
        let mut c = db.lock().unwrap();
        let write = c.transaction().unwrap();
        repo::set_setting(&write, "inflight", "kept").unwrap();
        tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(150));
        write.commit().unwrap();
    });
    rx.recv().unwrap();
    let guard = state.supervisor.lock().unwrap();
    assert!(try_close(app.handle()).is_err());
    drop(guard);
    close_on_exit(app.handle()).unwrap();
    writer.join().unwrap();
    assert!(!base.join("db.sqlite-wal").exists());
    let (_, c, _) = Storage::start(&base).unwrap();
    assert_eq!(
        repo::get_setting(&c, "inflight").unwrap().as_deref(),
        Some("kept")
    );
}

#[tokio::test]
async fn malformed_checkpoints_reconcile_only_when_monitoring_is_enabled() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("library");
    let (_, db, _) = Storage::start(&base).unwrap();
    let mut folders = Vec::new();
    for (name, value) in [
        ("active", "X'7BFF7D'"),
        ("paused", "CAST(X'7BFF7D' AS TEXT)"),
    ] {
        let root = dir.path().join(name);
        fs::create_dir(&root).unwrap();
        fs::write(root.join("unseen"), name).unwrap();
        let folder =
            repo::insert_folder(&db, root.to_str().unwrap(), name, &Default::default()).unwrap();
        db.execute(
            &format!("INSERT INTO app_settings(key,value) VALUES (?,{value})"),
            [scan::key(folder.id)],
        )
        .unwrap();
        folders.push(folder);
    }
    let paused = folders[1].id;
    repo::toggle_folder_pause(&db, paused, true).unwrap();
    drop(db);
    for boot in 1..=2 {
        let app = start(&base);
        let state = app.state::<AppState>();
        let p = get_folder_scan_progress(paused, app.state())
            .await
            .unwrap()
            .unwrap();
        assert_eq!((p.status, p.scanned), (Paused, 0));
        assert!(snapshots::list_files(paused, app.state())
            .unwrap()
            .is_empty());
        let active = folders[0].id;
        if boot == 1 {
            wait_until(|| scan::is_complete(&state.db.lock().unwrap(), &folders[0]).unwrap());
            state
                .db
                .lock()
                .unwrap()
                .execute(
                    "UPDATE app_settings SET value=X'7BFF7D' WHERE key=?",
                    [scan::key(active)],
                )
                .unwrap();
            let pending = get_folder_scan_progress(active, app.state())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(pending.status, Pending);
            assert!(
                toggle_folder_pause(active, true, app.handle().clone(), app.state())
                    .await
                    .unwrap()
                    .paused
            );
            fs::write(dir.path().join("active/after-pause"), "later").unwrap();
        } else {
            toggle_folder_pause(paused, false, app.handle().clone(), app.state())
                .await
                .unwrap();
            wait_until(|| scan::is_complete(&state.db.lock().unwrap(), &folders[1]).unwrap());
            assert_eq!(
                get_folder_scan_progress(active, app.state())
                    .await
                    .unwrap()
                    .unwrap()
                    .status,
                Paused
            );
            for folder in &folders {
                let files = snapshots::list_files(folder.id, app.state()).unwrap();
                assert_eq!(files.len(), 1);
                assert_eq!(files[0].snapshot_count, 1);
            }
        }
        close_on_exit(app.handle()).unwrap();
    }
}

#[tokio::test]
async fn legacy_missing_key_reconciles_automatically_except_in_manual_mode() {
    for manual in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("library");
        let root = dir.path().join("watched");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("added"), "before").unwrap();
        let (_, conn, _) = Storage::start(&base).unwrap();
        let mut cfg = FolderConfig::default();
        if manual {
            cfg.trigger = crate::config::BackupTrigger::Manual;
        }
        let folder = repo::insert_folder(&conn, root.to_str().unwrap(), "test", &cfg).unwrap();
        repo::log_activity(&conn, folder.id, 0, "scan_complete", None, None, None).unwrap();
        drop(conn);
        let app = start(&base);
        let state = app.state::<AppState>();
        if manual {
            for paused in [true, false] {
                toggle_folder_pause(folder.id, paused, app.handle().clone(), app.state())
                    .await
                    .unwrap();
            }
            assert!(get_folder_scan_progress(folder.id, app.state())
                .await
                .unwrap()
                .is_none());
            assert!(snapshots::list_files(folder.id, app.state())
                .unwrap()
                .is_empty());
            assert_eq!(last_point(&state.db.lock().unwrap(), folder.id), 0);
        } else {
            wait_until(|| scan::is_complete(&state.db.lock().unwrap(), &folder).unwrap());
            assert_eq!(
                snapshots::list_files(folder.id, app.state()).unwrap().len(),
                1
            );
        }
        close_on_exit(app.handle()).unwrap();
    }
}
