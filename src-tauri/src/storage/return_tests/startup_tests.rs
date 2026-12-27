use super::*;

#[cfg(windows)]
#[test]
fn startup_journal_writer() {
    const WRITER: &str = "TIMEFOLD_SYNTHETIC_EARLY_COMMIT";
    if let Some(path) = std::env::var_os(WRITER) {
        let root = PathBuf::from(path);
        let db = existing(&root).unwrap();
        db.execute_batch("PRAGMA wal_autocheckpoint=0").unwrap();
        repo::set_setting(&db, "fixture", "early").unwrap();
        let watched = root.with_file_name("watched");
        fs::create_dir(&watched).unwrap();
        let id = repo::insert_folder(&db, watched.to_str().unwrap(), "watch", &Default::default())
            .unwrap()
            .id;
        assert_eq!(
            fs::metadata(root.join("db.sqlite-wal")).unwrap().len(),
            16512
        );
        let bytes = b"latest history";
        fs::write(watched.join("file"), bytes).unwrap();
        let cas = CasStore::new(root.join("cas"));
        let hash = cas.put(bytes).unwrap();
        let file = repo::upsert_file(&db, id, "file", false, None, 0).unwrap();
        repo::increment_cas_ref(&db, &hash, bytes.len() as i64).unwrap();
        repo::insert_snapshot(&db, file.id, &hash, bytes.len() as i64, 0, "manual").unwrap();
        folder::capture_manual(&db, &cas, id, Some("point note"))
            .unwrap()
            .unwrap();
        db.execute_batch("UPDATE snapshots SET note='newest version'")
            .unwrap();
        std::process::exit(0);
    }
}

