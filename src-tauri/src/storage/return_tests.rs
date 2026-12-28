use super::*;
use crate::{db::repo, snapshot::folder, store::cas::CasStore};

#[cfg(windows)]
mod journal_tests;
mod startup_tests;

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

// Exercise already identified legacy controllers explicitly. Their migration
// semantics still matter, but startup no longer searches for them.
fn resume_legacy(old: &Path, local: &Path) -> Result<(Storage, Connection, Option<Notice>)> {
    let root = local.join("TimeFold");
    let preferred = if root.try_exists()? {
        paths::directory(&root)?
    } else {
        root
    }
    .join("data");
    let preferred = if preferred.try_exists()? {
        paths::directory(&preferred)?
    } else {
        preferred
    };
    Storage::start_at(old, &preferred)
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
    let (mut storage, db, notice) = resume_legacy(&old, &local).unwrap();
    assert!(notice.unwrap().error.is_none());
    assert_eq!(storage.record.active.path, expected);
    assert!(!storage.at_default());
    assert!(!local.join("TimeFold").exists());
    let plan = storage.plan(&db, None).unwrap();
    assert_eq!(plan.target, local.join("TimeFold/data"));
    assert!(!local.join("TimeFold").exists());
    storage.queue(&db, plan).unwrap();
    drop(db);
    let (storage, db, notice) = resume_legacy(&old, &local).unwrap();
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
    let (mut s, db, notice) = resume_legacy(&old, &local).unwrap();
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
    let (mut s, db, notice) = resume_legacy(&old, &local).unwrap();
    assert!(notice.unwrap().error.is_none());
    assert_eq!(s.record.active.path, staging);
    let plan = s.plan(&db, None).unwrap();
    assert_eq!(plan.target, new);
    s.queue(&db, plan).unwrap();
    drop(db);
    let (mut s, db, notice) = resume_legacy(&old, &local).unwrap();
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
    let (mut s, db, notice) = resume_legacy(&old, &local).unwrap();
    assert!(notice.unwrap().error.is_none());
    let back = s.plan(&db, None).unwrap();
    assert_eq!(back.target.parent(), Some(new.as_path()));
    s.queue(&db, back).unwrap();
    drop(db);
    let (s, db, notice) = resume_legacy(&old, &local).unwrap();
    assert!(notice.unwrap().error.is_none());
    assert!(s.at_default());
    assert_eq!(repo::list_snapshots(&db, file.id).unwrap().len(), 2);
    assert!(new.join("db.sqlite").exists());
}

#[test]
fn occupied_or_replaced_default_does_not_activate() {
    let (_tmp, local, old) = sandbox();
    drop(Storage::start(&old).unwrap());
    let (mut s, db, _) = resume_legacy(&old, &local).unwrap();
    assert_eq!(s.record.active.path, old);
    let new = local.join("TimeFold/data");
    fs::create_dir_all(&new).unwrap();
    let plan = s.plan(&db, None).unwrap();
    s.queue(&db, plan).unwrap();
    drop(db);
    fs::write(new.join("db.sqlite"), b"foreign").unwrap();
    let (s, db, notice) = resume_legacy(&old, &local).unwrap();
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
    let (mut s, db, notice) = resume_legacy(&old, &local).unwrap();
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
    let (mut s, db, notice) = resume_legacy(&old, &local).unwrap();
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
    let (mut s, db, notice) = resume_legacy(&old, &local).unwrap();
    assert!(notice.unwrap().error.is_none());
    let plan = s.plan(&db, None).unwrap();
    s.queue(&db, plan).unwrap();
    drop(db);
    let (s, _, notice) = resume_legacy(&old, &local).unwrap();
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
    let (mut s, db, notice) = resume_legacy(&old, &local).unwrap();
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
    let (mut s, db, notice) = resume_legacy(&old, &local).unwrap();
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
    let (s, db, notice) = resume_legacy(&old, &local).unwrap();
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

fn dual() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    let (dir, local, old) = sandbox();
    let new = local.join("TimeFold/data");
    drop(Storage::start(&old).unwrap());
    drop(Storage::start(&new).unwrap());
    (dir, local, old, new)
}

fn conflict(local: &Path, old: &Path) -> Storage {
    // Explicit, read-only preview of an independent choice. Do not boot
    // the default here: some tests intentionally leave its WAL unverified.
    Storage::choice_preview(old, &local.join("TimeFold/data")).unwrap()
}

fn contents(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = vec![];
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.push((path.clone(), vec![]));
            files.extend(contents(&path));
        } else {
            files.push((path.clone(), fs::read(path).unwrap()));
        }
    }
    files.sort();
    files
}

