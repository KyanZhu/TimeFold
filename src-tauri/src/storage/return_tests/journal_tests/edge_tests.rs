use super::*;

// Current generation has a valid commit at frame 4 and a later version,
// manifest and point note. Reuse an older, longer WAL generation.
pub(super) fn write_history(db: &Connection, root: &Path) {
    use std::io::Read;
    let watched = root.parent().unwrap().join("watched");
    fs::create_dir(&watched).unwrap();
    let folder = repo::insert_folder(
        db,
        watched.to_str().unwrap(),
        "fixture",
        &Default::default(),
    )
    .unwrap()
    .id;
    let file = repo::upsert_file(db, folder, "data.bin", false, None, 0).unwrap();
    let cas = CasStore::new(root.join("cas"));
    let capture = |data: &[u8], note: &str| {
        fs::write(watched.join("data.bin"), data).unwrap();
        let hash = cas.put_with_compression(data, true).unwrap();
        repo::increment_cas_ref(db, &hash, data.len() as i64).unwrap();
        repo::insert_snapshot(db, file.id, &hash, data.len() as i64, 0, "manual").unwrap();
        folder::capture_manual(db, &cas, folder, Some(note))
            .unwrap()
            .unwrap();
    };
    capture(b"old", "first");
    db.execute_batch("PRAGMA synchronous=NORMAL").unwrap();
    repo::set_setting(db, "test", "old").unwrap();
    let pages: usize = db.query_row("PRAGMA page_count", [], |r| r.get(0)).unwrap();
    repo::set_setting(db, "padding", &"p".repeat((517 - pages) * 4092)).unwrap();
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA wal_autocheckpoint=1012")
        .unwrap();
    for n in 0..1012 {
        repo::set_setting(db, "test", &n.to_string()).unwrap();
    }
    let frames = || {
        let mut h = [0; 20];
        fs::File::open(root.join("db.sqlite-shm"))
            .unwrap()
            .read_exact(&mut h)
            .unwrap();
        u32::from_ne_bytes(h[16..20].try_into().unwrap())
    };
    for value in ["one", "two", "three", "four"] {
        repo::set_setting(db, "test", value).unwrap();
    }
    assert_eq!(frames(), 4);
    capture(b"latest\x00\xff", "last");
    for n in frames()..20 {
        repo::set_setting(db, "test", &n.to_string()).unwrap();
    }
    assert_eq!(frames(), 20);
}

