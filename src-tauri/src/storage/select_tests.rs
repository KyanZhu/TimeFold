use super::*;
use crate::{db::repo, snapshot::folder, store::cas::CasStore};

fn sandbox() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let local = ignore::strip_verbatim(tmp.path().canonicalize().unwrap());
    let old = local.join("legacy/data");
    let custom = local.join("历史 #1 & 100%");
    fs::create_dir(&custom).unwrap();
    let (mut storage, db, _) = Storage::discover(&old, &local).unwrap();
    let plan = storage.plan(&db, Some(custom.clone())).unwrap();
    storage.queue(&db, plan).unwrap();
    drop(db);
    let (s, _, note) = Storage::discover(&old, &local).unwrap();
    assert!(note.unwrap().error.is_none());
    assert_eq!(s.record.active.path, custom);
    (tmp, local, old, custom)
}

fn reinstall(local: &Path) {
    let control = local.join("TimeFold/data");
    fs::rename(receipts(&control), local.join("saved-activations")).unwrap();
    fs::rename(control, local.join("saved-control")).unwrap();
}

#[test]
fn reinstall_preview_cancel_reconnect_export_and_select_original() {
    let (_tmp, local, old, custom) = sandbox();
    let (s, db, _) = Storage::discover(&old, &local).unwrap();
    let original = s.record.active.clone();
    let watched = local.join("watched");
    fs::create_dir(&watched).unwrap();
    let id = repo::insert_folder(&db, watched.to_str().unwrap(), "示例", &Default::default())
        .unwrap()
        .id;
    let file = repo::upsert_file(&db, id, "a.txt", false, None, 0).unwrap();
    let cas = CasStore::managed(original.clone());
    let versions = ["first", "第二版", "last"];
    for (index, value) in versions.iter().enumerate() {
        fs::write(watched.join("a.txt"), value).unwrap();
        let hash = cas
            .put_with_compression(value.as_bytes(), index == 1)
            .unwrap();
        repo::increment_cas_ref(&db, &hash, value.len() as i64).unwrap();
        repo::insert_snapshot(&db, file.id, &hash, value.len() as i64, 0, "manual").unwrap();
        db.execute(
            "UPDATE snapshots SET note=?1 WHERE content_hash=?2",
            [*value, &hash],
        )
        .unwrap();
        folder::capture_manual(&db, &cas, id, Some(value))
            .unwrap()
            .unwrap();
    }
    db.execute_batch("UPDATE files SET note='file note'")
        .unwrap();
    drop(db);
    reinstall(&local);
    let (mut fresh, db, _) = Storage::discover(&old, &local).unwrap();
    let empty = fresh.record.active.clone();
    assert!(repo::list_folders(&db).unwrap().is_empty());
    let before = fs::read(custom.join("db.sqlite")).unwrap();
    let plan = fresh.preview_selection(&custom, Some(&db)).unwrap();
    let summary = serde_json::to_value(&plan).unwrap();
    assert_eq!(summary["versions"], 3);
    assert_eq!(summary["points"], 3);
    assert_eq!(summary["notes"], 7);
    assert_eq!(summary["watching"], 1);
    assert_eq!(fs::read(custom.join("db.sqlite")).unwrap(), before);
    assert!(!custom.join("db.sqlite-shm").exists() && !custom.join("db.sqlite-wal").exists());
    // Cancel by discarding the preview. No new journal generation.
    assert_eq!(Storage::read(&empty.path).unwrap().unwrap().seq, fresh.seq);
    assert!(fresh.plan(&db, Some(custom.clone())).is_err());
    fresh.queue_selection(plan, Some(&db)).unwrap();
    drop(db);
    let (s, db, note) = Storage::discover(&old, &local).unwrap();
    assert_eq!(note.unwrap().error, None);
    // The activated handle keeps the exclusive lock even beyond COMMIT.
    let other = existing(&custom).unwrap();
    other.busy_timeout(std::time::Duration::ZERO).unwrap();
    assert!(other.execute_batch("BEGIN IMMEDIATE").is_err());
    drop(other);
    assert_eq!(s.record.active, original);
    assert!(s.record.preserve_history);
    assert!(repo::list_folders(&db).unwrap()[0].paused);
    drop(db);
    let (mut s, db, note) = Storage::discover(&old, &local).unwrap();
    assert!(note.is_none() && s.record.preserve_history);
    assert_eq!(s.record.active, original);
    assert!(repo::list_folders(&db).unwrap()[0].paused);
    let cas = CasStore::managed(s.record.active.clone());
    let files = repo::list_files(&db, id, false).unwrap();
    assert_eq!(files[0].note.as_deref(), Some("file note"));
    let snaps = repo::list_snapshots(&db, file.id).unwrap();
    let timeline = serde_json::to_value(folder::timeline(&db, &cas, id).unwrap()).unwrap();
    assert_eq!(snaps.len(), 3);
    for (index, value) in versions.iter().rev().enumerate() {
        assert_eq!(snaps[index].note.as_deref(), Some(*value));
        assert_eq!(
            cas.get_verified(&snaps[index].content_hash).unwrap(),
            value.as_bytes()
        );
        let point = &timeline["points"][index];
        assert_eq!(point["note"], *value);
        let out = local.join(format!("export-{index}"));
        fs::create_dir(&out).unwrap();
        let req = folder::Request {
            folder_id: id,
            point_id: point["id"].as_i64().unwrap(),
            destination: Some(out.to_str().unwrap().into()),
        };
        let preview = folder::preview(&db, &cas, &req).unwrap();
        folder::restore(&db, &cas, &req, &preview.token, false).unwrap();
        assert_eq!(fs::read(out.join("a.txt")).unwrap(), value.as_bytes());
    }
    let back = s.preview_selection(&empty.path, Some(&db)).unwrap();
    s.queue_selection(back, Some(&db)).unwrap();
    drop(db);
    let (s, db, note) = Storage::discover(&old, &local).unwrap();
    assert_eq!(note.unwrap().error, None);
    assert_eq!(s.record.active, empty);
    assert!(repo::list_folders(&db).unwrap().is_empty());
    assert_eq!(
        repo::list_snapshots(&existing(&custom).unwrap(), file.id)
            .unwrap()
            .len(),
        3
    );
    drop(db);
    assert_eq!(
        Storage::discover(&old, &local).unwrap().0.record.active,
        empty
    );
}