#[test]
fn conflict_preview_cancel_confirm_restart_twice_restore_and_return() {
    let (_tmp, local, old, new) = dual();
    let watched = local.join("watched");
    fs::create_dir(&watched).unwrap();
    let (s, db, _) = Storage::start(&new).unwrap();
    let add = |path: &Path| {
        repo::insert_folder(&db, path.to_str().unwrap(), "folder", &Default::default())
            .unwrap()
            .id
    };
    let active = add(&watched);
    let stopped = add(&local.join("stopped"));
    let deleted = add(&local.join("deleted"));
    repo::stop_watching(&db, stopped).unwrap();
    db.execute("UPDATE folders SET deleted_at=1 WHERE id=?", [deleted])
        .unwrap();
    let cas = CasStore::managed(s.record.active.clone());
    let file = repo::upsert_file(&db, active, "file.bin", false, None, 0).unwrap();
    let versions = [b"first".as_slice(), b"second\x00\xff"];
    let mut points = vec![];
    for bytes in versions {
        fs::write(watched.join("file.bin"), bytes).unwrap();
        let hash = cas.put_with_compression(bytes, true).unwrap();
        repo::increment_cas_ref(&db, &hash, bytes.len() as i64).unwrap();
        repo::insert_snapshot(&db, file.id, &hash, bytes.len() as i64, 0, "manual").unwrap();
        points.push(
            folder::capture_manual(&db, &cas, active, Some("point note"))
                .unwrap()
                .unwrap(),
        );
    }
    db.execute_batch("UPDATE files SET note='file note'; UPDATE snapshots SET note='version note'")
        .unwrap();
    drop(db);
    let before = contents(&local);
    let plan = conflict(&local, &old)
        .preview_selection(&new, None)
        .unwrap();
    let summary = serde_json::to_value(&plan).unwrap();
    assert_eq!(summary["versions"], 2);
    assert_eq!(summary["points"], 2);
    assert_eq!(summary["notes"], 5);
    assert_eq!(summary["watching"], 1);
    assert_eq!(plan.target.path, new);
    drop(plan);
    assert_eq!(contents(&local), before);

    let held = contents(&old);
    let controls = contents(&new.join(LOG));
    let plan = conflict(&local, &old)
        .preview_selection(&new, None)
        .unwrap();
    conflict(&local, &old).queue_selection(plan, None).unwrap();
    assert_eq!(contents(&old), held);
    for pass in 0..2 {
        let (mut current, db, notice) = Storage::discover(&old, &local).unwrap();
        assert_eq!(notice.is_some(), pass == 0);
        assert!(current.at_default() && current.record.preserve_history);
        assert_eq!(current.record.active.path, new);
        assert_eq!(contents(&old), held);
        assert_eq!(contents(&new.join(LOG)), controls);
        let monitored = repo::monitored_folders(&db).unwrap();
        assert_eq!(monitored.len(), 1);
        assert!(monitored[0].id == active && monitored[0].paused);
        for id in [stopped, deleted] {
            let item = repo::get_folder(&db, id).unwrap().unwrap();
            assert!(!item.active && !item.paused && item.deleted_at.is_none());
        }
        let snaps = repo::list_snapshots(&db, file.id).unwrap();
        let timeline = serde_json::to_value(folder::timeline(&db, &cas, active).unwrap()).unwrap();
        assert_eq!(snaps.len(), 2);
        assert_eq!(
            repo::list_files(&db, active, false).unwrap()[0]
                .note
                .as_deref(),
            Some("file note")
        );
        for (i, bytes) in versions.iter().enumerate() {
            assert_eq!(snaps[1 - i].note.as_deref(), Some("version note"));
            assert_eq!(
                cas.get_verified(&snaps[1 - i].content_hash).unwrap(),
                *bytes
            );
            assert_eq!(timeline["points"][i]["note"], "point note");
            let out = local.join(format!("export-{pass}-{i}"));
            fs::create_dir(&out).unwrap();
            let req = folder::Request {
                folder_id: active,
                point_id: points[i],
                destination: Some(out.to_str().unwrap().into()),
            };
            let preview = folder::preview(&db, &cas, &req).unwrap();
            folder::restore(&db, &cas, &req, &preview.token, false).unwrap();
            assert_eq!(fs::read(out.join("file.bin")).unwrap(), *bytes);
        }
        if pass == 1 {
            let back = current.preview_selection(&old, Some(&db)).unwrap();
            current.queue_selection(back, Some(&db)).unwrap();
        }
    }
    for _ in 0..2 {
        let (s, db, _) = Storage::discover(&old, &local).unwrap();
        assert_eq!(s.record.active.path, old);
        assert!(s.preview_selection(&new, Some(&db)).is_ok());
    }
}

