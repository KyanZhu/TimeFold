use super::*;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

mod edge_tests;
mod index_tests;

const MODE: &str = "TIMEFOLD_SYNTHETIC_JOURNAL_MODE";
const LIB: &str = "TIMEFOLD_SYNTHETIC_JOURNAL_PATH";

fn writer(root: &Path, mode: &str) -> Command {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args([
        "--exact",
        "storage::return_tests::journal_tests::writer_process",
        "--nocapture",
    ])
    .env(MODE, mode)
    .env(LIB, root);
    cmd
}

#[test]
fn writer_process() {
    let Ok(mode) = std::env::var(MODE) else {
        return;
    };
    let root = PathBuf::from(std::env::var_os(LIB).unwrap());
    let db = existing(&root).unwrap();
    if mode == "rollback" {
        db.execute_batch("PRAGMA journal_mode=DELETE; BEGIN IMMEDIATE;")
            .unwrap();
        repo::set_setting(&db, "test", "uncommitted").unwrap();
        std::process::exit(0)
    }
    if mode == "wal-only" {
        db.execute_batch("PRAGMA locking_mode=EXCLUSIVE;").unwrap();
    }
    db.execute_batch("PRAGMA wal_autocheckpoint=0; BEGIN IMMEDIATE; COMMIT")
        .unwrap();
    if mode == "edge" {
        edge_tests::write_history(&db, &root);
        std::process::exit(0)
    }
    if mode == "empty" {
        std::process::exit(0)
    }
    if mode == "hold" {
        db.execute_batch("BEGIN IMMEDIATE").unwrap();
        fs::write(root.parent().unwrap().join("ready"), b"").unwrap();
        std::io::stdin().read_line(&mut String::new()).unwrap();
        return;
    }
    if mode.starts_with("reuse") {
        db.execute_batch("PRAGMA synchronous=NORMAL").unwrap();
        repo::set_setting(&db, "test", "old").unwrap();
        let pages: usize = db.query_row("PRAGMA page_count", [], |r| r.get(0)).unwrap();
        repo::set_setting(&db, "padding", &"p".repeat((517 - pages) * 4092)).unwrap();
        db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA wal_autocheckpoint=1012")
            .unwrap();
        for n in 0..1012 {
            repo::set_setting(&db, "test", &n.to_string()).unwrap();
        }
        assert_eq!(
            root.join("db.sqlite-wal").metadata().unwrap().len(),
            4169472
        );
        assert_eq!(root.join("db.sqlite").metadata().unwrap().len(), 2117632);
        // The next write reuses frame one. Repeat with a shorter generation.
        if mode != "reuse" {
            for n in 0..600 {
                repo::set_setting(&db, "test", &n.to_string()).unwrap();
            }
            let n: i64 = db
                .query_row("PRAGMA wal_checkpoint(FULL)", [], |r| r.get(2))
                .unwrap();
            assert_eq!(n, 600);
        }
    }
    repo::set_setting(&db, "test", "committed").unwrap();
    match mode.as_str() {
        "closed" => return,
        "large-index" => {
            db.execute_batch("PRAGMA synchronous=NORMAL").unwrap();
            for n in 0..4065 {
                repo::set_setting(&db, "test", &n.to_string()).unwrap();
            }
            repo::set_setting(&db, "test", "committed").unwrap();
        }
        "deferred-close" => {
            db.set_db_config(
                rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
                true,
            )
            .unwrap();
            return;
        }
        "checkpoint" => {
            let (busy, frames, copied): (i64, i64, i64) = db
                .query_row("PRAGMA wal_checkpoint(FULL)", [], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .unwrap();
            assert!(busy == 0 && frames > 0 && frames == copied);
        }
        "abrupt" | "wal-only" => (),
        "truncate" => db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap(),
        "history" | "reuse" | "reuse-twice" | "reuse-spill" | "history-spill" | "reuse-split" => {
            let watched = root.parent().unwrap().join("watched");
            fs::create_dir(&watched).unwrap();
            let add = |path: &Path| {
                repo::insert_folder(&db, path.to_str().unwrap(), "folder", &Default::default())
                    .unwrap()
                    .id
            };
            let id = add(&watched);
            let stopped = add(&watched.with_file_name("stopped"));
            repo::stop_watching(&db, stopped).unwrap();
            let deleted = add(&watched.with_file_name("deleted"));
            db.execute("UPDATE folders SET deleted_at=1 WHERE id=?", [deleted])
                .unwrap();
            let cas = CasStore::new(root.join("cas"));
            let file = repo::upsert_file(&db, id, "test.bin", false, None, 0).unwrap();
            let bytes = b"history\x00\xff";
            fs::write(watched.join("test.bin"), bytes).unwrap();
            let hash = cas.put_with_compression(bytes, true).unwrap();
            repo::increment_cas_ref(&db, &hash, bytes.len() as i64).unwrap();
            repo::insert_snapshot(&db, file.id, &hash, bytes.len() as i64, 0, "manual").unwrap();
            folder::capture_manual(&db, &cas, id, Some("point note"))
                .unwrap()
                .unwrap();
            db.execute_batch("UPDATE files SET note='file note'")
                .unwrap();
            if mode == "reuse-split" {
                // Capture an actual previous commit just before the latest note.
                use std::io::Read;
                let mut header = [0; 48];
                fs::File::open(root.join("db.sqlite-shm"))
                    .unwrap()
                    .read_exact(&mut header)
                    .unwrap();
                fs::write(root.parent().unwrap().join("previous"), header).unwrap();
            }
            db.execute_batch("UPDATE snapshots SET note='version note'")
                .unwrap();
            if mode.ends_with("spill") {
                db.execute_batch("PRAGMA cache_size=2;BEGIN IMMEDIATE")
                    .unwrap();
                repo::set_setting(&db, "test", &"z".repeat(512 * 1024)).unwrap();
                std::process::exit(0)
            }
            db.execute_batch("BEGIN IMMEDIATE").unwrap();
            repo::set_setting(&db, "test", "uncommitted").unwrap();
        }
        "spilled" => {
            db.execute_batch("PRAGMA cache_size=2; BEGIN IMMEDIATE;")
                .unwrap();
            repo::set_setting(&db, "test", &"x".repeat(512 * 1024)).unwrap();
        }
        _ => panic!(),
    }
    std::process::exit(0)
}

#[test]
fn reuse_preview() {
    for mode in ["reuse", "reuse-twice", "history-spill", "reuse-spill"] {
        let (_tmp, local, old, new) = dual();
        assert!(writer(&new, mode).status().unwrap().success());
        let before = contents(&local);
        let (digest, frames) = reference_digest(&new);
        let lengths = ["db.sqlite", "db.sqlite-wal", "db.sqlite-shm"]
            .map(|name| new.join(name).metadata().unwrap().len());
        let s = conflict(&local, &old);
        let result = s
            .preview_selection(&new, None)
            .map_err(select::conflict_error);
        println!(
            "{} {:?} frames={} preview={:?}",
            mode,
            lengths,
            frames,
            result.as_ref().map(|_| ())
        );
        if mode.starts_with("reuse") {
            assert_eq!(lengths, [2117632, 4169472, 32768]);
            assert_eq!(frames, 26);
        }
        assert_eq!(before, contents(&local));
        if mode.ends_with("spill") {
            assert!(result
                .unwrap_err()
                .starts_with("storageWalCurrentTail|TFW1 "));
        } else {
            assert_eq!(
                serde_json::to_value(result.unwrap()).unwrap()["digest"],
                digest
            );
        }
    }
}

// Independent normal-mode SQLite reader of the closed fixture, without
// calling the product's snapshot, WAL parser or exclusive checkpoint.
fn reference_digest(root: &Path) -> (String, i64) {
    reference_files(root, true)
}

fn reference_files(root: &Path, with_index: bool) -> (String, i64) {
    let reference = tempfile::tempdir().unwrap();
    for name in ["db.sqlite", "db.sqlite-wal", "db.sqlite-shm"] {
        if !with_index && name == "db.sqlite-shm" {
            continue;
        }
        fs::copy(root.join(name), reference.path().join(name)).unwrap();
    }
    let db = Connection::open(reference.path().join("db.sqlite")).unwrap();
    let mut verified = Connection::open_in_memory().unwrap();
    {
        let copy = rusqlite::backup::Backup::new(&db, &mut verified).unwrap();
        assert!(matches!(
            copy.step(-1).unwrap(),
            rusqlite::backup::StepResult::Done
        ));
    }
    assert_eq!(
        repo::get_setting(&verified, "test").unwrap().as_deref(),
        Some("committed")
    );
    let digest = transfer::database_hash(&verified).unwrap();
    assert_eq!(transfer::database_hash(&db).unwrap(), digest);
    let frames: i64 = db
        .query_row("PRAGMA wal_checkpoint(FULL)", [], |r| r.get(1))
        .unwrap();
    (hex::encode(digest), frames)
}

#[test]
fn isolated_exit() {
    for mode in ["closed", "empty", "checkpoint", "abrupt", "wal-only"] {
        let (_tmp, local, old, new) = dual();
        assert!(writer(&new, mode).status().unwrap().success());
        let lengths = ["db.sqlite-wal", "db.sqlite-shm"]
            .map(|name| fs::metadata(new.join(name)).ok().map(|m| m.len()));
        let before = contents(&local);
        let mut s = conflict(&local, &old);
        let preview = s.preview_selection(&new, None);
        println!("SQLite {} {mode} {lengths:?}", rusqlite::version());
        assert_eq!(lengths[0].is_none(), mode == "closed");
        assert_eq!(lengths[0] == Some(0), mode == "empty");
        assert_eq!(lengths[1].is_none(), matches!(mode, "closed" | "wal-only"));
        if mode == "wal-only" {
            // Even a genuine exclusive writer leaves no independent witness
            // that distinguishes this log from an earlier commit prefix.
            assert!(reference_files(&new, false).1 > 0);
            assert!(
                select::conflict_error(preview.unwrap_err()).starts_with("storageWalIndexAbsent|")
            );
            assert_eq!(before, contents(&local));
            continue;
        }
        let plan = preview.unwrap();
        select::check_closed_wal(&new).unwrap();
        assert_eq!(plan.activation().path == new, mode == "closed");
        assert_eq!(before, contents(&local));
        let original = contents(&new);
        let target = plan.activation().clone();
        s.queue_selection(plan, None).unwrap();
        for _ in 0..2 {
            let (active, db, _) = Storage::discover(&old, &local).unwrap();
            assert_eq!(active.record.active, target);
            assert_eq!(
                repo::get_setting(&db, "test").unwrap().is_some(),
                mode != "empty"
            );
            if mode != "closed" {
                assert_eq!(original, contents(&new));
            }
        }
    }
}

#[test]
fn committed_history_in_both_directions() {
    for (legacy, mode) in [
        (false, "history"),
        (true, "history"),
        (false, "reuse-twice"),
        (true, "reuse"),
        (false, "reuse-split"),
        (true, "reuse-split"),
    ] {
        let (_tmp, local, old, new) = dual();
        let (chosen, other) = if legacy { (&old, &new) } else { (&new, &old) };
        let main = fs::read(chosen.join("db.sqlite")).unwrap();
        assert!(writer(chosen, mode).status().unwrap().success());
        if mode == "reuse-split" {
            index_tests::split(chosen, legacy);
        }
        if mode == "history" {
            assert_eq!(main, fs::read(chosen.join("db.sqlite")).unwrap());
        }
        let before = contents(&local);
        let (expected, _) = reference_digest(chosen);
        if mode == "reuse-split" {
            assert_eq!(reference_files(chosen, false), (expected.clone(), 26));
        }
        let mut s = conflict(&local, &old);
        drop(s.preview_selection(chosen, None).unwrap());
        let plan = s.preview_selection(chosen, None).unwrap();
        let summary = serde_json::to_value(&plan).unwrap();
        assert_eq!(summary["digest"], expected);
        assert_eq!(summary["versions"], 1);
        assert_eq!(summary["points"], 1);
        assert_eq!(summary["notes"], 3);
        assert_eq!(summary["watching"], 1);
        assert_eq!(before, contents(&local));
        let originals = (contents(chosen), contents(other));
        let target = plan.activation().clone();
        assert_ne!(&target.path, chosen);
        s.queue_selection(serde_json::from_value(summary).unwrap(), None)
            .unwrap();
        assert!(!target.path.exists());
        for pass in 0..3 {
            let (mut active, db, notice) = Storage::discover(&old, &local).unwrap();
            assert_eq!(active.record.active, target);
            assert_eq!(notice.is_some(), pass == 0);
            assert_eq!(
                repo::get_setting(&db, "test").unwrap().as_deref(),
                Some("committed")
            );
            let folders = repo::monitored_folders(&db).unwrap();
            assert_eq!(folders.len(), 1);
            assert!(folders[0].paused);
            assert_eq!(db.query_row("SELECT count(*) FROM folders WHERE active=0 AND paused=0 AND deleted_at IS NULL",[],|r|r.get::<_,i64>(0)).unwrap(),2);
            let id = folders[0].id;
            let file = &repo::list_files(&db, id, false).unwrap()[0];
            assert_eq!(file.note.as_deref(), Some("file note"));
            let snap = &repo::list_snapshots(&db, file.id).unwrap()[0];
            assert_eq!(snap.note.as_deref(), Some("version note"));
            let cas = CasStore::managed(target.clone());
            assert_eq!(
                cas.get_verified(&snap.content_hash).unwrap(),
                b"history\x00\xff"
            );
            let timeline = serde_json::to_value(folder::timeline(&db, &cas, id).unwrap()).unwrap();
            assert_eq!(timeline["points"][0]["note"], "point note");
            let out = local.join(format!("restore-{pass}"));
            fs::create_dir(&out).unwrap();
            let req = folder::Request {
                folder_id: id,
                point_id: timeline["points"][0]["id"].as_i64().unwrap(),
                destination: Some(out.to_str().unwrap().into()),
            };
            let preview = folder::preview(&db, &cas, &req).unwrap();
            folder::restore(&db, &cas, &req, &preview.token, false).unwrap();
            assert_eq!(fs::read(out.join("test.bin")).unwrap(), b"history\x00\xff");
            assert_eq!(originals, (contents(chosen), contents(other)));
            if pass == 2 {
                let back = active.preview_selection(other, Some(&db)).unwrap();
                active.queue_selection(back, Some(&db)).unwrap();
            }
        }
        for _ in 0..2 {
            let (active, _, _) = Storage::discover(&old, &local).unwrap();
            assert_eq!(active.record.active.path, *other);
            assert_eq!(originals.0, contents(chosen));
        }
    }
}

#[test]
fn external_writer_release_and_retry() {
    let (_tmp, local, old, new) = dual();
    let mut s = conflict(&local, &old);
    let mut child = writer(&new, "hold").stdin(Stdio::piped()).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !new.parent().unwrap().join("ready").exists() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    // SQLite holds byte-range locks on SHM. Do not try to read through them.
    let before = (contents(&old), fs::read(new.join("db.sqlite")).unwrap());
    assert_eq!(
        select::conflict_error(select::check_closed_wal(&new).unwrap_err()),
        "storageLocked"
    );
    assert_eq!(
        select::conflict_error(s.preview_selection(&new, None).unwrap_err()),
        "storageLocked"
    );
    assert_eq!(
        before,
        (contents(&old), fs::read(new.join("db.sqlite")).unwrap())
    );
    assert!(!choice_dir(&new).exists());
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    select::check_closed_wal(&new).unwrap();
    let plan = s.preview_selection(&new, None).unwrap();
    assert_eq!(plan.activation().path, new);
    s.queue_selection(plan, None).unwrap();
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

#[test]
fn ambiguous_journals_permissions_and_damage_do_not_write() {
    for mode in [
        "rollback",
        "spilled",
        "orphan",
        "readonly",
        "corrupt",
        "truncated",
        "damaged",
        "mixed-index",
        "missing-cas",
    ] {
        let (_tmp, local, old, new) = dual();
        let s = conflict(&local, &old);
        let db = new.join("db.sqlite");
        let wal = new.join("db.sqlite-wal");
        let key = match mode {
            "readonly" => {
                let mut p = fs::metadata(&db).unwrap().permissions();
                p.set_readonly(true);
                fs::set_permissions(&db, p).unwrap();
                "storageAccessDenied"
            }
            "corrupt" => {
                fs::write(&db, b"broken").unwrap();
                "storageDatabaseInvalid"
            }
            "rollback" => {
                assert!(writer(&new, mode).status().unwrap().success());
                assert!(new.join("db.sqlite-journal").metadata().unwrap().len() > 0);
                "storageRollbackJournal"
            }
            "missing-cas" => {
                assert!(writer(&new, "history").status().unwrap().success());
                let shard = fs::read_dir(new.join("cas"))
                    .unwrap()
                    .flatten()
                    .find(|p| p.path().is_dir())
                    .unwrap();
                fs::rename(shard.path(), local.join("offline")).unwrap();
                "storageVerificationFailed"
            }
            _ => {
                assert!(
                    writer(&new, if mode == "spilled" { mode } else { "abrupt" })
                        .status()
                        .unwrap()
                        .success()
                );
                match mode {
                    "mixed-index" => {
                        let index = new.join("db.sqlite-shm");
                        let mut bytes = fs::read(&index).unwrap();
                        bytes[32] ^= 1;
                        bytes[80] ^= 1;
                        fs::write(&index, bytes).unwrap();
                    }
                    "orphan" => fs::rename(&wal, local.join("offline-wal")).unwrap(),
                    "truncated" => fs::File::options()
                        .write(true)
                        .open(&wal)
                        .unwrap()
                        .set_len(0)
                        .unwrap(),
                    "damaged" => {
                        let mut data = fs::read(&wal).unwrap();
                        *data.last_mut().unwrap() ^= 1;
                        fs::write(&wal, data).unwrap();
                    }
                    _ => assert!(wal.metadata().unwrap().len() > 100_000),
                }
                match mode {
                    "orphan" => "storageWalMissing",
                    "spilled" => "storageWalCurrentTail",
                    "mixed-index" => "storageWalIndexHeader",
                    _ => "storageWalIndexCommit",
                }
            }
        };
        let before = contents(&local);
        let error = s.preview_selection(&new, None).unwrap_err();
        println!("{mode} {error}");
        let message = select::conflict_error(error);
        assert_eq!(message.split('|').next().unwrap(), key, "{mode}");
        assert_eq!(before, contents(&local));
    }
}

#[test]
fn custom_migration_wal_is_selectable_from_settings() {
    let (_tmp, local, old) = sandbox();
    let new = local.join("TimeFold/data");
    let custom = local.join("custom");
    fs::create_dir(&custom).unwrap();
    let (mut original, db, _) = Storage::start(&old).unwrap();
    let plan = original.plan(&db, Some(custom.clone())).unwrap();
    original.queue(&db, plan).unwrap();
    drop(db);
    drop(Storage::start(&old).unwrap());
    drop(Storage::start(&new).unwrap());
    assert!(writer(&custom, "abrupt").status().unwrap().success());
    let before = contents(&custom);
    let mut pending = conflict(&local, &old);
    let clean = pending.preview_selection(&new, None).unwrap();
    pending.queue_selection(clean, None).unwrap();
    let (mut active, db, _) = Storage::discover(&old, &local).unwrap();
    let plan = active.preview_selection(&custom, Some(&db)).unwrap();
    let target = plan.activation().clone();
    active.queue_selection(plan, Some(&db)).unwrap();
    drop(db);
    for _ in 0..2 {
        let (active, db, _) = Storage::discover(&old, &local).unwrap();
        assert_eq!(active.record.active, target);
        assert_eq!(
            repo::get_setting(&db, "test").unwrap().as_deref(),
            Some("committed")
        );
        assert_eq!(before, contents(&custom));
    }
}

#[test]
fn committed_wal_change_invalidates_preview() {
    let (_tmp, local, old, new) = dual();
    assert!(writer(&new, "abrupt").status().unwrap().success());
    let mut s = conflict(&local, &old);
    let stale = s.preview_selection(&new, None).unwrap();
    let main = fs::read(new.join("db.sqlite")).unwrap();
    assert!(writer(&new, "history").status().unwrap().success());
    assert_eq!(main, fs::read(new.join("db.sqlite")).unwrap());
    let before = contents(&local);
    assert_eq!(
        select::conflict_error(s.queue_selection(stale, None).unwrap_err()),
        "storageSelectionChanged"
    );
    let renewed = s.preview_selection(&new, None).unwrap();
    assert_eq!(serde_json::to_value(renewed).unwrap()["notes"], 3);
    assert_eq!(before, contents(&local));
}

#[test]
fn direct_startup_reopens_proven_history_with_an_interrupted_index_update() {
    for mode in ["edge", "reuse-split"] {
        let (_tmp, local, old, new) = dual();
        assert!(writer(&new, mode).status().unwrap().success());
        let sizes = ["db.sqlite", "db.sqlite-wal", "db.sqlite-shm"]
            .map(|name| fs::metadata(new.join(name)).unwrap().len());
        assert_eq!(sizes, [2117632, 4169472, 32768]);
        let (count, note, name, bytes) = if mode == "edge" {
            let shm = new.join("db.sqlite-shm");
            let mut index = fs::read(&shm).unwrap();
            index[40] ^= 1;
            fs::write(shm, index).unwrap();
            (2, "last", "data.bin", b"latest\x00\xff".as_slice())
        } else {
            index_tests::split(&new, false);
            (1, "point note", "test.bin", b"history\x00\xff".as_slice())
        };
        let untouched = contents(old.parent().unwrap());
        for pass in 0..3 {
            let (s, db, notice) = Storage::discover(&old, &local).unwrap();
            assert!(s.at_default() && notice.is_none());
            assert_eq!(s.record.active.path, new);
            assert!(!choice_dir(&new).exists());
            let watched = repo::monitored_folders(&db).unwrap();
            assert_eq!(watched.len(), 1);
            let id = watched[0].id;
            let file = repo::list_files(&db, id, false).unwrap().remove(0);
            let versions = repo::list_snapshots(&db, file.id).unwrap();
            assert_eq!(versions.len(), count);
            let cas = CasStore::managed(s.record.active.clone());
            assert_eq!(cas.get_verified(&versions[0].content_hash).unwrap(), bytes);
            if mode == "reuse-split" {
                assert_eq!(file.note.as_deref(), Some("file note"));
                assert_eq!(versions[0].note.as_deref(), Some("version note"));
            }
            let timeline = serde_json::to_value(folder::timeline(&db, &cas, id).unwrap()).unwrap();
            assert_eq!(timeline["points"].as_array().unwrap().len(), count);
            assert_eq!(timeline["points"][0]["note"], note);
            let out = tempfile::tempdir().unwrap();
            let req = folder::Request {
                folder_id: id,
                point_id: timeline["points"][0]["id"].as_i64().unwrap(),
                destination: Some(out.path().to_str().unwrap().into()),
            };
            let preview = folder::preview(&db, &cas, &req).unwrap();
            folder::restore(&db, &cas, &req, &preview.token, false).unwrap();
            assert_eq!(fs::read(out.path().join(name)).unwrap(), bytes);
            assert_eq!(untouched, contents(old.parent().unwrap()));
            println!("{mode} {sizes:?} pass={pass} versions={count} points={count} latest note={note} restored");
        }
    }
}

#[test]
fn automatic_default_verifies_journals_before_opening_either_library() {
    for mode in ["abrupt", "rollback", "spilled", "orphan"] {
        let (_tmp, local, old, new) = dual();
        let input = if mode == "orphan" { "abrupt" } else { mode };
        assert!(writer(&new, input).status().unwrap().success());
        if mode == "orphan" {
            fs::rename(new.join("db.sqlite-wal"), local.join("saved-wal")).unwrap();
        }
        let before = contents(&local);
        let legacy = contents(old.parent().unwrap());
        for _ in 0..2 {
            let result = Storage::discover(&old, &local);
            if mode == "abrupt" {
                let (s, db, notice) = result.unwrap();
                assert!(s.at_default() && notice.is_none());
                assert_eq!(
                    repo::get_setting(&db, "test").unwrap().as_deref(),
                    Some("committed")
                );
            } else {
                let message = result.err().unwrap().to_string();
                let expected = match mode {
                    "rollback" => "storageRollbackJournal",
                    "spilled" => "storageWalCurrentTail|TFW1",
                    _ => "storageWalMissing",
                };
                assert!(message.starts_with(expected), "{mode} {message}");
                assert_eq!(before, contents(&local));
            }
            assert_eq!(legacy, contents(old.parent().unwrap()));
        }
    }
}

#[test]
fn rejected_wal_at_restart_keeps_both_originals_and_does_not_retry() {
    let (_tmp, local, old, new) = dual();
    assert!(writer(&new, "abrupt").status().unwrap().success());
    let mut s = conflict(&local, &old);
    let plan = s.preview_selection(&new, None).unwrap();
    let dest = plan.activation().path.clone();
    s.queue_selection(plan, None).unwrap();
    assert!(writer(&new, "spilled").status().unwrap().success());
    let before = (contents(&old), contents(&new));
    let err = Storage::discover(&old, &local).err().unwrap().to_string();
    assert!(
        err.starts_with("storageConflict:storageWalCurrentTail|TFW1 "),
        "{err}"
    );
    assert!(Storage::discover(&old, &local).is_err());
    assert_eq!(before, (contents(&old), contents(&new)));
    assert!(!receipts(&choice_dir(&new)).exists());
    assert!(!dest.exists());
}

#[test]
fn truncated_checkpoint_with_empty_wal_preserves_the_commit() {
    let (_tmp, local, old, new) = dual();
    assert!(writer(&new, "truncate").status().unwrap().success());
    assert_eq!(new.join("db.sqlite-wal").metadata().unwrap().len(), 0);
    let before = contents(&local);
    let (expected, frames) = reference_digest(&new);
    assert_eq!(frames, 0);
    let plan = conflict(&local, &old)
        .preview_selection(&new, None)
        .unwrap();
    assert_ne!(plan.activation().path, new);
    assert_eq!(serde_json::to_value(plan).unwrap()["digest"], expected);
    assert_eq!(before, contents(&local));
}

#[test]
fn changing_only_index_or_copy_path_invalidates_consent() {
    for queued in [false, true] {
        let (_tmp, local, old, new) = dual();
        assert!(writer(&new, "abrupt").status().unwrap().success());
        let mut s = conflict(&local, &old);
        let plan = s.preview_selection(&new, None).unwrap();
        let dest = plan.activation().path.clone();
        let mut forged = serde_json::to_value(&plan).unwrap();
        forged["wal"]["copy"]["path"] = serde_json::to_value(&old).unwrap();
        assert!(s
            .queue_selection(serde_json::from_value(forged).unwrap(), None)
            .is_err());
        if queued {
            s.queue_selection(plan.clone(), None).unwrap();
        }
        let index = new.join("db.sqlite-shm");
        let mut data = fs::read(&index).unwrap();
        *data.last_mut().unwrap() ^= 1;
        fs::write(&index, data).unwrap();
        let before = (contents(&old), contents(&new));
        if queued {
            let err = Storage::discover(&old, &local).err().unwrap().to_string();
            assert!(
                err.starts_with("storageConflict:storageSelectionChanged"),
                "{err}"
            );
            assert!(Storage::discover(&old, &local).is_err());
        } else {
            assert_eq!(
                select::conflict_error(s.queue_selection(plan, None).unwrap_err()),
                "storageSelectionChanged"
            );
            assert!(!choice_dir(&new).exists());
        }
        assert_eq!(before, (contents(&old), contents(&new)));
        assert!(!receipts(&choice_dir(&new)).exists());
        assert!(!dest.exists());
    }
}