#[cfg(windows)]
fn assert_unproven_start_rejected(mode: &str, missing: bool) {
    use sha2::{Digest, Sha256};
    use std::process::Command;
    // Independent SQLite check on a copy: integrity alone cannot tell an
    // earlier valid commit from the complete history.
    let counts = |root: &Path| {
        let copy = tempfile::tempdir().unwrap();
        for name in ["db.sqlite", "db.sqlite-wal", "db.sqlite-shm"] {
            if root.join(name).exists() {
                fs::copy(root.join(name), copy.path().join(name)).unwrap();
            }
        }
        let db = Connection::open(copy.path().join("db.sqlite")).unwrap();
        assert_eq!(
            db.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
        db.query_row(
            "SELECT (SELECT count(*) FROM snapshots),
                    (SELECT count(*) FROM folder_points),
                    (SELECT count(*) FROM snapshots WHERE note IS NOT NULL)
                        + (SELECT count(*) FROM folder_point_notes),
                    (SELECT count(*) FROM folders WHERE active=1 AND paused=0)",
            [],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            },
        )
        .unwrap()
    };
    let evidence = |root: &Path, step: &str| {
        println!(
            "{mode} {step}: integrity=ok (versions,points,notes,enabled watches)={:?}",
            counts(root)
        );
        for file in ["db.sqlite", "db.sqlite-wal", "db.sqlite-shm"] {
            if let Ok(bytes) = fs::read(root.join(file)) {
                println!(
                    "{file} bytes={} sha256={:x}",
                    bytes.len(),
                    Sha256::digest(&bytes)
                );
            } else {
                println!("{file} absent");
            }
        }
    };
    let (_tmp, local, old, new) = dual();
    let target = match mode {
        "default" => new.clone(),
        "custom" => local.join("custom"),
        _ => old.clone(),
    };
    if mode != "default" {
        let (mut current, db, _) = Storage::discover(&old, &local).unwrap();
        if mode == "legacy" {
            let plan = current.preview_selection(&old, Some(&db)).unwrap();
            current.queue_selection(plan, Some(&db)).unwrap();
        } else {
            fs::create_dir(&target).unwrap();
            let plan = current.plan(&db, Some(target.clone())).unwrap();
            current.queue(&db, plan).unwrap();
        }
        drop(db);
        assert_eq!(
            Storage::discover(&old, &local)
                .unwrap()
                .0
                .record
                .active
                .path,
            target
        );
    }
    assert!(Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "storage::return_tests::startup_tests::startup_journal_writer",
            "--nocapture"
        ])
        .env("TIMEFOLD_SYNTHETIC_EARLY_COMMIT", &target)
        .status()
        .unwrap()
        .success());
    let wal = target.join("db.sqlite-wal");
    assert_eq!(fs::metadata(&wal).unwrap().len(), 82432);
    evidence(&target, "complete");
    assert_eq!(counts(&target), (1, 1, 2, 1));
    fs::OpenOptions::new()
        .write(true)
        .open(wal)
        .unwrap()
        .set_len(16512)
        .unwrap();
    let expected = if missing {
        fs::remove_file(target.join("db.sqlite-shm")).unwrap();
        "storageWalIndexAbsent"
    } else {
        fs::write(target.join("db.sqlite-shm"), [0; 32768]).unwrap();
        "storageWalIndexBlank"
    };
    assert_eq!(counts(&target), (0, 0, 0, 1));
    evidence(&target, "truncated");
    let before = contents(&local);
    match Storage::discover(&old, &local) {
        Ok((s, db, _)) => {
            // Read only the two index headers, outside SQLite's lock bytes.
            // Observe the state before any test query or connection close.
            use std::io::Read;
            let mut headers = [0; 96];
            let header_changed = fs::File::open(target.join("db.sqlite-shm"))
                .and_then(|mut file| file.read_exact(&mut headers))
                .map(|_| headers != [0; 96]);
            println!("{mode}: SHM changed on return from discover={header_changed:?}");
            let versions: i64 = db
                .query_row("SELECT count(*) FROM snapshots", [], |r| r.get(0))
                .unwrap();
            let sizes = ["db.sqlite", "db.sqlite-wal", "db.sqlite-shm"]
                .map(|name| fs::metadata(target.join(name)).ok().map(|m| m.len()));
            println!("{mode}: connection returned before any watcher, versions={versions}, lengths={sizes:?}");
            let watches = repo::monitored_folders(&db)
                .unwrap()
                .iter()
                .filter(|f| !f.paused && Path::new(&f.path).exists())
                .count();
            drop(db);
            evidence(&target, "after unsafe open");
            panic!(
                "{mode}: opened {:?}, eligible watches={watches}, changed={}",
                s.record.active.path,
                before != contents(&local)
            );
        }
        Err(error) => {
            println!("{mode}: blocked {error}, no connection for watchers");
            evidence(&target, "after rejection");
            assert!(
                error.to_string().starts_with(&format!("{expected}|TFW1 ")),
                "{error}"
            );
            assert_eq!(before, contents(&local));
            assert!(Storage::discover(&old, &local).is_err());
            assert_eq!(before, contents(&local));
        }
    }
}

#[cfg(windows)]
#[test]
fn truncated_wal_zero_index_blocks_default() {
    assert_unproven_start_rejected("default", false);
}

#[cfg(windows)]
#[test]
fn truncated_wal_zero_index_blocks_migrated() {
    assert_unproven_start_rejected("custom", false);
}

#[cfg(windows)]
#[test]
fn truncated_wal_zero_index_blocks_selected() {
    assert_unproven_start_rejected("legacy", false);
}

#[cfg(windows)]
#[test]
fn truncated_wal_missing_index_blocks_default() {
    assert_unproven_start_rejected("default", true);
}

#[cfg(windows)]
#[test]
fn truncated_wal_missing_index_blocks_migrated() {
    assert_unproven_start_rejected("custom", true);
}

#[cfg(windows)]
#[test]
fn truncated_wal_missing_index_blocks_selected() {
    assert_unproven_start_rejected("legacy", true);
}

