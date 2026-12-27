use super::*;
use crate::{commands::rewind::write_snapshot_to_disk, db::repo, store::cas::CasStore};
use sha2::{Digest, Sha256};
use std::sync::Arc;
// Some platforms expose their system temp directory via a symlink.
fn tempdir() -> std::io::Result<tempfile::TempDir> {
    let root = ignore::strip_verbatim(std::env::temp_dir().canonicalize()?);
    tempfile::tempdir_in(root)
}

fn folder(path: &Path, name: &str) -> PathBuf {
    let dir = path.join(name);
    fs::create_dir(&dir).unwrap();
    dir
}

fn assert_success(result: Option<Notice>) {
    let error = result.expect("migration notice").error;
    assert!(error.is_none(), "{error:?}");
}

fn history(conn: &Connection, path: &Path) -> Vec<(i64, String, String)> {
    let cas = CasStore::new(path.join("cas"));
    let mut stmt = conn
        .prepare("SELECT id,content_hash,coalesce(note,'') FROM snapshots ORDER BY id")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get::<_, String>(1)?, r.get(2)?)))
        .unwrap()
        .map(|r| {
            let row = r.unwrap();
            assert_eq!(
                hex::encode(Sha256::digest(cas.get_verified(&row.1).unwrap())),
                row.1
            );
            row
        })
        .collect()
}

