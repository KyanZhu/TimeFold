use super::*;
use crate::{
    commands::{browse, recover},
    config::{BackupTrigger, RetentionRule},
    util::fs::check_restore_path,
};

fn refs(db: &Connection) -> Vec<(String, i64, i64)> {
    let mut stmt = db
        .prepare("SELECT content_hash, size_bytes, ref_count FROM cas_refs ORDER BY 1")
        .unwrap();
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap();
    rows.collect::<rusqlite::Result<_>>().unwrap()
}

fn check_db(db: &Connection) {
    let result: String = db
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(result, "ok");
    assert!(!db
        .prepare("PRAGMA foreign_key_check")
        .unwrap()
        .exists([])
        .unwrap());
}

fn assert_export(app: &tauri::App<MockRuntime>, id: i64, rel: &str, out: &Path, original: &[u8]) {
    let s = app.state::<AppState>();
    fs::create_dir(out).unwrap();
    let args: recover::BulkRecoverArgs = serde_json::from_value(serde_json::json!({
        "folderId":id,"mode":"export","destination":out,"selectedPaths":[rel],
        "snapshotPoint":{"kind":"latest"},"includeDeleted":true
    }))
    .unwrap();
    let result = recover::run_bulk_recover(args, app.handle(), &s.db, &s.cas).unwrap();
    assert_eq!(result.succeeded, 1);
    assert_eq!(fs::read(out.join(rel)).unwrap(), original);
}

// Hold the only blocking worker. Poll both IPC futures through submission,
// then stop and reuse the ID before either can run. No watcher or timer races.
#[test]
fn queued_manual_requests_expire_on_readd() {
    check_readd(false, false);
}

#[test]
fn queued_manual_requests_expire_on_readd_after_move() {
    check_readd(true, false);
}

#[test]
fn paused_requests_expire_on_readd() {
    check_readd(false, true);
    check_readd(true, true);
}

fn check_readd(moved: bool, paused: bool) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    rt.block_on(queued(moved, paused));
}

async fn queued(moved: bool, paused: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().join("control");
    if moved {
        let target = tmp.path().join("moved");
        fs::create_dir(&target).unwrap();
        let (mut storage, db, _) = Storage::start(&base).unwrap();
        let plan = storage.plan(&db, Some(target)).unwrap();
        storage.queue(&db, plan).unwrap();
    }
    let app = start(&base);
    let s = app.state::<AppState>();
    let root = tmp.path().join("watched");
    fs::create_dir(&root).unwrap();
    let path = root.join("memo.txt");
    fs::write(&path, b"original").unwrap();
    let cfg = FolderConfig {
        trigger: BackupTrigger::Manual,
        retention: RetentionRule::KeepLast { count: 1 },
        ..Default::default()
    };
    let add = |cfg| {
        add_folder(
            root.display().to_string(),
            Some(cfg),
            app.handle().clone(),
            app.state(),
        )
    };
    let id = add(cfg.clone()).await.unwrap().id;
    // A FIFO fence after the initial scan.
    tokio::task::spawn_blocking(|| ()).await.unwrap();
    if paused {
        toggle_folder_pause(id, true, app.handle().clone(), app.state())
            .await
            .unwrap();
    }
    let (snap, before_refs) = {
        let db = s.db.lock().unwrap();
        let f = repo::get_file_by_path(&db, id, "memo.txt")
            .unwrap()
            .unwrap();
        let snap = repo::get_latest_snapshot(&db, f.id).unwrap().unwrap();
        repo::set_file_note(&db, f.id, Some("file note")).unwrap();
        repo::set_snapshot_note(&db, snap.id, Some("retain-me")).unwrap();
        (snap, refs(&db))
    };
    let cas = s.data_dir.join("cas");
    let objects = bytes(&cas);
    let (release, gate) = std::sync::mpsc::channel();
    let hold =
        tokio::task::spawn_blocking(move || gate.recv_timeout(Duration::from_secs(10)).unwrap());
    fs::write(&path, b"pending").unwrap();
    let single = snapshots::trigger_manual_snapshot(
        snap.file_id,
        None,
        Some("stale".into()),
        app.handle().clone(),
        app.state(),
    );
    let whole = timeline::capture_folder(id, Some("stale".into()), app.state());
    tokio::pin!(single, whole);
    tokio::select! {
        biased;
        _ = &mut single => panic!("file request did not queue"),
        _ = &mut whole => panic!("folder request did not queue"),
        _ = tokio::task::yield_now() => {}
    }
    remove_folder(id, app.state()).await.unwrap();
    fs::write(&path, b"stopped only").unwrap();
    let mut new_cfg = FolderConfig {
        retention: RetentionRule::KeepLast { count: 10 },
        ..cfg
    };
    new_cfg.ignore_globs.push("memo.txt".into());
    assert_eq!(add(new_cfg.clone()).await.unwrap().id, id);
    release.send(()).unwrap();
    hold.await.unwrap();
    let results = (single.await, whole.await);
    tokio::task::spawn_blocking(|| ()).await.unwrap();
    println!("moved={moved} paused={paused} file and folder results={results:?}");
    assert!(results.0.is_err() && results.1.is_err());
    assert_eq!(fs::read(&path).unwrap(), b"stopped only");
    assert_eq!(bytes(&cas), objects);
    {
        let db = s.db.lock().unwrap();
        check_db(&db);
        assert_eq!(refs(&db), before_refs);
        assert_eq!(last_point(&db, id), 0);
        let f = repo::get_file_by_id(&db, snap.file_id).unwrap().unwrap();
        assert_eq!(f.note.as_deref(), Some("file note"));
        let saved = repo::list_snapshots(&db, f.id).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].id, snap.id);
        assert_eq!(saved[0].note.as_deref(), Some("retain-me"));
        assert_eq!(
            s.cas.get_verified(&saved[0].content_hash).unwrap(),
            b"original"
        );
    }
    assert_export(
        &app,
        id,
        "memo.txt",
        &tmp.path().join("export"),
        b"original",
    );
    assert_eq!(fs::read(&path).unwrap(), b"stopped only");
    toggle_folder_pause(id, true, app.handle().clone(), app.state())
        .await
        .unwrap();
    new_cfg.ignore_globs.clear();
    update_folder_config(id, new_cfg, app.handle().clone(), app.state())
        .await
        .unwrap();
    fs::write(&path, b"fresh manual").unwrap();
    snapshots::trigger_manual_snapshot(snap.file_id, None, None, app.handle().clone(), app.state())
        .await
        .unwrap();
    assert!(timeline::capture_folder(id, None, app.state())
        .await
        .unwrap()
        .is_some());
    s.supervisor.lock().unwrap().stop_all();
}

