use super::*;
use crate::{db::repo, snapshot::folder, store::cas::CasStore};

fn sandbox() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let local = ignore::strip_verbatim(dir.path().canonicalize().unwrap())
        .join("Users/Fixture/AppData/Local");
    fs::create_dir_all(&local).unwrap();
    let legacy = local.join("zfiletimemachine/ZFileTimeMachine/data");
    (dir, local, legacy)
}

#[test]
fn fresh_discovery_and_missing_receipts_never_hide_a_library() {
    let (_tmp, local, old) = sandbox();
    let new = local.join("TimeFold/data");
    let (storage, db, _) = Storage::discover(&old, &local).unwrap();
    assert!(storage.at_default());
    assert_eq!(storage.record.active.path, new);
    assert!(!old.exists());
    drop(db);
    fs::rename(&new, local.join("removed")).unwrap();
    assert!(Storage::discover(&old, &local).is_err());
    assert!(!old.exists() && !new.exists());
    fs::create_dir_all(&old).unwrap();
    fs::write(old.join("db.sqlite"), b"unrelated").unwrap();
    assert!(Storage::discover(&old, &local).is_err());
}

#[test]
fn legacy_config_and_pending_return_survive_upgrade() {
    let (_tmp, local, old) = sandbox();
    let custom = local.join("custom");
    fs::create_dir(&custom).unwrap();
    let (mut storage, db, _) = Storage::start(&old).unwrap();
    repo::set_setting(&db, "language", "zh-CN").unwrap();
    let plan = storage.plan(&db, Some(custom.clone())).unwrap();
    storage.queue(&db, plan).unwrap();
    drop(db);
    let (mut storage, db, _) = Storage::start(&old).unwrap();
    let plan = storage.plan(&db, None).unwrap();
    let expected = plan.target.clone();
    storage.queue(&db, plan).unwrap();
    drop(db);
    let (mut storage, db, notice) = Storage::discover(&old, &local).unwrap();
    assert!(notice.unwrap().error.is_none());
    assert_eq!(storage.record.active.path, expected);
    assert!(!storage.at_default());
    assert!(!local.join("TimeFold").exists());
    let plan = storage.plan(&db, None).unwrap();
    assert_eq!(plan.target, local.join("TimeFold/data"));
    assert!(!local.join("TimeFold").exists());
    storage.queue(&db, plan).unwrap();
    drop(db);
    let (storage, db, notice) = Storage::discover(&old, &local).unwrap();
    assert!(notice.unwrap().error.is_none());
    assert!(storage.at_default());
    assert_eq!(crate::language::read(&db).unwrap(), "zh-CN");
    assert!(expected.join("db.sqlite").exists());
}