#[test]
fn offline_drive_can_reconnect_relocated_library_without_recreating_source() {
    let (_tmp, local, old, custom) = sandbox();
    let moved = local.join("moved");
    fs::rename(&custom, &moved).unwrap();
    assert!(Storage::discover(&old, &local).is_err());
    let (control, preferred) = Storage::locations(&old, &local).unwrap();
    let mut s = Storage::recovery(&control, &preferred).unwrap();
    let plan = s.preview_selection(&moved, None).unwrap();
    s.queue_selection(plan, None).unwrap();
    let detached = local.join("offline-again");
    fs::rename(&moved, &detached).unwrap();
    assert!(Storage::discover(&old, &local).is_err());
    assert!(!moved.exists() && !custom.exists());
    fs::rename(detached, &moved).unwrap();
    let mut s = Storage::recovery(&control, &preferred).unwrap();
    let plan = s.preview_selection(&moved, None).unwrap();
    s.queue_selection(plan, None).unwrap();
    let (s, db, notice) = Storage::discover(&old, &local).unwrap();
    assert_eq!(notice.unwrap().error, None);
    assert_eq!(s.record.active.path, moved);
    assert!(!custom.exists());
    drop(db);
    assert_eq!(
        Storage::discover(&old, &local)
            .unwrap()
            .0
            .record
            .active
            .path,
        moved
    );
}