#[test]
fn conflict_failure_never_activates_or_retries_without_confirmation() {
    for case in [
        "marker",
        "pending",
        "locked",
        "corrupt",
        "edited",
        "receipt",
        "offline",
        "changed_log",
    ] {
        let (_tmp, local, old, new) = dual();
        let mut s = conflict(&local, &old);
        assert!(s.preview_selection(&local, None).is_err());
        assert!(s.preview_selection(&new.join("cas"), None).is_err());
        let plan = s.preview_selection(&new, None).unwrap();
        s.queue_selection(plan, None).unwrap();
        let mut held = None;
        match case {
            "marker" => fs::remove_file(new.join(MARKER)).unwrap(),
            "pending" => fs::write(new.join(COPYING), b"interrupted").unwrap(),
            "locked" => {
                let db = existing(&new).unwrap();
                db.execute_batch("BEGIN IMMEDIATE").unwrap();
                held = Some(db);
            }
            "corrupt" => fs::write(new.join("db.sqlite"), b"broken").unwrap(),
            "receipt" => fs::write(receipts(&new).join("000000000000.json"), b"broken").unwrap(),
            "offline" => fs::rename(&new, local.join("offline")).unwrap(),
            "changed_log" => Storage::read(&old)
                .unwrap()
                .unwrap()
                .phase(Phase::Ready)
                .unwrap(),
            _ => repo::set_setting(&existing(&new).unwrap(), "language", "zh-CN").unwrap(),
        }
        let original = contents(&old);
        let selected = (held.is_none() && new.exists()).then(|| contents(&new));
        let err = Storage::discover(&old, &local).err().unwrap().to_string();
        assert!(err.starts_with("storageConflict:"), "{case} {err}");
        assert_eq!(contents(&old), original);
        assert_eq!(
            (held.is_none() && new.exists()).then(|| contents(&new)),
            selected
        );
        drop(held);
        assert!(Storage::discover(&old, &local).is_err());
        assert!(!receipts(&choice_dir(&new)).exists());
        if case == "locked" {
            let mut s = conflict(&local, &old);
            let retry = s.preview_selection(&old, None).unwrap();
            s.queue_selection(retry, None).unwrap();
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
    }
}

#[test]
fn conflict_keeps_custom_library_and_ignores_stale_legacy_after_activation() {
    let (_tmp, local, old) = sandbox();
    let new = local.join("TimeFold/data");
    let custom = local.join("custom");
    fs::create_dir(&custom).unwrap();
    let (mut original, db, _) = Storage::start(&old).unwrap();
    repo::set_setting(&db, "language", "zh-CN").unwrap();
    let plan = original.plan(&db, Some(custom.clone())).unwrap();
    original.queue(&db, plan).unwrap();
    drop(db);
    drop(Storage::start(&old).unwrap());
    drop(Storage::start(&new).unwrap());
    let mut s = conflict(&local, &old);
    let plan = s.preview_selection(&custom, None).unwrap();
    s.queue_selection(plan, None).unwrap();
    let (s, db, _) = Storage::discover(&old, &local).unwrap();
    assert_eq!(s.record.active.path, custom);
    assert_eq!(crate::language::read(&db).unwrap(), "zh-CN");
    drop(db);
    fs::write(old.join(LOG).join("000000000000.json"), b"stale").unwrap();
    assert_eq!(
        Storage::discover(&old, &local)
            .unwrap()
            .0
            .record
            .active
            .path,
        custom
    );
    fs::rename(&custom, local.join("detached")).unwrap();
    assert!(Storage::discover(&old, &local).is_err());
    assert!(!custom.exists());
    let mut s = Storage::diagnosis_context(&old, &local).unwrap();
    let plan = s.preview_selection(&new, None).unwrap();
    s.queue_selection(plan, None).unwrap();
    for _ in 0..2 {
        assert_eq!(
            Storage::discover(&old, &local)
                .unwrap()
                .0
                .record
                .active
                .path,
            new
        );
    }
    fs::rename(choice_dir(&new), local.join("detached-control")).unwrap();
    assert!(Storage::discover(&old, &local).is_err());
    assert!(!choice_dir(&new).exists());
}

#[test]
fn conflict_changed_before_confirmation_and_unsafe_roots_are_read_only() {
    let (_tmp, local, old, new) = dual();
    let mut s = conflict(&local, &old);
    let stale = s.preview_selection(&new, None).unwrap();
    let db = existing(&new).unwrap();
    let id = repo::insert_folder(&db, old.to_str().unwrap(), "archive", &Default::default())
        .unwrap()
        .id;
    repo::stop_watching(&db, id).unwrap();
    drop(db);
    let before = contents(&local);
    assert!(s.queue_selection(stale, None).is_err());
    assert_eq!(contents(&local), before);
    assert!(s
        .preview_selection(&new, None)
        .unwrap_err()
        .to_string()
        .contains("watched"));
    fs::write(new.join(COPYING), b"interrupted").unwrap();
    assert!(s
        .preview_selection(&new, None)
        .unwrap_err()
        .to_string()
        .contains("Unfinished"));
    fs::remove_file(new.join(COPYING)).unwrap();
    fs::remove_file(new.join(MARKER)).unwrap();
    assert!(s
        .preview_selection(&new, None)
        .unwrap_err()
        .to_string()
        .contains("MarkerMissing"));
    assert!(!choice_dir(&new).exists());
}

#[test]
fn conflict_missing_identity_copy_and_wrong_control_records_fail_closed() {
    let (_tmp, local, old, new) = dual();
    let mut s = conflict(&local, &old);
    let stale = s.preview_selection(&new, None).unwrap();
    repo::set_setting(&existing(&new).unwrap(), "language", "en").unwrap();
    assert!(s.queue_selection(stale, None).is_err());
    let original = fs::read(new.join(MARKER)).unwrap();
    let other = fs::read(old.join(MARKER)).unwrap();
    for marker in [other, new_id().into_bytes()] {
        fs::write(new.join(MARKER), marker).unwrap();
        assert!(s.preview_selection(&new, None).is_err());
    }
    fs::write(new.join(MARKER), original).unwrap();
    fs::write(new.join("db.sqlite-wal"), b"pending").unwrap();
    let before = contents(&local);
    let err = s.preview_selection(&new, None).unwrap_err();
    #[cfg(windows)]
    assert!(select::conflict_error(err).starts_with("storageWalFrameSize|TFW1 "));
    #[cfg(not(windows))]
    assert_eq!(select::conflict_error(err), "storageWalUnverified");
    assert_eq!(contents(&local), before);
    fs::remove_file(new.join("db.sqlite-wal")).unwrap();
    let select = s.preview_selection(&new, None).unwrap();
    s.queue_selection(select, None).unwrap();
    drop(Storage::discover(&old, &local).unwrap());
    fs::rename(old.join(LOG), local.join("detached-log")).unwrap();
    let (active, db, _) = Storage::discover(&old, &local).unwrap();
    assert_eq!(active.record.active.path, new);
    assert!(active.preview_selection(&old, Some(&db)).is_err());
}

#[test]
fn conflict_untracked_default_does_not_hide_behind_legacy_journal() {
    let (_tmp, local, old, new) = dual();
    fs::rename(new.join(LOG), local.join("separate-log")).unwrap();
    fs::rename(receipts(&new), local.join("separate-receipts")).unwrap();
    let mut s = conflict(&local, &old);
    let plan = s.preview_selection(&new, None).unwrap();
    s.queue_selection(plan, None).unwrap();
    for _ in 0..2 {
        assert_eq!(
            Storage::discover(&old, &local)
                .unwrap()
                .0
                .record
                .active
                .path,
            new
        );
    }
    assert!(!new.join(LOG).exists() && !receipts(&new).exists());
}

#[test]
fn whole_upgrades_a_confirmed_v1_choice_but_rejects_a_changed_origin() {
    for changed in [false, true] {
        let (_tmp, local, old, new) = dual();
        let (mut current, db, _) = Storage::discover(&old, &local).unwrap();
        let plan = current.preview_selection(&old, Some(&db)).unwrap();
        current.queue_selection(plan, Some(&db)).unwrap();
        drop(db);
        assert_eq!(
            Storage::discover(&old, &local)
                .unwrap()
                .0
                .record
                .active
                .path,
            old
        );
        if changed {
            Storage::read(&old)
                .unwrap()
                .unwrap()
                .phase(Phase::Ready)
                .unwrap();
            let before = contents(&local);
            assert!(Storage::launch_library(&old, &local).is_err());
            assert_eq!(before, contents(&local));
        } else {
            assert_eq!(
                Storage::launch_library(&old, &local)
                    .unwrap()
                    .0
                    .record
                    .active
                    .path,
                old
            );
            fs::rename(new.parent().unwrap(), local.join("offline")).unwrap();
            assert_eq!(
                Storage::launch_library(&old, &local)
                    .unwrap()
                    .0
                    .record
                    .active
                    .path,
                old
            );
        }
    }
}