#[test]
fn archived_pages_include_deleted_history_only_while_stopped() {
    let tmp = tempfile::tempdir().unwrap();
    let app = start(&tmp.path().join("control"));
    let s = app.state::<AppState>();
    let id = {
        let db = s.db.lock().unwrap();
        let id = repo::insert_folder(&db, "fixture", "fixture", &Default::default())
            .unwrap()
            .id;
        let old = repo::upsert_file(&db, id, "a", false, None, 1).unwrap();
        repo::mark_file_deleted(&db, old.id, repo::now_unix()).unwrap();
        repo::upsert_file(&db, id, "b", false, None, 1).unwrap();
        id
    };
    for count in [1, 2, 1] {
        let all = snapshots::list_files(id, app.state()).unwrap();
        assert_eq!(all.len(), count);
        for offset in 0..=count {
            let page =
                snapshots::list_files_paged(id, Some(1), Some(offset as u32), app.state()).unwrap();
            assert_eq!(page["total"], count);
            assert_eq!(
                page["items"],
                serde_json::json!(&all[offset..(offset + 1).min(count)])
            );
        }
        let db = s.db.lock().unwrap();
        if count == 1 {
            repo::stop_watching(&db, id).unwrap();
        } else {
            repo::revive_folder(&db, id, &Default::default()).unwrap();
        }
    }
}