#[test]
fn invalid_busy_and_conflicting_candidates_do_not_queue() {
    let (_tmp, local, old, custom) = sandbox();
    reinstall(&local);
    let (s, db, _) = Storage::discover(&old, &local).unwrap();
    let preview = |root: &Path| s.preview_selection(root, Some(&db));
    assert!(preview(&local).is_err());
    assert!(preview(&s.default).is_err());
    assert!(preview(&custom.join("cas")).is_err());
    let wrong = local.join("orphan");
    fs::create_dir(&wrong).unwrap();
    fs::copy(custom.join("db.sqlite"), wrong.join("db.sqlite")).unwrap();
    assert!(preview(&wrong).is_err() && !wrong.join("cas").exists());
    let pending = custom.join(COPYING);
    fs::write(&pending, fs::read(custom.join(MARKER)).unwrap()).unwrap();
    assert!(preview(&custom)
        .unwrap_err()
        .to_string()
        .contains("Unfinished"));
    fs::remove_file(pending).unwrap();
    let busy = existing(&custom).unwrap();
    busy.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert!(preview(&custom).is_err());
    drop(busy);
    let db2 = existing(&custom).unwrap();
    db2.execute_batch("PRAGMA user_version=9").unwrap();
    drop(db2);
    assert!(preview(&custom)
        .unwrap_err()
        .to_string()
        .contains("Incompatible"));
    let db2 = existing(&custom).unwrap();
    db2.execute_batch("PRAGMA user_version=0").unwrap();
    drop(db2);
    repo::insert_folder(
        &db,
        custom.to_str().unwrap(),
        "watched",
        &Default::default(),
    )
    .unwrap();
    assert!(preview(&custom)
        .unwrap_err()
        .to_string()
        .contains("watched"));
    db.execute_batch("DELETE FROM folders").unwrap();
    let c = existing(&custom).unwrap();
    repo::insert_folder(
        &c,
        s.default.to_str().unwrap(),
        "watched",
        &Default::default(),
    )
    .unwrap();
    drop(c);
    assert!(preview(&custom)
        .unwrap_err()
        .to_string()
        .contains("watched"));
    let c = existing(&custom).unwrap();
    c.execute_batch("DELETE FROM folders").unwrap();
    let cas = CasStore::new(custom.join("cas"));
    let hash = cas.put(b"data").unwrap();
    repo::increment_cas_ref(&c, &hash, 4).unwrap();
    drop(c);
    fs::write(
        custom
            .join("cas")
            .join(&hash[..2])
            .join(&hash[2..4])
            .join(&hash),
        b"fake",
    )
    .unwrap();
    assert!(preview(&custom)
        .unwrap_err()
        .to_string()
        .contains("hash mismatch"));
    cas.remove(&hash).unwrap();
    assert!(preview(&custom)
        .unwrap_err()
        .to_string()
        .contains("Missing"));
    fs::write(custom.join("db.sqlite"), b"broken").unwrap();
    assert!(preview(&custom).is_err());
    assert_eq!(fs::read(custom.join("db.sqlite")).unwrap(), b"broken");
    assert_eq!(
        Storage::read(&s.default).unwrap().unwrap().record.phase,
        Phase::Ready
    );
}

#[test]
fn startup_rejects_replaced_changed_busy_or_missing_candidates() {
    for case in ["replaced", "edited", "busy", "missing", "marker", "watches"] {
        let (_tmp, local, old, custom) = sandbox();
        reinstall(&local);
        let (mut s, db, _) = Storage::discover(&old, &local).unwrap();
        let plan = s.preview_selection(&custom, Some(&db)).unwrap();
        s.queue_selection(plan, Some(&db)).unwrap();
        let mut held = None;
        let path = custom.join("db.sqlite");
        match case {
            "replaced" => {
                fs::rename(&path, local.join("saved-db")).unwrap();
                fs::copy(local.join("saved-db"), &path).unwrap();
            }
            "edited" => repo::set_setting(&existing(&custom).unwrap(), "language", "en").unwrap(),
            "busy" => {
                let c = existing(&custom).unwrap();
                c.execute_batch("BEGIN IMMEDIATE").unwrap();
                held = Some(c);
            }
            "missing" => fs::rename(&custom, local.join("offline")).unwrap(),
            "marker" => fs::write(custom.join(MARKER), new_id()).unwrap(),
            _ => {
                repo::insert_folder(
                    &db,
                    custom.to_str().unwrap(),
                    "watched",
                    &Default::default(),
                )
                .unwrap();
            }
        }
        drop(db);
        let (after, db, note) = Storage::discover(&old, &local).unwrap();
        assert!(note.unwrap().error.is_some(), "{case}");
        assert_eq!(after.record.active, s.record.active);
        drop(held);
        drop(db);
        assert!(Storage::discover(&old, &local).unwrap().2.is_none());
    }
}

#[test]
fn interrupted_copy_cannot_be_selected_even_after_reinstall() {
    let (_tmp, local, old, custom) = sandbox();
    let (mut s, db, _) = Storage::discover(&old, &local).unwrap();
    let target = local.join("interrupted");
    fs::create_dir(&target).unwrap();
    let plan = s.plan(&db, Some(target.clone())).unwrap();
    s.queue(&db, plan.clone()).unwrap();
    s.phase(Phase::Copying(plan.clone())).unwrap();
    let dest = transfer::transfer(&s.record.active, &plan).unwrap();
    drop(dest);
    drop(db);
    let (s, db, notice) = Storage::discover(&old, &local).unwrap();
    assert!(notice.unwrap().error.is_some());
    assert_eq!(s.record.active.path, custom);
    assert!(s.preview_selection(&target, Some(&db)).is_err());
    drop(db);
    reinstall(&local);
    let (s, db, _) = Storage::discover(&old, &local).unwrap();
    assert!(s
        .preview_selection(&target, Some(&db))
        .unwrap_err()
        .to_string()
        .contains("Unfinished"));
    assert!(s.preview_selection(&custom, Some(&db)).is_ok());
}