#[test]
fn timefold_parent_via_independent_storage_round_trips_shared_objects() {
    let (_tmp, local, old) = sandbox();
    let parent = local.join("TimeFold");
    let new = parent.join("data");
    let staging = local.join("TimeFold-tmp");
    let watched = local.join("watched");
    for dir in [&parent, &staging, &watched] {
        fs::create_dir(dir).unwrap();
    }
    let (mut s, db, _) = Storage::start(&old).unwrap();
    let id = repo::insert_folder(
        &db,
        watched.to_str().unwrap(),
        "fixture",
        &Default::default(),
    )
    .unwrap()
    .id;
    let file = repo::upsert_file(&db, id, "a.txt", false, None, 0).unwrap();
    let cas = CasStore::managed(s.record.active.clone());
    let hash = cas.put(b"first").unwrap();
    repo::increment_cas_ref(&db, &hash, 5).unwrap();
    repo::insert_snapshot(&db, file.id, &hash, 5, 0, "manual").unwrap();
    db.execute_batch("UPDATE snapshots SET note='first note'")
        .unwrap();
    let plan = s.plan(&db, Some(parent.clone())).unwrap();
    s.queue(&db, plan).unwrap();
    drop(db);
    let (mut s, db, notice) = Storage::discover(&old, &local).unwrap();
    assert!(notice.unwrap().error.is_none());
    assert_eq!(s.record.active.path, parent);
    assert!(s
        .plan(&db, None)
        .unwrap_err()
        .to_string()
        .contains("separate empty folder"));
    assert!(!new.exists());
    fs::write(watched.join("a.txt"), b"second").unwrap();
    let cas = CasStore::managed(s.record.active.clone());
    let point_id = folder::capture_manual(&db, &cas, id, Some("folder note"))
        .unwrap()
        .unwrap();
    let hash = cas.put(b"second").unwrap();
    repo::increment_cas_ref(&db, &hash, 6).unwrap();
    repo::insert_snapshot(&db, file.id, &hash, 6, 1, "change").unwrap();
    let plan = s.plan(&db, Some(staging.clone())).unwrap();
    s.queue(&db, plan).unwrap();
    drop(db);
    let (mut s, db, notice) = Storage::discover(&old, &local).unwrap();
    assert!(notice.unwrap().error.is_none());
    assert_eq!(s.record.active.path, staging);
    let plan = s.plan(&db, None).unwrap();
    assert_eq!(plan.target, new);
    s.queue(&db, plan).unwrap();
    drop(db);
    let (mut s, db, notice) = Storage::discover(&old, &local).unwrap();
    assert!(notice.unwrap().error.is_none());
    assert_eq!(s.record.active.path, new);
    assert!(s.plan(&db, None).is_err());
    assert!(parent.join("db.sqlite").exists() && !new.join("data").exists());
    let cas = CasStore::managed(s.record.active.clone());
    let snaps = repo::list_snapshots(&db, file.id).unwrap();
    assert_eq!(snaps[1].note.as_deref(), Some("first note"));
    assert_eq!(cas.get_verified(&snaps[1].content_hash).unwrap(), b"first");
    assert_eq!(cas.get_verified(&snaps[0].content_hash).unwrap(), b"second");
    let timeline = serde_json::to_value(folder::timeline(&db, &cas, id).unwrap()).unwrap();
    assert_eq!(timeline["points"][0]["note"], "folder note");
    let out = local.join("export");
    fs::create_dir(&out).unwrap();
    let req = folder::Request {
        folder_id: id,
        point_id,
        destination: Some(out.to_str().unwrap().into()),
    };
    let preview = folder::preview(&db, &cas, &req).unwrap();
    folder::restore(&db, &cas, &req, &preview.token, false).unwrap();
    assert_eq!(fs::read(out.join("a.txt")).unwrap(), b"second");
    let other = local.join("other");
    fs::create_dir(&other).unwrap();
    let plan = s.plan(&db, Some(other)).unwrap();
    s.queue(&db, plan).unwrap();
    drop(db);
    let (mut s, db, notice) = Storage::discover(&old, &local).unwrap();
    assert!(notice.unwrap().error.is_none());
    let back = s.plan(&db, None).unwrap();
    assert_eq!(back.target.parent(), Some(new.as_path()));
    s.queue(&db, back).unwrap();
    drop(db);
    let (s, db, notice) = Storage::discover(&old, &local).unwrap();
    assert!(notice.unwrap().error.is_none());
    assert!(s.at_default());
    assert_eq!(repo::list_snapshots(&db, file.id).unwrap().len(), 2);
    assert!(new.join("db.sqlite").exists());
}

#[test]
fn occupied_or_replaced_default_does_not_activate() {
    let (_tmp, local, old) = sandbox();
    drop(Storage::start(&old).unwrap());
    let (mut s, db, _) = Storage::discover(&old, &local).unwrap();
    assert_eq!(s.record.active.path, old);
    let new = local.join("TimeFold/data");
    fs::create_dir_all(&new).unwrap();
    let plan = s.plan(&db, None).unwrap();
    s.queue(&db, plan).unwrap();
    drop(db);
    fs::write(new.join("db.sqlite"), b"foreign").unwrap();
    let (s, db, notice) = Storage::discover(&old, &local).unwrap();
    assert!(notice.unwrap().error.is_some());
    assert_eq!(s.record.active.path, old);
    assert_eq!(fs::read(new.join("db.sqlite")).unwrap(), b"foreign");
    assert!(s.plan(&db, None).is_err());
}

#[cfg(windows)]
#[test]
fn missing_legacy_parent_has_os_error_three_but_cannot_be_silently_replaced() {
    let (_tmp, local, old) = sandbox();
    let (s, db, _) = Storage::start(&old).unwrap();
    drop(db);
    fs::rename(old.parent().unwrap(), local.join("detached")).unwrap();
    let AppError::Io(err) = paths::identity(&s.default).unwrap_err() else {
        panic!()
    };
    assert_eq!(err.raw_os_error(), Some(3));
    // When both records and receipts disappear together, the orphaned custom
    // root must still prevent creating an empty default.
    fs::create_dir(local.join("TimeFold")).unwrap();
    fs::write(local.join("TimeFold/db.sqlite"), b"orphan").unwrap();
    assert!(Storage::discover(&old, &local).is_err());
    assert!(!local.join("TimeFold/data").exists());
}