#[tokio::test]
async fn reopen_legacy_overlap_and_export_without_touching_storage() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().join("control");
    let root = tmp.path().join("recent");
    let library = root.join("library");
    fs::create_dir_all(&library).unwrap();
    let rel = "library/db.sqlite";
    let original = b"historical name";
    fs::write(root.join(rel), original).unwrap();
    let (mut storage, db, _) = Storage::start(&base).unwrap();
    let cas = CasStore::managed(storage.record.active.clone());
    let id = repo::insert_folder(&db, root.to_str().unwrap(), "recent", &Default::default())
        .unwrap()
        .id;
    let h = cas.put(original).unwrap();
    let f = repo::upsert_file(&db, id, rel, true, Some(&h), 0).unwrap();
    repo::increment_cas_ref(&db, &h, original.len() as i64).unwrap();
    let snap = repo::insert_snapshot(&db, f.id, &h, original.len() as i64, 0, "manual").unwrap();
    repo::set_snapshot_note(&db, snap.id, Some("keep")).unwrap();
    let point = folder::capture_manual(&db, &cas, id, Some("legacy"))
        .unwrap()
        .unwrap();
    let before = refs(&db);
    // Simulate the old soft-delete and switch before running the new
    // startup migration. The historic relative path now names the live DB.
    fs::remove_file(root.join(rel)).unwrap();
    repo::mark_file_deleted(&db, f.id, repo::now_unix()).unwrap();
    db.execute("UPDATE folders SET deleted_at=1 WHERE id=?", [id])
        .unwrap();
    let plan = storage.plan(&db, Some(library.clone())).unwrap();
    storage.queue(&db, plan).unwrap();
    let (db, notice) = storage.resume(db).unwrap();
    assert!(notice.unwrap().error.is_none());
    drop(db);
    drop(Storage::start(&base).unwrap());
    let app = start(&base);
    let s = app.state::<AppState>();
    assert_eq!(s.data_dir, library);
    assert!(list_folders(None, app.state()).unwrap().is_empty());
    assert_eq!(
        snapshots::list_files(id, app.state()).unwrap()[0].rel_path,
        rel
    );
    let control = bytes(&base.join(LOG));
    let pins = bytes(&receipts(&base));
    let objects = bytes(&library.join("cas"));
    let alias = tmp.path().join("alias");
    #[cfg(windows)]
    assert!(std::process::Command::new("powershell.exe")
        .args(["-NoProfile","-NonInteractive","-Command","New-Item -ItemType Junction -Path $env:TEST_ALIAS -Target $env:TEST_REAL -ErrorAction Stop | Out-Null"])
        .env("TEST_ALIAS",&alias).env("TEST_REAL",&library).current_dir(tmp.path()).status().unwrap().success());
    #[cfg(unix)]
    std::os::unix::fs::symlink(&library, &alias).unwrap();
    for dir in [
        &library,
        &library.join("cas"),
        &base,
        &receipts(&base),
        &alias,
    ] {
        assert!(browse::list_dir(dir, "", &[]).is_err());
        assert!(check_restore_path(&dir.join("absent/new")).is_err());
        assert!(add_folder(
            dir.display().to_string(),
            None,
            app.handle().clone(),
            app.state()
        )
        .await
        .is_err());
    }
    let entries = browse::list_dir(&root, "", &[]).unwrap();
    assert!(entries[0].protected && entries[0].items.is_none() && entries[0].size.is_none());
    assert!(add_folder(
        root.display().to_string(),
        None,
        app.handle().clone(),
        app.state()
    )
    .await
    .is_err());
    assert!(
        rewind::rewind_to(snap.id, true, app.handle().clone(), app.state())
            .await
            .is_err()
    );
    let out = tmp.path().join("export");
    assert_export(&app, id, rel, &out, original);
    let db = s.db.lock().unwrap();
    let mut req = folder::Request {
        folder_id: id,
        point_id: point,
        destination: None,
    };
    assert!(folder::preview(&db, &s.cas, &req).is_err());
    let out = tmp.path().join("manifest");
    fs::create_dir(&out).unwrap();
    req.destination = Some(out.display().to_string());
    let preview = folder::preview(&db, &s.cas, &req).unwrap();
    assert!(preview.current_unavailable);
    folder::restore(&db, &s.cas, &req, &preview.token, false).unwrap();
    assert_eq!(fs::read(out.join(rel)).unwrap(), original);
    assert_eq!(bytes(&base.join(LOG)), control);
    assert_eq!(bytes(&receipts(&base)), pins);
    assert_eq!(bytes(&library.join("cas")), objects);
    assert_eq!(refs(&db), before);
    assert_eq!(
        repo::get_snapshot(&db, snap.id)
            .unwrap()
            .unwrap()
            .note
            .as_deref(),
        Some("keep")
    );
    check_db(&db);
    let target = root.join("other");
    fs::create_dir(&target).unwrap();
    assert!(app
        .state::<Mutex<Storage>>()
        .lock()
        .unwrap()
        .plan(&db, Some(target))
        .is_err());
    // An active or paused row at either side of the boundary still blocks reopen.
    drop(db);
    #[cfg(windows)]
    close_on_exit(app.handle()).unwrap();
    for path in [&root, &library.join("cas"), &alias] {
        for paused in [true, false] {
            existing(&library)
                .unwrap()
                .execute(
                    "UPDATE folders SET active=1,paused=?,path=? WHERE id=?",
                    rusqlite::params![paused, path.to_str().unwrap(), id],
                )
                .unwrap();
            let e = Storage::start(&base).err().unwrap().to_string();
            assert!(e.contains("Overlaps a watched folder"), "{e}");
        }
    }
}