#[test]
fn default_wins_on_first_and_repeated_start_even_with_legacy_history() {
    for mode in ["fresh", "legacy", "both", "unreadable-legacy"] {
        let (_tmp, local, old) = sandbox();
        let new = local.join("TimeFold/data");
        if mode == "unreadable-legacy" {
            // Any attempt to enumerate this as a directory fails.
            fs::create_dir_all(old.parent().unwrap()).unwrap();
            fs::write(&old, b"not a directory").unwrap();
        } else if mode != "fresh" {
            let (_, db, _) = Storage::start(&old).unwrap();
            repo::set_setting(&db, "fixture", "legacy").unwrap();
            repo::insert_folder(
                &db,
                local.join("watched").to_str().unwrap(),
                "legacy",
                &Default::default(),
            )
            .unwrap();
        }
        let original = old.is_dir().then(|| contents(old.parent().unwrap()));
        if mode == "both" {
            let (_, db, _) = Storage::start(&new).unwrap();
            repo::set_setting(&db, "fixture", "default").unwrap();
        }
        for i in 0..3 {
            let (s, db, notice) = Storage::discover(&old, &local).unwrap();
            assert!(s.at_default() && notice.is_none());
            assert_eq!(s.record.active.path, new);
            assert_eq!(
                repo::get_setting(&db, "fixture").unwrap().as_deref(),
                (i != 0 || mode == "both").then_some("default")
            );
            repo::set_setting(&db, "fixture", "default").unwrap();
            assert!(repo::monitored_folders(&db).unwrap().is_empty());
            assert!(!choice_dir(&new).exists());
            assert_eq!(
                old.is_dir().then(|| contents(old.parent().unwrap())),
                original
            );
        }
    }
}

#[test]
fn untagged_default_upgrades_in_place_without_legacy_discovery() {
    let (_tmp, local, old) = sandbox();
    let new = local.join("TimeFold/data");
    fs::create_dir_all(new.join("cas")).unwrap();
    let db = Connection::open(new.join("db.sqlite")).unwrap();
    db::migrations::run(&db).unwrap();
    repo::set_setting(&db, "fixture", "old default").unwrap();
    drop(db);
    drop(Storage::start(&old).unwrap());
    let before = contents(old.parent().unwrap());
    for _ in 0..2 {
        let (s, db, notice) = Storage::discover(&old, &local).unwrap();
        assert!(notice.is_none() && s.at_default());
        assert_eq!(
            repo::get_setting(&db, "fixture").unwrap().unwrap(),
            "old default"
        );
        assert_eq!(before, contents(old.parent().unwrap()));
    }
}

#[test]
fn settings_legacy_preview_cancel_revalidate_pause_and_return() {
    let (_tmp, local, old, new) = dual();
    let db = existing(&old).unwrap();
    repo::set_setting(&db, "fixture", "legacy").unwrap();
    repo::insert_folder(
        &db,
        local.join("watched").to_str().unwrap(),
        "legacy",
        &Default::default(),
    )
    .unwrap();
    drop(db);
    let (mut current, db, notice) = Storage::discover(&old, &local).unwrap();
    assert!(notice.is_none() && current.at_default());
    let before = contents(old.parent().unwrap());
    drop(current.preview_selection(&old, Some(&db)).unwrap());
    assert!(!choice_dir(&new).exists());
    assert_eq!(before, contents(old.parent().unwrap()));
    let stale = current.preview_selection(&old, Some(&db)).unwrap();
    Storage::read(&old)
        .unwrap()
        .unwrap()
        .phase(Phase::Ready)
        .unwrap();
    assert!(current.queue_selection(stale, Some(&db)).is_err());
    assert!(!choice_dir(&new).exists());
    let controls = contents(&old.join(LOG));
    let plan = current.preview_selection(&old, Some(&db)).unwrap();
    current.queue_selection(plan, Some(&db)).unwrap();
    drop(db);
    for pass in 0..3 {
        let (mut s, db, notice) = Storage::discover(&old, &local).unwrap();
        assert_eq!(notice.is_some(), pass == 0);
        assert_eq!(s.record.active.path, old);
        assert_eq!(
            repo::get_setting(&db, "fixture").unwrap().unwrap(),
            "legacy"
        );
        assert!(repo::monitored_folders(&db).unwrap()[0].paused);
        assert_eq!(controls, contents(&old.join(LOG)));
        if pass == 2 {
            let plan = s.preview_selection(&new, Some(&db)).unwrap();
            s.queue_selection(plan, Some(&db)).unwrap();
        }
    }
    for _ in 0..2 {
        let (s, db, _) = Storage::discover(&old, &local).unwrap();
        assert_eq!(s.record.active.path, new);
        assert!(repo::get_setting(&db, "fixture").unwrap().is_none());
    }
}