#[test]
fn retry_both_entries_after_source_or_target_becomes_available() {
    let (_tmp, local, old) = sandbox();
    let source = local.join("TimeFold");
    let sibling = local.join("TimeFold-tmp");
    let other = local.join("independent");
    for dir in [&source, &sibling, &other] {
        fs::create_dir(dir).unwrap();
    }
    let (mut s, db, _) = Storage::start(&old).unwrap();
    let plan = s.plan(&db, Some(source.clone())).unwrap();
    s.queue(&db, plan).unwrap();
    drop(db);
    let (mut s, db, notice) = Storage::discover(&old, &local).unwrap();
    assert!(notice.unwrap().error.is_none());
    let plan = s.plan(&db, Some(sibling.clone())).unwrap();
    assert_eq!(plan.target, sibling);
    let detached = local.join("detached");
    fs::rename(old.parent().unwrap(), &detached).unwrap();
    for dir in [None, Some(sibling.clone())] {
        let msg = s.plan(&db, dir).unwrap_err().to_string();
        assert!(
            msg.contains("Locate activation log") && msg.contains(LOG),
            "{msg}"
        );
        #[cfg(windows)]
        assert!(msg.contains("os error 3"), "{msg}");
    }
    let msg = s.queue(&db, plan).unwrap_err().to_string();
    assert!(
        msg.contains("Locate activation log") && msg.contains(LOG),
        "{msg}"
    );
    assert!(Storage::discover(&old, &local).is_err());
    assert!(!old.exists() && !source.join("data").exists());
    fs::rename(&detached, old.parent().unwrap()).unwrap();
    fs::rename(source.join("cas"), source.join("offline")).unwrap();
    for dir in [None, Some(sibling.clone()), Some(other.clone())] {
        let msg = s.plan(&db, dir).unwrap_err().to_string();
        assert!(
            msg.contains("Verify source") && msg.contains(".library-id"),
            "{msg}"
        );
        #[cfg(windows)]
        assert!(msg.contains("os error 3"), "{msg}");
    }
    assert!(Storage::discover(&old, &local).is_err());
    assert!(!source.join("cas").exists());
    fs::rename(source.join("offline"), source.join("cas")).unwrap();
    assert!(s
        .plan(&db, None)
        .unwrap_err()
        .to_string()
        .contains("separate empty folder"));
    let msg = s
        .plan(&db, Some(local.join("absent/target")))
        .unwrap_err()
        .to_string();
    assert!(msg.contains("Open selected folder") && msg.contains("absent"));
    for dir in [sibling, other] {
        let plan = s.plan(&db, Some(dir.clone())).unwrap();
        assert_eq!(plan.target, dir);
        assert!(fs::read_dir(&dir).unwrap().next().is_none());
    }
    assert!(matches!(s.record.phase, Phase::Ready));
    assert_eq!(s.record.active.path, source);
}

#[test]
fn empty_legacy_log_cannot_hide_a_library_at_either_new_location() {
    for location in ["TimeFold", "TimeFold/data"] {
        let (_tmp, local, old) = sandbox();
        let active = local.join(location);
        fs::create_dir_all(old.join(LOG)).unwrap();
        fs::create_dir_all(active.join("cas")).unwrap();
        fs::write(active.join("db.sqlite"), b"keep").unwrap();
        fs::write(active.join(MARKER), b"orphan").unwrap();
        assert!(Storage::discover(&old, &local).is_err(), "{location}");
        assert!(!old.join("db.sqlite").exists() && !receipts(&old).exists());
        assert_eq!(fs::read(active.join("db.sqlite")).unwrap(), b"keep");
    }
}