fn counts(db: &Connection) -> (i64, i64, i64) {
    db.query_row("SELECT (SELECT count(*) FROM snapshots), (SELECT count(*) FROM folder_points), (SELECT count(*) FROM folder_point_notes)", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap()
}

fn independent(root: &Path, frames: i64, count: i64) {
    let dir = tempfile::tempdir().unwrap();
    for name in ["db.sqlite", "db.sqlite-wal"] {
        fs::copy(root.join(name), dir.path().join(name)).unwrap();
    }
    let db = existing(dir.path()).unwrap();
    let mut backup = Connection::open_in_memory().unwrap();
    {
        let b = rusqlite::backup::Backup::new(&db, &mut backup).unwrap();
        assert!(matches!(
            b.step(-1).unwrap(),
            rusqlite::backup::StepResult::Done
        ));
    }
    assert_eq!(
        transfer::database_hash(&backup).unwrap(),
        transfer::database_hash(&db).unwrap()
    );
    assert_eq!(counts(&backup), (count, count, count));
    assert_eq!(
        db.query_row("PRAGMA wal_checkpoint(FULL)", [], |r| r.get::<_, i64>(1))
            .unwrap(),
        frames
    );
    println!(
        "SQLite {} frames={frames} integrity=ok versions/points/notes={:?}",
        rusqlite::version(),
        counts(&backup)
    );
}

fn fixture(root: &Path) {
    assert!(writer(root, "edge").status().unwrap().success());
    let sizes = ["db.sqlite", "db.sqlite-wal", "db.sqlite-shm"]
        .map(|n| root.join(n).metadata().unwrap().len());
    assert_eq!(sizes, [2117632, 4169472, 32768]);
    println!("intact {sizes:?}");
    independent(root, 20, 2);
}

fn cut(root: &Path) {
    fs::OpenOptions::new()
        .write(true)
        .open(root.join("db.sqlite-wal"))
        .unwrap()
        .set_len(16512)
        .unwrap();
    fs::write(root.join("db.sqlite-shm"), [0; 32768]).unwrap();
}

fn reject(root: &Path, storage: &Storage, reason: &str) {
    let before = contents(root);
    let preflight = select::conflict_error(select::check_closed_wal(root).unwrap_err());
    let preview = select::conflict_error(storage.preview_selection(root, None).unwrap_err());
    assert_eq!(preflight, preview);
    println!("preflight and selection {preview}");
    assert!(preview.starts_with(&format!("storageWal{reason}|TFW1 ")));
    assert_eq!(contents(root), before);
}

#[test]
fn aligned_prefix_needs_original_commit_evidence() {
    let (_tmp, local, old, new) = dual();
    fixture(&new);
    let s = conflict(&local, &old);
    let wal = new.join("db.sqlite-wal");
    let shm = new.join("db.sqlite-shm");
    let intact = fs::read(&shm).unwrap();
    let before = contents(&local);
    select::check_closed_wal(&new).unwrap();
    let plan = s.preview_selection(&new, None).unwrap();
    let preview = serde_json::to_value(&plan).unwrap();
    for key in ["versions", "points", "notes"] {
        assert_eq!(preview[key], 2);
    }
    assert_eq!(before, contents(&local));
    cut(&new);
    independent(&new, 4, 1);
    let blank = select::conflict_error(select::check_closed_wal(&new).unwrap_err());
    assert_eq!(
        blank,
        "storageWalIndexBlank|TFW1 w=16512 s=32768 p=4096 i=-1 f=4 c=4 b=0"
    );
    reject(&new, &s, "IndexBlank");
    fs::write(&shm, []).unwrap();
    reject(&new, &s, "IndexBlank");
    fs::rename(&shm, local.join("detached")).unwrap();
    reject(&new, &s, "IndexAbsent");
    fs::write(&shm, [0; 96]).unwrap();
    reject(&new, &s, "IndexSize");
    let mut invalid = intact.clone();
    invalid[40] ^= 1;
    invalid[88] ^= 1;
    fs::write(&shm, invalid).unwrap();
    reject(&new, &s, "IndexHeader");
    fs::write(&shm, intact).unwrap();
    reject(&new, &s, "IndexCommit");
    let mut damaged = fs::read(&wal).unwrap();
    *damaged.last_mut().unwrap() ^= 1;
    fs::write(&wal, damaged).unwrap();
    reject(&new, &s, "IndexCommit");
    fs::write(&wal, []).unwrap();
    fs::write(&shm, [0; 32768]).unwrap();
    reject(&new, &s, "IndexBlank");
    fs::rename(&shm, local.join("detached2")).unwrap();
    reject(&new, &s, "IndexAbsent");
    assert!(!choice_dir(&new).exists() && !plan.activation().path.exists());
}

#[test]
fn lost_index_rejects_queue_and_activation_for_both_roots() {
    for queued in [false, true] {
        for legacy in [false, true] {
            let (_tmp, local, old, new) = dual();
            let chosen = if legacy { &old } else { &new };
            fixture(chosen);
            let mut s = conflict(&local, &old);
            let plan = s.preview_selection(chosen, None).unwrap();
            let dest = plan.activation().path.clone();
            if queued {
                s.queue_selection(plan.clone(), None).unwrap();
            }
            cut(chosen);
            let before = (contents(&old), contents(&new));
            let code = select::conflict_error(select::check_closed_wal(chosen).unwrap_err());
            assert!(code.starts_with("storageWalIndexBlank|"));
            if queued {
                let err = Storage::discover(&old, &local).err().unwrap().to_string();
                assert!(err.starts_with(&format!("storageConflict:{code}")), "{err}");
                assert!(Storage::discover(&old, &local).is_err());
            } else {
                assert_eq!(
                    select::conflict_error(s.queue_selection(plan, None).unwrap_err()),
                    code
                );
                assert!(!choice_dir(&new).exists());
            }
            assert_eq!(before, (contents(&old), contents(&new)));
            assert!(!dest.exists() && !receipts(&choice_dir(&new)).exists());
        }
    }
}

#[test]
fn preflight_accepts_a_verified_copy_and_rejects_the_same_cut_at_a_custom_root() {
    let (_tmp, local, old, new) = dual();
    fixture(&new);
    let before = (contents(&old), contents(&new));
    let mut s = conflict(&local, &old);
    let plan = s.preview_selection(&new, None).unwrap();
    let target = plan.activation().clone();
    assert_ne!(target.path, new);
    s.queue_selection(plan, None).unwrap();
    for _ in 0..2 {
        let (active, db, _) = Storage::discover(&old, &local).unwrap();
        assert_eq!(active.record.active, target);
        assert_eq!(counts(&db), (2, 2, 2));
        let folder = repo::monitored_folders(&db).unwrap().remove(0);
        assert!(folder.paused);
        let cas = CasStore::managed(target.clone());
        let timeline =
            serde_json::to_value(folder::timeline(&db, &cas, folder.id).unwrap()).unwrap();
        assert_eq!(timeline["points"][0]["note"], "last");
        let out = tempfile::tempdir().unwrap();
        let req = folder::Request {
            folder_id: folder.id,
            point_id: timeline["points"][0]["id"].as_i64().unwrap(),
            destination: Some(out.path().to_str().unwrap().into()),
        };
        let preview = folder::preview(&db, &cas, &req).unwrap();
        folder::restore(&db, &cas, &req, &preview.token, false).unwrap();
        assert_eq!(
            fs::read(out.path().join("data.bin")).unwrap(),
            b"latest\x00\xff"
        );
    }
    assert_eq!(before, (contents(&old), contents(&new)));
    // No Storage object, CAS or control records are required for preflight.
    let custom = local.join("custom");
    fs::create_dir(&custom).unwrap();
    for name in ["db.sqlite", "db.sqlite-wal", "db.sqlite-shm"] {
        fs::copy(new.join(name), custom.join(name)).unwrap();
    }
    select::check_closed_wal(&custom).unwrap();
    cut(&custom);
    let before = contents(&custom);
    assert!(
        select::conflict_error(select::check_closed_wal(&custom).unwrap_err())
            .starts_with("storageWalIndexBlank|")
    );
    assert_eq!(before, contents(&custom));
}