#[test]
fn selected_legacy_offline_and_locked_default_both_fail_closed() {
    let (_tmp, local, old, new) = dual();
    let held = existing(&new).unwrap();
    held.execute_batch("BEGIN IMMEDIATE").unwrap();
    let before = contents(old.parent().unwrap());
    assert!(Storage::discover(&old, &local).is_err());
    assert_eq!(before, contents(old.parent().unwrap()));
    assert!(!choice_dir(&new).exists());
    drop(held);
    let (mut current, db, _) = Storage::discover(&old, &local).unwrap();
    let plan = current.preview_selection(&old, Some(&db)).unwrap();
    current.queue_selection(plan, Some(&db)).unwrap();
    drop(db);
    drop(Storage::discover(&old, &local).unwrap());
    let detached = local.join("detached");
    fs::rename(&old, &detached).unwrap();
    let before = contents(&local);
    for _ in 0..2 {
        assert!(Storage::discover(&old, &local).is_err());
        assert!(!old.exists());
        assert_eq!(contents(&local), before);
    }
    fs::rename(detached, &old).unwrap();
    assert_eq!(
        Storage::discover(&old, &local)
            .unwrap()
            .0
            .record
            .active
            .path,
        old
    );
}

#[test]
fn manual_legacy_preview_rejects_bad_logs_without_changing_startup() {
    for broken in ["record", "receipt", "wal", "marker"] {
        let (_tmp, local, old, new) = dual();
        let file = match broken {
            "record" => old.join(LOG).join("000000000000.json"),
            "receipt" => receipts(&old).join("000000000000.json"),
            "wal" => old.join("db.sqlite-wal"),
            _ => old.join(MARKER),
        };
        fs::write(file, b"broken").unwrap();
        let original = contents(old.parent().unwrap());
        for _ in 0..2 {
            let (s, db, notice) = Storage::discover(&old, &local).unwrap();
            assert!(s.at_default() && notice.is_none());
            assert!(s.preview_selection(&old, Some(&db)).is_err());
            assert_eq!(original, contents(old.parent().unwrap()));
            assert!(!choice_dir(&new).exists());
        }
    }
}

#[test]
fn invalid_or_incomplete_default_never_bootstraps_or_falls_back() {
    for name in [
        "db.sqlite",
        "db.sqlite-wal",
        "db.sqlite-shm",
        "db.sqlite-journal",
        COPYING,
        MARKER,
        "activity.log",
        ".storage-v1/000000000000.json",
    ] {
        let (_tmp, local, old) = sandbox();
        drop(Storage::start(&old).unwrap());
        let new = local.join("TimeFold/data");
        let file = new.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, b"preserve").unwrap();
        let before = contents(&local);
        for _ in 0..2 {
            assert!(Storage::discover(&old, &local).is_err(), "{name}");
            assert_eq!(before, contents(&local), "{name}");
        }
    }
}

#[test]
fn custom_migration_wins_over_legacy_and_missing_drive_never_replaced() {
    let (_tmp, local, old, new) = dual();
    let (mut s, db, _) = Storage::discover(&old, &local).unwrap();
    let target = local.join("custom");
    fs::create_dir(&target).unwrap();
    let plan = s.plan(&db, Some(target.clone())).unwrap();
    s.queue(&db, plan).unwrap();
    drop(db);
    let before = contents(old.parent().unwrap());
    for _ in 0..3 {
        assert_eq!(
            Storage::discover(&old, &local)
                .unwrap()
                .0
                .record
                .active
                .path,
            target
        );
    }
    let moved = local.join("offline");
    fs::rename(&target, &moved).unwrap();
    let saved = contents(&new);
    for _ in 0..2 {
        assert!(Storage::discover(&old, &local).is_err());
        assert!(!target.exists());
        assert_eq!(saved, contents(&new));
    }
    fs::rename(moved, &target).unwrap();
    assert_eq!(
        Storage::discover(&old, &local)
            .unwrap()
            .0
            .record
            .active
            .path,
        target
    );
    assert_eq!(before, contents(old.parent().unwrap()));
}