#[cfg(windows)]
#[test]
fn mixed_case_parent_returns_only_after_a_disjoint_move() {
    let (_tmp, local, old) = sandbox();
    let parent = local.join("timeFOLD");
    let sibling = local.join("TimeFold-tmp");
    for dir in [&parent, &sibling] {
        fs::create_dir(dir).unwrap();
    }
    let (mut s, db, _) = Storage::start(&old).unwrap();
    let plan = s.plan(&db, Some(parent.clone())).unwrap();
    s.queue(&db, plan).unwrap();
    drop(db);
    let (mut s, db, notice) = Storage::discover(&old, &local).unwrap();
    assert!(notice.unwrap().error.is_none());
    assert!(s
        .plan(&db, None)
        .unwrap_err()
        .to_string()
        .contains("separate empty folder"));
    let default = parent.join("DATA");
    fs::create_dir(&default).unwrap();
    for path in [&local, &parent, &default] {
        assert!(s.plan(&db, Some(path.clone())).is_err());
    }
    let plan = s.plan(&db, Some(local.join("TIMEFOLD-TMP"))).unwrap();
    s.queue(&db, plan).unwrap();
    drop(db);
    let (mut s, db, notice) = Storage::discover(&old, &local).unwrap();
    assert!(notice.unwrap().error.is_none());
    let plan = s.plan(&db, None).unwrap();
    s.queue(&db, plan).unwrap();
    drop(db);
    let (s, _, notice) = Storage::discover(&old, &local).unwrap();
    assert!(notice.unwrap().error.is_none());
    assert!(s.at_default());
    assert_eq!(
        s.record.active.path.canonicalize().unwrap(),
        default.canonicalize().unwrap()
    );
    assert!(parent.join("db.sqlite").is_file() && sibling.join("db.sqlite").is_file());
    // The empty DATA folder was already part of the source inventory.
    assert!(fs::read_dir(default.join("DATA")).unwrap().next().is_none());
}

#[test]
fn missing_shard_after_queue_reports_the_object_and_allows_retry() {
    let (_tmp, local, old) = sandbox();
    let parent = local.join("TimeFold");
    let sibling = local.join("TimeFold-tmp");
    let watched = local.join("watched");
    for dir in [&parent, &sibling, &watched] {
        fs::create_dir(dir).unwrap();
    }
    let (mut s, db, _) = Storage::start(&old).unwrap();
    let plan = s.plan(&db, Some(parent.clone())).unwrap();
    s.queue(&db, plan).unwrap();
    drop(db);
    let (mut s, db, notice) = Storage::discover(&old, &local).unwrap();
    assert!(notice.unwrap().error.is_none());
    let id = repo::insert_folder(
        &db,
        watched.to_str().unwrap(),
        "fixture",
        &Default::default(),
    )
    .unwrap()
    .id;
    let cas = CasStore::managed(s.record.active.clone());
    fs::write(watched.join("file"), b"latest").unwrap();
    let point = folder::capture_manual(&db, &cas, id, None)
        .unwrap()
        .unwrap();
    let hash: String = db
        .query_row("SELECT content_hash FROM point_objects", [], |r| r.get(0))
        .unwrap();
    let shard = parent.join("cas").join(&hash[..2]);
    let offline = local.join("disconnected");
    let plan = s.plan(&db, Some(sibling.clone())).unwrap();
    s.queue(&db, plan).unwrap();
    drop(db);
    fs::rename(&shard, &offline).unwrap();
    let (mut s, db, notice) = Storage::discover(&old, &local).unwrap();
    let error = notice.unwrap().error.unwrap();
    assert_eq!(s.record.active.path, parent);
    assert!(
        error.contains(&hash) && error.contains(s.record.active.path.to_str().unwrap()),
        "{error}"
    );
    assert!(fs::read_dir(&sibling).unwrap().next().is_none());
    let error = s.plan(&db, Some(sibling.clone())).unwrap_err().to_string();
    assert!(error.contains(&hash), "{error}");
    assert!(!shard.exists());
    fs::rename(&offline, &shard).unwrap();
    let plan = s.plan(&db, Some(sibling.clone())).unwrap();
    s.queue(&db, plan).unwrap();
    drop(db);
    let (s, db, notice) = Storage::discover(&old, &local).unwrap();
    assert!(notice.unwrap().error.is_none());
    assert_eq!(s.record.active.path, sibling);
    let out = local.join("restored");
    fs::create_dir(&out).unwrap();
    let req = folder::Request {
        folder_id: id,
        point_id: point,
        destination: Some(out.to_str().unwrap().into()),
    };
    let dest = CasStore::managed(s.record.active.clone());
    let preview = folder::preview(&db, &dest, &req).unwrap();
    folder::restore(&db, &dest, &req, &preview.token, false).unwrap();
    assert_eq!(fs::read(out.join("file")).unwrap(), b"latest");
    assert_eq!(cas.get_verified(&hash).unwrap(), b"latest");
}