#[test]
fn stale_preview_and_changed_manifest_fail_before_monitoring_changes() {
    let (_tmp, local, old, custom) = sandbox();
    let (s, db, _) = Storage::discover(&old, &local).unwrap();
    let watched = local.join("files");
    fs::create_dir(&watched).unwrap();
    fs::write(watched.join("note.txt"), b"content").unwrap();
    let id = repo::insert_folder(&db, watched.to_str().unwrap(), "files", &Default::default())
        .unwrap()
        .id;
    let cas = CasStore::managed(s.record.active.clone());
    folder::capture_manual(&db, &cas, id, Some("note"))
        .unwrap()
        .unwrap();
    drop(db);
    reinstall(&local);
    let (mut s, db, _) = Storage::discover(&old, &local).unwrap();
    let stale = s.preview_selection(&custom, Some(&db)).unwrap();
    repo::set_setting(&existing(&custom).unwrap(), "language", "en").unwrap();
    assert!(s.queue_selection(stale, Some(&db)).is_err());
    let approved = s.preview_selection(&custom, Some(&db)).unwrap();
    s.queue_selection(approved, Some(&db)).unwrap();
    drop(db);
    existing(&custom)
        .unwrap()
        .execute_batch("UPDATE folder_points SET checksum='damaged'")
        .unwrap();
    let (original, db, notice) = Storage::discover(&old, &local).unwrap();
    assert!(notice.unwrap().error.is_some());
    assert_eq!(original.record.active, s.record.active);
    assert!(original.preview_selection(&custom, Some(&db)).is_err());
    assert!(!repo::list_folders(&existing(&custom).unwrap()).unwrap()[0].paused);
}

#[test]
fn reconnect_pauses_only_watches_and_checks_archived_restore_paths() {
    let (_tmp, local, old, custom) = sandbox();
    reinstall(&local);
    let (mut fresh, db, _) = Storage::discover(&old, &local).unwrap();
    let candidate = existing(&custom).unwrap();
    let add = |name: &str| {
        repo::insert_folder(
            &candidate,
            local.join(name).to_str().unwrap(),
            name,
            &Default::default(),
        )
        .unwrap()
        .id
    };
    let active = add("active");
    let stopped = add("stopped");
    let legacy = add("legacy-stopped");
    repo::stop_watching(&candidate, stopped).unwrap();
    candidate
        .execute("UPDATE folders SET deleted_at=1 WHERE id=?", [legacy])
        .unwrap();
    drop(candidate);
    for (id, path) in [
        (stopped, fresh.default.clone()),
        (legacy, receipts(&fresh.default)),
    ] {
        let original = repo::get_folder(&existing(&custom).unwrap(), id)
            .unwrap()
            .unwrap()
            .path;
        let change = |path: &str| {
            existing(&custom)
                .unwrap()
                .execute(
                    "UPDATE folders SET path=? WHERE id=?",
                    rusqlite::params![path, id],
                )
                .unwrap();
        };
        change(path.to_str().unwrap());
        assert!(fresh
            .preview_selection(&custom, Some(&db))
            .unwrap_err()
            .to_string()
            .contains("watched"));
        change(&original);
    }
    let plan = fresh.preview_selection(&custom, Some(&db)).unwrap();
    let summary = serde_json::to_value(&plan).unwrap();
    assert_eq!(summary["folders"], 1);
    assert_eq!(summary["watching"], 1);
    fresh.queue_selection(plan, Some(&db)).unwrap();
    drop(db);
    for _ in 0..2 {
        let (s, db, _) = Storage::discover(&old, &local).unwrap();
        assert_eq!(s.record.active.path, custom);
        let watched = repo::monitored_folders(&db).unwrap();
        assert_eq!(watched.len(), 1);
        assert!(watched[0].id == active && watched[0].paused);
        for id in [stopped, legacy] {
            let item = repo::get_folder(&db, id).unwrap().unwrap();
            assert!(!item.active && !item.paused && item.deleted_at.is_none());
        }
    }
}