#[test]
fn legacy_live_wal_history_restore_and_return_to_fresh_default() {
    let tmp = tempdir().unwrap();
    let base = folder(tmp.path(), "default");
    let watched = folder(tmp.path(), "watched");
    let target = folder(tmp.path(), "中文 备份");
    let old = Connection::open(base.join("db.sqlite")).unwrap();
    db::migrations::run(&old).unwrap();
    let cas = CasStore::new(folder(&base, "cas"));
    let folder_id =
        repo::insert_folder(&old, watched.to_str().unwrap(), "合成", &Default::default())
            .unwrap()
            .id;
    let file = repo::upsert_file(&old, folder_id, "doc.txt", false, None, 1).unwrap();
    for (bytes, compress) in [(b"first".as_slice(), false), (b"second".as_slice(), true)] {
        let hash = cas.put_with_compression(bytes, compress).unwrap();
        repo::increment_cas_ref(&old, &hash, bytes.len() as i64).unwrap();
        repo::insert_snapshot(&old, file.id, &hash, bytes.len() as i64, 0, "manual").unwrap();
        repo::update_file_hash(&old, file.id, &hash, 2).unwrap();
    }
    old.execute_batch("UPDATE snapshots SET note='历史'; CREATE TABLE future_snapshots(seq INTEGER PRIMARY KEY); INSERT INTO future_snapshots VALUES(12);").unwrap();
    repo::set_setting(&old, "global_settings", r#"{"log_level":"debug"}"#).unwrap();
    fs::write(folder(&base, "manifests").join("future.bin"), b"manifest").unwrap();
    fs::write(base.join("activity.log"), b"event").unwrap();
    let before = history(&old, &base);
    drop(old);
    let (mut storage, conn, notice) = Storage::start(&base).unwrap();
    assert!(notice.is_none());
    let plan = storage.plan(&conn, Some(target.clone())).unwrap();
    assert!(plan.bytes > 0 && plan.free > plan.bytes);
    storage.queue(&conn, plan.clone()).unwrap();
    // Exercise live backup with a second connection after startup. A new
    // startup must refuse a database that another writer is still using.
    let old = existing(&base).unwrap();
    repo::set_setting(&old, "language", "zh-CN").unwrap();
    assert!(base.join("db.sqlite-wal").metadata().unwrap().len() > 32);
    #[cfg(windows)]
    assert_eq!(
        Storage::start(&base).err().unwrap().to_string(),
        "storageLocked"
    );
    let (conn, notice) = storage.resume(conn).unwrap();
    storage.check_receipts().unwrap();
    let active = storage;
    assert_success(notice);
    assert_eq!(active.record.active.path, target);
    assert_eq!(history(&conn, &target), before);
    assert_eq!(crate::language::read(&conn).unwrap(), "zh-CN");
    assert_eq!(
        repo::get_setting(&conn, "global_settings").unwrap(),
        repo::get_setting(&old, "global_settings").unwrap()
    );
    assert_eq!(
        conn.query_row("SELECT seq FROM future_snapshots", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        12
    );
    assert_eq!(
        fs::read(target.join("manifests/future.bin")).unwrap(),
        b"manifest"
    );
    assert_eq!(fs::read(target.join("activity.log")).unwrap(), b"event");
    drop(conn);
    let (mut storage, conn, notice) = Storage::start(&base).unwrap();
    assert!(notice.is_none());
    assert!(storage.queue(&conn, plan).is_err());
    let db = Arc::new(Mutex::new(conn));
    let managed = CasStore::managed(storage.record.active.clone());
    let out = watched.join("doc.txt");
    write_snapshot_to_disk(&db, &managed, file.id, &out, &before[0].1).unwrap();
    assert_eq!(fs::read(out).unwrap(), b"first");
    let conn = db.lock().unwrap();
    repo::set_setting(&conn, "language", "en").unwrap();
    let new_hash = managed.put(b"after").unwrap();
    repo::increment_cas_ref(&conn, &new_hash, 5).unwrap();
    repo::insert_snapshot(&conn, file.id, &new_hash, 5, 0, "manual").unwrap();
    let latest = history(&conn, &target);
    assert_eq!(latest.len(), 3);
    assert!(storage.plan(&conn, Some(base.clone())).is_err());
    let back = storage.plan(&conn, None).unwrap();
    assert_ne!(back.target, base);
    storage.queue(&conn, back.clone()).unwrap();
    drop(conn);
    drop(db);
    let (s, db, notice) = Storage::start(&base).unwrap();
    assert_success(notice);
    assert_eq!(s.record.active.path, back.target);
    assert!(s.record.active.default);
    assert_eq!(history(&db, &back.target), latest);
    assert_eq!(crate::language::read(&db).unwrap(), "en");
    assert_eq!(history(&old, &base), before);
    assert_eq!(crate::language::read(&old).unwrap(), "zh-CN");
    assert_eq!(history(&existing(&target).unwrap(), &target), latest);
    drop(db);
    assert_eq!(
        Storage::start(&base).unwrap().0.record.active.path,
        back.target
    );
}

#[test]
fn conflict_after_confirmation_and_interrupted_copy_never_merge() {
    let tmp = tempdir().unwrap();
    let base = tmp.path().join("initial");
    let dest = folder(tmp.path(), "custom");
    let (mut storage, conn, _) = Storage::start(&base).unwrap();
    let plan = storage.plan(&conn, Some(dest.clone())).unwrap();
    storage.queue(&conn, plan.clone()).unwrap();
    assert!(storage.queue(&conn, plan.clone()).is_err());
    fs::write(dest.join("db.sqlite"), b"unrelated").unwrap();
    drop(conn);
    let (mut storage, conn, notice) = Storage::start(&base).unwrap();
    assert!(notice.unwrap().error.is_some());
    assert_eq!(storage.record.active.path, base);
    assert!(storage.plan(&conn, Some(dest.clone())).is_err());
    assert_eq!(fs::read(dest.join("db.sqlite")).unwrap(), b"unrelated");
    let partial = folder(tmp.path(), "partial");
    let plan = storage.plan(&conn, Some(partial.clone())).unwrap();
    storage.phase(Phase::Copying(plan)).unwrap();
    fs::write(partial.join("db.sqlite"), b"incomplete").unwrap();
    fs::write(base.join(LOG).join("uncommitted.tmp"), b"{").unwrap();
    drop(conn);
    let (s, _, notice) = Storage::start(&base).unwrap();
    assert!(notice.unwrap().error.unwrap().contains("Interrupted"));
    assert_eq!(s.record.active.path, base);
    assert_eq!(fs::read(partial.join("db.sqlite")).unwrap(), b"incomplete");
    assert!(Storage::start(&base).unwrap().2.is_none());
}

#[test]
fn missing_drive_wrong_library_missing_db_and_broken_config_fail_closed() {
    let tmp = tempdir().unwrap();
    let base = tmp.path().join("default");
    let dest = folder(tmp.path(), "备份库");
    let (mut s, conn, _) = Storage::start(&base).unwrap();
    let plan = s.plan(&conn, Some(dest.clone())).unwrap();
    s.queue(&conn, plan).unwrap();
    drop(conn);
    let (s, conn, notice) = Storage::start(&base).unwrap();
    assert_success(notice);
    drop(conn);
    let cas = CasStore::managed(s.record.active.clone());
    let offline = tmp.path().join("offline");
    fs::rename(&dest, &offline).unwrap();
    assert!(cas.put(b"x").is_err());
    assert!(Storage::start(&base).is_err());
    assert!(!dest.exists());
    fs::rename(&offline, &dest).unwrap();
    let real = dest.join("db.sqlite");
    fs::rename(&real, dest.join("saved")).unwrap();
    assert!(Storage::start(&base).is_err());
    assert!(!real.exists());
    fs::copy(base.join("db.sqlite"), &real).unwrap();
    assert!(Storage::start(&base).is_err());
    fs::remove_file(&real).unwrap();
    fs::rename(dest.join("saved"), &real).unwrap();
    assert_eq!(Storage::start(&base).unwrap().0.record.active.path, dest);
    fs::rename(base.join(LOG), base.join("saved-log")).unwrap();
    assert!(Storage::start(&base).is_err());
    fs::rename(base.join("saved-log"), base.join(LOG)).unwrap();
    fs::write(base.join(LOG).join(format!("{:012}.json", s.seq - 1)), b"{").unwrap();
    assert!(Storage::start(&base).is_err());
}

#[test]
fn bad_hash_missing_blob_and_database_errors_do_not_publish() {
    for fault in ["corrupt", "missing", "foreign key"] {
        let tmp = tempdir().unwrap();
        let base = tmp.path().join("default");
        let target = folder(tmp.path(), "dest");
        let (mut s, c, _) = Storage::start(&base).unwrap();
        let cas = CasStore::managed(s.record.active.clone());
        let hash = cas.put(b"original").unwrap();
        repo::increment_cas_ref(&c, &hash, 8).unwrap();
        let plan = s.plan(&c, Some(target.clone())).unwrap();
        s.queue(&c, plan).unwrap();
        match fault {
            "corrupt"=>fs::write(base.join("cas").join(&hash[..2]).join(&hash[2..4]).join(&hash),b"modified").unwrap(),
            "missing"=>cas.remove(&hash).unwrap(),
            _=>c.execute_batch("PRAGMA foreign_keys=OFF; INSERT INTO files(folder_id,rel_path,last_modified) VALUES(-1,'bad',0);").unwrap()
        }
        drop(c);
        let (s, _, notice) = Storage::start(&base).unwrap();
        let error = notice.unwrap().error.unwrap();
        assert_eq!(s.record.active.path, base);
        if fault == "missing" {
            assert!(error.contains(&hash), "{error}");
            assert!(fs::read_dir(&target).unwrap().next().is_none());
        } else {
            assert!(target.join("db.sqlite").exists());
        }
    }
}

#[test]
fn denies_nested_paths_low_space_replaced_target_and_watched_folders() {
    let tmp = tempdir().unwrap();
    let base = tmp.path().join("default");
    let (mut storage, conn, _) = Storage::start(&base).unwrap();
    assert!(capacity(100, 50).is_err());
    for path in [
        base.clone(),
        folder(&base, "child"),
        tmp.path().into(),
        base.join(".."),
        PathBuf::from("relative"),
    ] {
        assert!(storage.plan(&conn, Some(path)).is_err());
    }
    let watched = folder(tmp.path(), "watched");
    let nested = folder(&watched, "nested");
    let plan = storage.plan(&conn, Some(nested.clone())).unwrap();
    let f = repo::insert_folder(
        &conn,
        watched.to_str().unwrap(),
        "test",
        &Default::default(),
    )
    .unwrap();
    repo::toggle_folder_pause(&conn, f.id, true).unwrap();
    assert!(storage.queue(&conn, plan).is_err());
    assert!(storage.plan(&conn, Some(nested)).is_err());
    let target = folder(tmp.path(), "target");
    let plan = storage.plan(&conn, Some(target.clone())).unwrap();
    fs::rename(&target, tmp.path().join("detached")).unwrap();
    fs::create_dir(&target).unwrap();
    assert!(storage.queue(&conn, plan).is_err());
    ignore::protect_path(&target);
    assert!(ignore::check_watch(tmp.path()).is_err());
    assert!(ignore::check_watch(&folder(&target, "child")).is_err());
}

#[test]
fn old_log_or_missing_default_cannot_start_a_second_library() {
    let tmp = tempdir().unwrap();
    let base = tmp.path().join("default");
    let dest = folder(tmp.path(), "target");
    let (mut s, conn, _) = Storage::start(&base).unwrap();
    let plan = s.plan(&conn, Some(dest.clone())).unwrap();
    s.queue(&conn, plan).unwrap();
    drop(conn);
    let (s, c, notice) = Storage::start(&base).unwrap();
    assert_success(notice);
    repo::set_setting(&c, "after", "new").unwrap();
    drop(c);
    let saved = tmp.path().join("saved");
    fs::rename(&base, &saved).unwrap();
    assert!(Storage::start(&base).is_err());
    assert!(!base.exists());
    fs::rename(&saved, &base).unwrap();
    let tip = base.join(LOG).join(format!("{:012}.json", s.seq - 1));
    fs::rename(&tip, &saved).unwrap();
    assert!(Storage::start(&base).is_err());
    fs::rename(&saved, &tip).unwrap();
    let (s, c, _) = Storage::start(&base).unwrap();
    assert_eq!(s.record.active.path, dest);
    assert_eq!(repo::get_setting(&c, "after").unwrap().unwrap(), "new");
}

#[test]
fn inaccessible_source_and_linked_data_do_not_switch() {
    let tmp = tempdir().unwrap();
    let base = tmp.path().join("default");
    let dest = folder(tmp.path(), "target");
    let (mut s, conn, _) = Storage::start(&base).unwrap();
    let file = base.join("future.bin");
    fs::write(&file, b"important").unwrap();
    let plan = s.plan(&conn, Some(dest.clone())).unwrap();
    s.queue(&conn, plan).unwrap();
    drop(conn);
    #[cfg(windows)]
    let _locked = {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&file)
            .unwrap()
    };
    #[cfg(unix)]
    std::os::unix::fs::symlink(&file, base.join("link")).unwrap();
    let (s, _, notice) = Storage::start(&base).unwrap();
    assert!(notice.unwrap().error.is_some());
    assert_eq!(s.record.active.path, base);
    #[cfg(windows)]
    drop(_locked);
    fs::hard_link(&file, tmp.path().join("alias")).unwrap();
    assert!(paths::plain(&file).is_err());
}

#[test]
fn junction_or_symlink_ancestor_cannot_bypass_preview() {
    let tmp = tempdir().unwrap();
    let base = tmp.path().join("default");
    let real = folder(tmp.path(), "real");
    folder(&real, "empty");
    let alias = tmp.path().join("alias");
    #[cfg(windows)]
    {
        let status=std::process::Command::new("powershell.exe")
           .args(["-NoProfile","-NonInteractive","-Command","New-Item -ItemType Junction -Path $env:TEST_ALIAS -Target $env:TEST_REAL -ErrorAction Stop | Out-Null"])
           .env("TEST_ALIAS",&alias).env("TEST_REAL",&real).current_dir(tmp.path()).status().unwrap();
        assert!(status.success());
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    let (s, conn, _) = Storage::start(&base).unwrap();
    assert!(s.plan(&conn, Some(alias.join("empty"))).is_err());
    assert!(s.plan(&conn, Some(real.join("empty"))).is_ok());
}

#[test]
fn interrupted_initialization_reuses_the_declared_library() {
    let tmp = tempdir().unwrap();
    let base = folder(tmp.path(), "new");
    let s = Storage::bootstrap(base.clone()).unwrap();
    let id = s.record.active.id;
    assert!(!base.join("db.sqlite").exists());
    let (s, _, _) = Storage::start(&base).unwrap();
    assert_eq!(id, s.record.active.id);
    assert_eq!(s.record.phase, Phase::Ready);
}

#[test]
fn post_switch_snapshot_log_and_gc_only_touch_the_active_library() {
    use crate::{
        watcher::supervisor::{snapshot_file, Supervisor},
        AppState,
    };
    use tauri::{
        test::{mock_builder, mock_context, noop_assets},
        Manager,
    };
    let tmp = tempdir().unwrap();
    let base = tmp.path().join("default");
    let dest = folder(tmp.path(), "target");
    let watched = folder(tmp.path(), "watched");
    let config = crate::config::FolderConfig::default();
    let (mut s, conn, _) = Storage::start(&base).unwrap();
    let folder_id = repo::insert_folder(&conn, watched.to_str().unwrap(), "watched", &config)
        .unwrap()
        .id;
    let source = CasStore::managed(s.record.active.clone());
    let unused = source.put(b"orphan").unwrap();
    repo::increment_cas_ref(&conn, &unused, 6).unwrap();
    repo::decrement_cas_ref(&conn, &unused).unwrap();
    let plan = s.plan(&conn, Some(dest.clone())).unwrap();
    s.queue(&conn, plan).unwrap();
    drop(conn);
    let (s, conn, notice) = Storage::start(&base).unwrap();
    assert_success(notice);
    let db = Arc::new(Mutex::new(conn));
    let cas = Arc::new(CasStore::managed(s.record.active.clone()));
    let app = mock_builder().build(mock_context(noop_assets())).unwrap();
    app.manage(AppState {
        db: db.clone(),
        cas: cas.clone(),
        activity_log_path: dest.join("activity.log"),
        data_dir: dest.clone(),
        supervisor: Mutex::new(Supervisor::new()),
        close_to_tray: Arc::new(Mutex::new(false)),
    });
    let path = watched.join("file.txt");
    fs::write(&path, b"after migration").unwrap();
    let new = snapshot_file(
        folder_id,
        &path,
        "file.txt",
        &config,
        &db,
        &cas,
        app.handle(),
        false,
        "change",
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        crate::snapshot::retention::gc(&db.lock().unwrap(), &cas).unwrap(),
        1
    );
    assert!(!cas.exists(&unused));
    assert!(source.exists(&unused));
    assert_eq!(
        cas.get_verified(&new.content_hash).unwrap(),
        b"after migration"
    );
    assert!(!source.exists(&new.content_hash));
    assert!(dest.join("activity.log").is_file());
    assert!(!base.join("activity.log").exists());
    assert!(history(&existing(&base).unwrap(), &base).is_empty());
}

#[test]
fn folder_only_objects_survive_migration_gc_and_return() {
    use crate::snapshot::{folder as points, retention};
    let temp = tempdir().unwrap();
    let base = temp.path().join("default");
    let target = folder(temp.path(), "destination");
    let root = folder(temp.path(), "watched");
    let (mut storage, db, _) = Storage::start(&base).unwrap();
    let id = repo::insert_folder(&db, root.to_str().unwrap(), "test", &Default::default())
        .unwrap()
        .id;
    let cas = CasStore::managed(storage.record.active.clone());
    fs::write(root.join("a"), b"folder only").unwrap();
    fs::write(root.join("b"), b"folder only").unwrap();
    folder(&root, "empty");
    let point_id = points::capture_manual(&db, &cas, id, Some("目录"))
        .unwrap()
        .unwrap();
    let hash: String = db
        .query_row("SELECT content_hash FROM point_objects", [], |r| r.get(0))
        .unwrap();
    let file = repo::upsert_file(&db, id, "a", false, Some(&hash), 1).unwrap();
    repo::increment_cas_ref(&db, &hash, 11).unwrap();
    let snapshot = repo::insert_snapshot(&db, file.id, &hash, 11, 0, "change").unwrap();
    repo::delete_snapshot(&db, snapshot.id).unwrap();
    assert!(history(&db, &base).is_empty());
    let expected = serde_json::to_value(points::timeline(&db, &cas, id).unwrap()).unwrap();
    assert_eq!(expected["points"][0]["note"], "目录");
    let plan = storage.plan(&db, Some(target.clone())).unwrap();
    storage.queue(&db, plan).unwrap();
    drop(db);
    for returning in [false, true] {
        let (mut s, db, notice) = Storage::start(&base).unwrap();
        assert_success(notice);
        assert_eq!(s.record.active.default, returning);
        let cas = CasStore::managed(s.record.active.clone());
        assert_eq!(
            db.query_row(
                "SELECT ref_count FROM cas_refs WHERE content_hash=?",
                [&hash],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
        assert_eq!(retention::gc(&db, &cas).unwrap(), 0);
        assert_eq!(
            serde_json::to_value(points::timeline(&db, &cas, id).unwrap()).unwrap(),
            expected
        );
        let out = folder(temp.path(), if returning { "back" } else { "out" });
        let req = points::Request {
            folder_id: id,
            point_id,
            destination: Some(out.to_str().unwrap().into()),
        };
        let preview = points::preview(&db, &cas, &req).unwrap();
        points::restore(&db, &cas, &req, &preview.token, false).unwrap();
        for name in ["a", "b"] {
            assert_eq!(fs::read(out.join(name)).unwrap(), b"folder only");
        }
        assert!(out.join("empty").is_dir());
        if !returning {
            let plan = s.plan(&db, None).unwrap();
            s.queue(&db, plan).unwrap();
        } else {
            repo::hard_delete_folder(&db, id).unwrap();
            assert_eq!(retention::gc(&db, &cas).unwrap(), 1);
            assert!(!cas.exists(&hash));
        }
    }
}

#[test]
fn damaged_folder_history_cannot_be_activated() {
    for fault in [
        "UPDATE folder_points SET manifest='{}'",
        "DELETE FROM point_objects",
        "UPDATE cas_refs SET ref_count=0",
        "DROP TABLE folder_point_notes",
    ] {
        let temp = tempdir().unwrap();
        let base = temp.path().join("default");
        let target = folder(temp.path(), "target");
        let root = folder(temp.path(), "watched");
        let (mut s, db, _) = Storage::start(&base).unwrap();
        let id = repo::insert_folder(&db, root.to_str().unwrap(), "test", &Default::default())
            .unwrap()
            .id;
        let cas = CasStore::managed(s.record.active.clone());
        fs::write(root.join("one"), b"pinned").unwrap();
        crate::snapshot::folder::capture_manual(&db, &cas, id, Some("remember"))
            .unwrap()
            .unwrap();
        let plan = s.plan(&db, Some(target.clone())).unwrap();
        s.queue(&db, plan).unwrap();
        db.execute_batch(fault).unwrap();
        if fault == "DELETE FROM point_objects" {
            assert!(crate::snapshot::retention::gc(&db, &cas).is_err());
            assert!(cas.exists(&hex::encode(Sha256::digest(b"pinned"))));
        }
        drop(db);
        if fault.starts_with("DROP") {
            assert!(Storage::start(&base).is_err());
        } else {
            let (s, _, notice) = Storage::start(&base).unwrap();
            assert!(notice.unwrap().error.is_some());
            assert_eq!(s.record.active.path, base);
        }
        assert!(!target.join(MARKER).exists());
        assert_eq!(fs::read(root.join("one")).unwrap(), b"pinned");
    }
}
