use super::*;
use crate::{commands::recover::run_bulk_recover, store::cas::CasStore};
use std::sync::Arc;
use tauri::test::{mock_builder, mock_context, noop_assets};

fn tree(dir: &Path) -> BTreeMap<PathBuf, String> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let hash = if path.is_dir() {
                walk(base, &path, out);
                "directory".into()
            } else {
                hex::encode(transfer::digest(fs::File::open(&path).unwrap()).unwrap())
            };
            out.insert(path.strip_prefix(base).unwrap().to_owned(), hash);
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

struct Fixture {
    _tmp: tempfile::TempDir,
    local: PathBuf,
    old: PathBuf,
    source: PathBuf,
    storage: Storage,
}

impl Fixture {
    fn new() -> Self {
        Self::setup(false)
    }
    fn setup(whole: bool) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let local = paths::directory(tmp.path()).unwrap();
        let old = local.join("previous");
        let (s, db, _) = if whole {
            Storage::launch_library(&old, &local)
        } else {
            Storage::discover(&old, &local)
        }
        .unwrap();
        let source = s.record.active.path.clone();
        let cas = CasStore::managed(s.record.active.clone());
        for i in 1..=3 {
            let root = local.join(format!("project{i}"));
            fs::create_dir_all(root.join("sub/empty")).unwrap();
            let f = repo::insert_folder(
                &db,
                root.to_str().unwrap(),
                &format!("项目 {i}"),
                &Default::default(),
            )
            .unwrap();
            let key = format!("file_scan.v1.{i}");
            let status = if i == 3 { "paused" } else { "complete" };
            let scan = serde_json::json!({"folder_id":i,"created_at":f.created_at,"generation":1,
               "status":status,"scanned":2,"total":if i==3 {3} else {2},"succeeded":2,"failed":0,"skipped":0});
            repo::set_setting(&db, &key, &scan.to_string()).unwrap();
            for (relative, text) in [
                ("sub/shared.bin", "same".to_string()),
                ("文.txt", format!("folder {i}")),
            ] {
                fs::write(root.join(relative), text.as_bytes()).unwrap();
                let hash = cas
                    .put_with_compression(text.as_bytes(), relative.ends_with(".bin"))
                    .unwrap();
                let file = repo::upsert_file(&db, i, relative, false, Some(&hash), 7).unwrap();
                repo::increment_cas_ref(&db, &hash, text.len() as i64).unwrap();
                repo::insert_snapshot(&db, file.id, &hash, text.len() as i64, 0, "manual").unwrap();
            }
            folder::capture_manual(&db, &cas, i, Some("point note"))
                .unwrap()
                .unwrap();
            repo::set_path_override(&db, i, "sub", true).unwrap();
        }
        db.execute_batch(
            "UPDATE files SET note='file note'; UPDATE snapshots SET note='version note';
            INSERT INTO rename_events VALUES(1,1,'original.bin','sub/shared.bin',123);",
        )
        .unwrap();
        repo::stop_watching(&db, 2).unwrap();
        drop(db);
        let storage = if whole {
            Storage::library_context(&old, &local)
        } else {
            Storage::diagnosis_context(&old, &local)
        }
        .unwrap();
        Self {
            _tmp: tmp,
            local,
            old,
            source,
            storage,
        }
    }

    fn audit(&self, session: &mut Session) -> Report {
        session.diagnose(&self.storage, None, None).unwrap()
    }

    fn prepare(&self, session: &mut Session, ids: &[i64]) -> Destination {
        let r = self.audit(session);
        session
            .prepare(
                &self.storage,
                None,
                r.token,
                self.local.clone(),
                ids.iter().copied().collect(),
            )
            .unwrap()
    }
}

#[test]
fn three_projects_cancel_all_complete_and_manual_then_reopen_twice_and_export() {
    check_recovery(false);
}
#[test]
fn whole_recovery_four_choices() {
    check_recovery(true);
}

fn check_recovery(whole: bool) {
    for ids in [vec![], vec![1, 2], vec![3], vec![1, 2, 3]] {
        let mut fx = Fixture::setup(whole);
        let before = tree(&fx.local);
        let mut session = Session::default();
        let report = fx.audit(&mut session);
        // The current library cannot be made its own switch target.
        assert!(fx.storage.preview_selection(&fx.source, None).is_err());
        assert_eq!(
            report
                .folders
                .iter()
                .filter(|f| f.complete)
                .map(|p| p.id)
                .collect::<Vec<_>>(),
            [1, 2]
        );
        assert!(!report.folders[2].scan_complete && report.folders[2].available());
        assert_eq!(before, tree(&fx.local));
        if ids.is_empty() {
            let plan = fx.prepare(&mut session, &[1]);
            session.cancel(&session.report.as_ref().unwrap().token.clone());
            assert!(session.execute(&fx.storage, None, &plan.token).is_err());
            assert_eq!(before, tree(&fx.local));
            continue;
        }
        let plan = fx.prepare(&mut session, &ids);
        assert!(!plan.library.path.exists());
        let approved = session
            .execute(&fx.storage, None, &plan.token)
            .unwrap()
            .selection
            .unwrap();
        assert_eq!(approved.target, plan.library);
        assert_eq!(
            before
                .iter()
                .filter(|(k, _)| k.starts_with("TimeFold"))
                .collect::<Vec<_>>(),
            tree(&fx.local)
                .iter()
                .filter(|(k, _)| k.starts_with("TimeFold"))
                .collect::<Vec<_>>()
        );
        let original = tree(&fx.source);
        assert!(session.execute(&fx.storage, None, &plan.token).is_err());
        if whole {
            fx.storage.queue_selection(approved, None).unwrap();
        } else {
            session
                .queue_choice(&fx.old, &fx.storage.preferred, approved)
                .unwrap();
        }
        for boot in 1..=2 {
            let (s, db, notice) = if whole {
                Storage::launch_library(&fx.old, &fx.local)
            } else {
                Storage::discover(&fx.old, &fx.local)
            }
            .unwrap();
            assert_eq!(s.record.active, plan.library);
            assert_eq!(notice.is_some(), !whole && boot == 1);
            let folders = repo::list_folders(&db).unwrap();
            assert_eq!(folders.iter().map(|f| f.id).collect::<Vec<_>>(), ids);
            assert!(folders
                .iter()
                .all(|f| f.paused == f.active && f.active == (f.id != 2)));
            assert!(!db
                .prepare("SELECT 1 FROM app_settings WHERE key GLOB 'file_scan.*'")
                .unwrap()
                .exists([])
                .unwrap());
            assert!(!db.prepare("SELECT 1 FROM cas_refs c WHERE ref_count<>(SELECT count(*) FROM snapshots s WHERE s.content_hash=c.content_hash)+(SELECT count(*) FROM point_objects p WHERE p.content_hash=c.content_hash)").unwrap().exists([]).unwrap());
            assert_eq!(
                db.query_row("SELECT COUNT(*) FROM cas_refs", [], |r| r
                    .get::<_, usize>(0))
                    .unwrap(),
                ids.len() + 1
            );
            assert_eq!(
                db.query_row("SELECT COUNT(*) FROM rename_events", [], |r| r
                    .get::<_, usize>(0))
                    .unwrap(),
                usize::from(ids.contains(&1))
            );
            assert_eq!(
                tree(&plan.library.path.join("cas"))
                    .values()
                    .filter(|v| *v != "directory")
                    .count(),
                ids.len() + 2
            );
            if boot == 1 {
                continue;
            }
            let app = mock_builder().build(mock_context(noop_assets())).unwrap();
            let db = Arc::new(Mutex::new(db));
            let cas = Arc::new(CasStore::managed(plan.library.clone()));
            for id in &ids {
                let out = fx.local.join(format!("out{id}"));
                fs::create_dir(&out).unwrap();
                let expected = tree(&fx.local.join(format!("project{id}")));
                {
                    let db = db.lock().unwrap();
                    assert!(repo::path_paused(&db, *id, "sub/shared.bin", false).unwrap());
                    let timeline =
                        serde_json::to_value(folder::timeline(&db, &cas, *id).unwrap()).unwrap();
                    assert_eq!(timeline["points"][0]["note"], "point note");
                    assert_eq!(timeline["unavailable"], 0);
                    assert!(repo::list_files(&db, *id, true).unwrap().iter().all(|f| f
                        .note
                        .as_deref()
                        == Some("file note")
                        && repo::list_snapshots(&db, f.id).unwrap()[0].note.as_deref()
                            == Some("version note")));
                    let req = folder::Request {
                        folder_id: *id,
                        point_id: *id,
                        destination: Some(out.to_str().unwrap().into()),
                    };
                    let preview = folder::preview(&db, &cas, &req).unwrap();
                    folder::restore(&db, &cas, &req, &preview.token, false).unwrap();
                    assert_eq!(tree(&out), expected);
                }
                let files = fx.local.join(format!("files{id}"));
                fs::create_dir(&files).unwrap();
                let args=serde_json::from_value(serde_json::json!({"folderId":id,"mode":"export","destination":files,"selectedPaths":["sub/shared.bin","文.txt"],"snapshotPoint":{"kind":"latest"}})).unwrap();
                let result = run_bulk_recover(args, app.handle(), &db, &cas).unwrap();
                assert_eq!(result.succeeded, 2);
                let mut expected = expected;
                expected.remove(Path::new("sub/empty"));
                assert_eq!(tree(&files), expected);
                println!("verified exports {id} {expected:?}");
            }
        }
        assert_eq!(original, tree(&fx.source));
        println!("verified selection {ids:?} after two starts");
    }
}

#[test]
fn malformed_scan_key_does_not_block_other_projects_or_verified_history() {
    for expr in ["CAST(X'7BFF7D' AS TEXT)", "X'7BFF7D'"] {
        let fx = Fixture::new();
        let db = existing(&fx.source).unwrap();
        assert_eq!(
            db.execute(
                &format!("UPDATE app_settings SET value={expr} WHERE key='file_scan.v1.3'"),
                [],
            )
            .unwrap(),
            1
        );
        drop(db);
        let before = tree(&fx.local);
        let mut session = Session::default();
        let report = fx.audit(&mut session);
        assert_eq!(tree(&fx.local), before);
        assert_eq!(report.folders.len(), 3);
        for project in &report.folders {
            assert_eq!(project.scan_complete, project.id != 3);
            assert_eq!(project.complete, project.id != 3);
            assert_eq!((project.versions.len(), project.points.len()), (2, 1));
        }
        let original = tree(&fx.source);
        let plan = fx.prepare(&mut session, &[1, 2]);
        let selected = session
            .execute(&fx.storage, None, &plan.token)
            .unwrap()
            .selection
            .unwrap();
        assert_eq!((selected.versions, selected.points), (4, 2));
        assert_eq!(tree(&fx.source), original);
    }
}

#[test]
fn missing_shared_blob_bad_version_and_bad_point_are_independent() {
    let cases = [
        ("UPDATE snapshots SET size_bytes=0 WHERE id=6",(1,1)),
        ("UPDATE snapshots SET content_hash=x'01' WHERE id=6",(1,1)),
        ("UPDATE snapshots SET source=x'01' WHERE id=6",(1,1)),
        ("UPDATE folder_points SET checksum='damaged' WHERE id=3",(2,0)),
        ("DELETE FROM point_objects WHERE point_id=3",(2,0)),
        ("UPDATE folders SET config_json='bad' WHERE id=3",(0,0)),
        ("DELETE FROM app_settings WHERE key='file_scan.v1.3'",(2,1)),
        ("UPDATE app_settings SET value='bad' WHERE key='file_scan.v1.3'",(2,1)),
        ("UPDATE app_settings SET value=(SELECT value FROM app_settings WHERE key='file_scan.v1.1') WHERE key='file_scan.v1.3'",(2,1)),
        ("",(1,0)),
    ];
    for (sql, expected) in cases {
        let fx = Fixture::new();
        if sql.is_empty() {
            CasStore::new(fx.source.join("cas"))
                .remove(&hex::encode(Sha256::digest(b"same")))
                .unwrap();
        } else {
            existing(&fx.source).unwrap().execute_batch(sql).unwrap();
        }
        let before = tree(&fx.source);
        let mut session = Session::default();
        let report = fx.audit(&mut session);
        let f = &report.folders[2];
        assert!(!f.complete && !f.scan_complete);
        assert_eq!((f.versions.len(), f.points.len()), expected, "{sql}");
        assert_eq!(
            report.folders.iter().filter(|f| f.complete).count(),
            if sql.is_empty() { 0 } else { 2 },
            "{sql}"
        );
        let ids = report
            .folders
            .iter()
            .filter(|f| f.available())
            .map(|f| f.id)
            .collect::<Vec<_>>();
        let plan = fx.prepare(&mut session, &ids);
        let approved = session
            .execute(&fx.storage, None, &plan.token)
            .unwrap()
            .selection
            .unwrap();
        assert_eq!(
            approved.versions,
            if sql.is_empty() {
                3
            } else {
                4 + expected.0 as i64
            }
        );
        assert_eq!(
            approved.points,
            if sql.is_empty() {
                0
            } else {
                2 + expected.1 as i64
            }
        );
        assert_eq!(before, tree(&fx.source));
    }
}

#[test]
fn stale_input_target_overlap_occupied_and_crash_debris_never_publish() {
    let fx = Fixture::new();
    let mut session = Session::default();
    for dir in [fx.source.clone(), fx.local.join("project2")] {
        let report = fx.audit(&mut session);
        assert!(session
            .prepare(&fx.storage, None, report.token, dir, BTreeSet::from([1]))
            .is_err());
    }
    let plan = fx.prepare(&mut session, &[1]);
    fs::create_dir(&plan.library.path).unwrap();
    write_new(&plan.library.path.join(COPYING), b"pending").unwrap();
    assert!(session.execute(&fx.storage, None, &plan.token).is_err());
    assert_eq!(tree(&plan.library.path).len(), 1);
    let plan = fx.prepare(&mut session, &[1]);
    existing(&fx.source)
        .unwrap()
        .execute_batch("UPDATE snapshots SET note='changed'")
        .unwrap();
    assert!(session.execute(&fx.storage, None, &plan.token).is_err());
    assert!(!plan.library.path.exists());
    #[cfg(windows)]
    {
        let held = existing(&fx.source).unwrap();
        held.execute_batch("BEGIN IMMEDIATE").unwrap();
        assert!(session.diagnose(&fx.storage, None, None).is_err());
    }
    assert!(capacity(100, 16 * 1024 * 1024).is_err());
    for _ in 0..2 {
        assert_eq!(
            Storage::discover(&fx.old, &fx.local)
                .unwrap()
                .0
                .record
                .active
                .path,
            fx.source
        );
    }
}

#[test]
fn incompatible_schema_only_exports_read_only_evidence() {
    let fx = Fixture::new();
    existing(&fx.source)
        .unwrap()
        .execute_batch("DROP INDEX idx_snapshot_hash;")
        .unwrap();
    evidence_only(fx);
}

#[test]
fn corrupt_duplicate_does_not_hide_verified_alternate_or_claim_complete() {
    let fx = Fixture::new();
    let hash = hex::encode(Sha256::digest(b"same"));
    let path = fx
        .source
        .join("cas")
        .join(&hash[..2])
        .join(&hash[2..4])
        .join(&hash);
    fs::write(path.with_extension("zst"), b"damaged").unwrap();
    fs::write(&path, b"same").unwrap();
    let before = tree(&fx.source);
    let mut session = Session::default();
    let report = fx.audit(&mut session);
    assert!(report
        .folders
        .iter()
        .all(|f| f.available() && !f.complete && f.issues.iter().any(|i| i.kind == "duplicate")));
    let plan = fx.prepare(&mut session, &[1]);
    let selection = session
        .execute(&fx.storage, None, &plan.token)
        .unwrap()
        .selection
        .unwrap();
    assert_eq!((selection.versions, selection.points), (2, 1));
    assert_eq!(before, tree(&fx.source));
}

#[cfg(windows)]
#[test]
fn unproven_wal_keeps_original_refusal_and_never_activates() {
    let orphan = Fixture::new();
    write_new(&orphan.source.join("db.sqlite-shm"), &[0; 32768]).unwrap();
    assert!(Storage::discover(&orphan.old, &orphan.local).is_err());
    evidence_only(orphan);
    let fx = Fixture::new();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "storage::return_tests::journal_tests::writer_process",
        ])
        .env("TIMEFOLD_SYNTHETIC_JOURNAL_MODE", "wal-only")
        .env("TIMEFOLD_SYNTHETIC_JOURNAL_PATH", &fx.source)
        .status()
        .unwrap();
    assert!(status.success());
    assert!(fx.source.join("db.sqlite-wal").exists());
    assert!(Storage::discover(&fx.old, &fx.local).is_err());
    evidence_only(fx);
}

fn evidence_only(fx: Fixture) {
    let before = tree(&fx.source);
    let mut session = Session::default();
    let report = fx.audit(&mut session);
    assert!(report.isolation.is_some() && report.folders.iter().all(|f| !f.complete));
    let plan = fx.prepare(&mut session, &[1]);
    assert!(session
        .execute(&fx.storage, None, &plan.token)
        .unwrap()
        .selection
        .is_none());
    let root = &plan.library.path;
    assert!(!root.join(MARKER).exists() && !root.join("db.sqlite").exists());
    assert_eq!(
        fs::read(
            root.join("objects")
                .join(hex::encode(Sha256::digest(b"same")))
        )
        .unwrap(),
        b"same"
    );
    let index: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("history-unknown.json")).unwrap()).unwrap();
    assert_eq!(index["historyIntegrity"], "unknown");
    assert_eq!(index["projects"].as_array().unwrap().len(), 1);
    assert_eq!(tree(&fx.source), before);
}

#[test]
fn settings_recovery_preserves_current_unselected_and_all_original_bytes() {
    let fx = Fixture::new();
    let current = fx.local.join("current");
    fs::create_dir(&current).unwrap();
    let (mut storage, db, _) = Storage::discover(&fx.old, &current).unwrap();
    let watch = current.join("watch");
    fs::create_dir(&watch).unwrap();
    repo::insert_folder(&db, watch.to_str().unwrap(), "current", &Default::default()).unwrap();
    // A verified, closed installation can also be selected in place.
    assert!(storage.preview_selection(&fx.source, Some(&db)).is_ok());
    let mut session = Session::default();
    let original = tree(&fx.source);
    let mut report = session
        .diagnose(&storage, Some(&db), Some(fx.source.clone()))
        .unwrap();
    let active = tree(&current);
    assert!(session
        .prepare(
            &storage,
            Some(&db),
            report.token.clone(),
            watch,
            BTreeSet::from([1])
        )
        .is_err());
    assert!(session
        .prepare(
            &storage,
            Some(&db),
            report.token.clone(),
            fx.local.clone(),
            BTreeSet::from([100])
        )
        .is_err());
    let dest = session
        .prepare(
            &storage,
            Some(&db),
            report.token.clone(),
            fx.local.clone(),
            BTreeSet::from([1]),
        )
        .unwrap();
    let selection = session
        .execute(&storage, Some(&db), &dest.token)
        .unwrap()
        .selection
        .unwrap();
    assert_eq!(selection.versions, 2);
    assert_eq!(selection.points, 1);
    assert_eq!(tree(&current), active);
    assert_eq!(tree(&fx.source), original);
    // A changed target cannot be queued, even if it is still parseable.
    existing(&dest.library.path)
        .unwrap()
        .execute_batch("UPDATE files SET note='different'")
        .unwrap();
    assert!(storage.queue_selection(selection, Some(&db)).is_err());
    assert_eq!(tree(&current), active);
    report = session
        .diagnose(&storage, Some(&db), Some(fx.source.clone()))
        .unwrap();
    let dest = session
        .prepare(
            &storage,
            Some(&db),
            report.token,
            fx.local.clone(),
            BTreeSet::from([1]),
        )
        .unwrap();
    CasStore::new(fx.source.join("cas"))
        .remove(&hex::encode(Sha256::digest(b"same")))
        .unwrap();
    assert!(session.execute(&storage, Some(&db), &dest.token).is_err());
    assert!(!dest.library.path.exists());
}

#[test]
fn missing_point_schema_salvages_only_versions_broken_core_stops() {
    let fx = Fixture::new();
    existing(&fx.source)
        .unwrap()
        .execute_batch("DROP TABLE point_objects")
        .unwrap();
    let mut session = Session::default();
    let r = fx.audit(&mut session);
    assert!(r
        .folders
        .iter()
        .all(|p| p.points.is_empty() && p.versions.len() == 2));
    evidence_only(fx);
    let fx = Fixture::new();
    existing(&fx.source)
        .unwrap()
        .execute_batch("DROP TABLE snapshots")
        .unwrap();
    let before = tree(&fx.local);
    assert!(session.diagnose(&fx.storage, None, None).is_err());
    assert_eq!(tree(&fx.local), before);
}

#[cfg(windows)]
#[test]
fn single_frame_recycled_tail_isolated_even_with_matching_frame_counts() {
    let fx = Fixture::new();
    let db = existing(&fx.source).unwrap();
    db.execute_batch("PRAGMA wal_autocheckpoint=0; PRAGMA synchronous=NORMAL")
        .unwrap();
    repo::set_setting(&db, "cycle", "0").unwrap();
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
    for n in [12, 11, 4] {
        for i in 1..=n {
            repo::set_setting(&db, "cycle", &i.to_string()).unwrap();
        }
        if n > 4 {
            db.execute_batch("PRAGMA wal_checkpoint(FULL)").unwrap();
        }
    }
    db.set_db_config(
        rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
        true,
    )
    .unwrap();
    drop(db);
    let before = tree(&fx.source);
    for _ in 0..2 {
        let err = Storage::discover(&fx.old, &fx.local)
            .err()
            .unwrap()
            .to_string();
        println!("{err}");
        assert!(err.starts_with("storageWalTailUnproven|") && err.ends_with("i=4 f=4 c=4 b=0"));
    }
    assert_eq!(before, tree(&fx.source));
    evidence_only(fx);
}

#[test]
fn moved_installation_supports_direct_selection_and_independent_recovery() {
    let fx = Fixture::new();
    let moved = fx.local.join("TimeFold-tmp");
    fs::rename(fx.local.join("TimeFold"), &moved).unwrap();
    let root = moved.join("data");
    let (storage, db, _) = Storage::discover(&fx.old, &fx.local).unwrap();
    let before = tree(&fx.local);
    let mut session = Session::default();
    assert!(Storage::read(&root).is_err());
    let mut selections = vec![];
    for chosen in [&moved, &root] {
        let Preview::Switch(plan) = session.choose(&storage, Some(&db), chosen).unwrap() else {
            panic!()
        };
        assert_eq!(plan.activation().path, root);
        selections.push(plan);
        assert_eq!(tree(&fx.local), before);
    }
    assert_eq!(selections[0], selections[1]);
    for chosen in [&moved, &root] {
        let report = session
            .diagnose(&storage, Some(&db), Some(chosen.clone()))
            .unwrap();
        assert_eq!(report.source, root);
        assert!(report.isolation.is_none());
        assert_eq!(report.folders.iter().filter(|f| f.complete).count(), 2);
        let plan = session
            .prepare(
                &storage,
                Some(&db),
                report.token.clone(),
                fx.local.clone(),
                BTreeSet::from([1, 2]),
            )
            .unwrap();
        session.cancel(&report.token);
        assert!(session.execute(&storage, Some(&db), &plan.token).is_err());
        assert_eq!(tree(&fx.local), before);
    }
    let report = session
        .diagnose(&storage, Some(&db), Some(moved.clone()))
        .unwrap();
    let plan = session
        .prepare(
            &storage,
            Some(&db),
            report.token,
            fx.local.clone(),
            BTreeSet::from([1, 2]),
        )
        .unwrap();
    let pin = receipts(&root).join("000000000000.json");
    let bytes = fs::read(&pin).unwrap();
    let mut modified = bytes.clone();
    modified.push(b' ');
    fs::write(&pin, modified).unwrap();
    let mut checked = Storage::diagnosis_context(&fx.old, &fx.local).unwrap();
    assert!(checked
        .queue_selection(*selections.pop().unwrap(), Some(&db))
        .is_err());
    assert!(session.execute(&storage, Some(&db), &plan.token).is_err());
    assert!(!plan.library.path.exists());
    fs::write(&pin, b"{}").unwrap();
    assert!(session
        .diagnose(&storage, Some(&db), Some(root.clone()))
        .is_err());
    fs::write(&pin, bytes).unwrap();
    #[cfg(windows)]
    {
        let held = fs::File::open(root.join("db.sqlite")).unwrap();
        let err = session
            .diagnose(&storage, Some(&db), Some(moved.clone()))
            .err()
            .unwrap();
        assert_eq!(selection_error(err).to_string(), "storageLocked");
        drop(held);
        let shm = root.join("db.sqlite-shm");
        write_new(&shm, &[0; 32768]).unwrap();
        let report = session
            .diagnose(&storage, Some(&db), Some(moved.clone()))
            .unwrap();
        assert_eq!(report.isolation.as_deref(), Some("storageWalMissing"));
        assert!(report.folders.iter().all(|f| !f.complete));
        let output = tempfile::tempdir().unwrap();
        let plan = session
            .prepare(
                &storage,
                Some(&db),
                report.token,
                paths::directory(output.path()).unwrap(),
                BTreeSet::from([1]),
            )
            .unwrap();
        let result = session.execute(&storage, Some(&db), &plan.token).unwrap();
        assert!(result.selection.is_none() && !plan.library.path.join(MARKER).exists());
        assert_eq!(fs::read(&shm).unwrap(), vec![0; 32768]);
        fs::remove_file(shm).unwrap();
    }
    assert_eq!(tree(&fx.local), before);
    let report = session
        .diagnose(&storage, Some(&db), Some(moved.clone()))
        .unwrap();
    let plan = session
        .prepare(
            &storage,
            Some(&db),
            report.token,
            fx.local.clone(),
            BTreeSet::from([1, 2]),
        )
        .unwrap();
    let chosen = session
        .execute(&storage, Some(&db), &plan.token)
        .unwrap()
        .selection
        .unwrap();
    assert_eq!((chosen.versions, chosen.points, chosen.watching), (4, 2, 0));
    assert_ne!(chosen.target.path, root);
    let after = tree(&fx.local);
    for (p, value) in before {
        assert_eq!(after[&p], value);
    }
}

#[test]
fn diagnostic_parent_does_not_skip_incomplete_root_or_accept_database_alone() {
    let fx = Fixture::new();
    let parent = fx.source.parent().unwrap().to_owned();
    let fake = parent.join("db.sqlite");
    fs::write(&fake, b"partial").unwrap();
    assert_eq!(diagnostic_root(&parent).unwrap(), parent);
    let current = fx.local.join("current");
    fs::create_dir(&current).unwrap();
    let (s, c, _) = Storage::discover(&fx.old, &current).unwrap();
    let mut session = Session::default();
    assert!(session.diagnose(&s, Some(&c), Some(parent)).is_err());
    let lone = fx.local.join("single");
    fs::create_dir(&lone).unwrap();
    fs::copy(fx.source.join("db.sqlite"), lone.join("db.sqlite")).unwrap();
    assert!(s.preview_selection(&lone, Some(&c)).is_err());
    assert!(session.diagnose(&s, Some(&c), Some(lone)).is_err());
}

#[cfg(windows)]
fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &dest);
        } else {
            fs::copy(entry.path(), dest).unwrap();
        }
    }
}

#[cfg(windows)]
#[tokio::test]
async fn offline_copy_can_switch_without_the_old_drive_or_live_files() {
    use crate::{
        commands::{folders::toggle_folder_pause, rewind::preview_diff},
        AppState,
    };
    use tauri::Manager;
    use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;

    let mask = unsafe { GetLogicalDrives() };
    assert_ne!(mask, 0);
    let Some(letter) = (b'D'..=b'Z').rev().find(|c| mask & (1 << (c - b'A')) == 0) else {
        return;
    };
    let missing = format!(r"{}:\offline\project1", letter as char);
    assert!(!paths::watch_drive_available(Path::new(&missing)).unwrap());
    assert!(paths::watch_drive_available(Path::new(r"\\offline.invalid\share\project")).is_err());
    let fx = Fixture::new();
    let db = existing(&fx.source).unwrap();
    db.execute("UPDATE folders SET path=? WHERE id=1", [&missing])
        .unwrap();
    db.execute_batch("UPDATE app_settings SET value=json_set(value, '$.status', 'complete', '$.total', 2) WHERE key='file_scan.v1.3'").unwrap();
    drop(db);
    let offline = fx.local.join("offline");
    fs::rename(fx.local.join("TimeFold"), &offline).unwrap();
    let original = tree(&offline);
    let expected = (1..=3)
        .map(|id| {
            let path = fx.local.join(format!("project{id}"));
            let saved = tree(&path);
            fs::rename(&path, fx.local.join(format!("saved{id}"))).unwrap();
            saved
        })
        .collect::<Vec<_>>();
    // Project 2 is absent. Project 3 has an unrelated local namesake.
    let other = fx.local.join("project3");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("文.txt"), "unrelated local bytes").unwrap();
    let unrelated = tree(&other);
    for pick_parent in [true, false] {
        let pc = fx.local.join(format!("machine-b-{pick_parent}"));
        let legacy = pc.join("legacy");
        let incoming = pc.join("incoming");
        copy_tree(&offline, &incoming);
        let chosen = if pick_parent {
            incoming.clone()
        } else {
            incoming.join("data")
        };
        let (mut current, db, _) = Storage::discover(&legacy, &pc).unwrap();
        let before = tree(&pc.join("TimeFold"));
        let mut session = Session::default();
        let Preview::Switch(direct) = session.choose(&current, Some(&db), &chosen).unwrap() else {
            panic!()
        };
        assert_eq!(direct.activation().path, incoming.join("data"));
        let report = session.diagnose(&current, Some(&db), Some(chosen)).unwrap();
        assert!(report.isolation.is_none());
        assert_eq!(report.folders.iter().filter(|f| f.complete).count(), 3);
        let plan = session
            .prepare(
                &current,
                Some(&db),
                report.token,
                pc.clone(),
                BTreeSet::from([1, 2, 3]),
            )
            .unwrap();
        let selection = session
            .execute(&current, Some(&db), &plan.token)
            .unwrap()
            .selection
            .unwrap();
        assert_eq!(
            (selection.versions, selection.points, selection.watching),
            (6, 3, 0)
        );
        assert_ne!(selection.target.id, fx.storage.record.active.id);
        assert_eq!(tree(&pc.join("TimeFold")), before);
        assert_eq!(tree(&incoming), original);
        current.queue_selection(selection, Some(&db)).unwrap();
        drop(db);
        for boot in 1..=2 {
            let (s, c, notice) = Storage::discover(&legacy, &pc).unwrap();
            assert_eq!(s.record.active, plan.library);
            let app = mock_builder().build(mock_context(noop_assets())).unwrap();
            crate::storage::commands::start_monitoring(app.handle(), s, c, notice.as_ref())
                .unwrap();
            let state = app.state::<AppState>();
            assert!(
                toggle_folder_pause(1, false, app.handle().clone(), app.state())
                    .await
                    .is_err()
            );
            for id in 1..=3 {
                let output = pc.join(format!("point-{boot}-{id}"));
                fs::create_dir(&output).unwrap();
                let mut expected = expected[id as usize - 1].clone();
                let version;
                {
                    let db = state.db.lock().unwrap();
                    let f = repo::get_folder(&db, id).unwrap().unwrap();
                    assert_eq!((f.active, f.paused), (id != 2, id != 2));
                    let files = repo::list_files(&db, id, true).unwrap();
                    assert_eq!(files.len(), 2);
                    for file in &files {
                        assert_eq!(file.note.as_deref(), Some("file note"));
                        let snapshots = repo::list_snapshots(&db, file.id).unwrap();
                        assert_eq!(snapshots[0].note.as_deref(), Some("version note"));
                    }
                    version = repo::list_snapshots(
                        &db,
                        files.iter().find(|f| f.rel_path == "文.txt").unwrap().id,
                    )
                    .unwrap()[0]
                        .id;
                    let timeline =
                        serde_json::to_value(folder::timeline(&db, &state.cas, id).unwrap())
                            .unwrap();
                    assert_eq!(timeline["points"][0]["note"], "point note");
                    let mut req = folder::Request {
                        folder_id: id,
                        point_id: id,
                        destination: Some(output.display().to_string()),
                    };
                    let p = folder::preview(&db, &state.cas, &req).unwrap();
                    assert!(p.current_unavailable);
                    folder::restore(&db, &state.cas, &req, &p.token, false).unwrap();
                    assert_eq!(tree(&output), expected);
                    if id == 1 {
                        req.destination = None;
                        assert!(folder::preview(&db, &state.cas, &req).is_err());
                    }
                }
                let diff = preview_diff(version, true, app.state()).unwrap();
                assert!(!serde_json::to_string(&diff).unwrap().contains("unrelated"));
                let files = pc.join(format!("versions-{boot}-{id}"));
                fs::create_dir(&files).unwrap();
                let args=serde_json::from_value(serde_json::json!({"folderId":id,"mode":"export","destination":files,"selectedPaths":["sub/shared.bin","文.txt"],"snapshotPoint":{"kind":"latest"}})).unwrap();
                let result = run_bulk_recover(args, app.handle(), &state.db, &state.cas).unwrap();
                assert_eq!(result.succeeded, 2);
                expected.remove(Path::new("sub/empty"));
                assert_eq!(tree(&files), expected);
            }
            crate::storage::commands::close_on_exit(app.handle()).unwrap();
            assert_eq!(tree(&other), unrelated);
            assert_eq!(tree(&incoming), original);
            assert_eq!(tree(&offline), original);
            assert!(!fx.source.exists());
            println!("parent={pick_parent} boot={boot}: 6 version exports, 3 points, notes and empty directories verified, unrelated files and both originals unchanged");
        }
    }
}

#[cfg(windows)]
fn leave_log(db: Connection, kind: &str) {
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; PRAGMA synchronous=NORMAL",
    )
    .unwrap();
    if kind == "uncertain" {
        repo::set_setting(&db, "cycle", "0").unwrap();
        db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
        for n in [32, 31, 30, 4] {
            for i in 1..=n {
                repo::set_setting(&db, "cycle", &i.to_string()).unwrap();
            }
            if n > 4 {
                db.execute_batch("PRAGMA wal_checkpoint(FULL)").unwrap();
            }
        }
    } else {
        db.execute_batch("UPDATE snapshots SET note='newest'")
            .unwrap();
        if kind == "empty" {
            db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
        }
    }
    db.set_db_config(
        rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
        true,
    )
    .unwrap();
}

#[cfg(windows)]
#[test]
fn direct_selection_matrix() {
    for default in [true, false] {
        for kind in ["closed", "empty", "committed", "uncertain", "held"] {
            let fx = Fixture::new();
            let root = if default {
                fx.source.clone()
            } else {
                let custom = fx.local.join("independent");
                fs::create_dir(&custom).unwrap();
                for name in ["db.sqlite", "cas"] {
                    fs::rename(fx.source.join(name), custom.join(name)).unwrap();
                }
                custom
            };
            let pc = fx.local.join("new");
            let (mut current, db, _) = Storage::discover(&fx.old, &pc).unwrap();
            let held = (kind == "held").then(|| fs::File::open(root.join("db.sqlite")).unwrap());
            if !matches!(kind, "closed" | "held") {
                leave_log(existing(&root).unwrap(), kind);
            }
            let before = tree(&root);
            let mut session = Session::default();
            let result = session.choose(&current, Some(&db), &root);
            assert_eq!(tree(&root), before);
            println!("default={default} input={kind}");
            if held.is_some() {
                assert_eq!(result.err().unwrap().to_string(), "storageLocked");
                continue;
            }
            if kind == "uncertain" {
                let Preview::Recover(r) = result.unwrap() else {
                    panic!()
                };
                assert!(r.isolation.unwrap().starts_with("storageWalTailUnproven"));
                assert!(r.folders.iter().all(|f| !f.complete));
                continue;
            }
            let Preview::Switch(plan) = result.unwrap() else {
                panic!()
            };
            let target = plan.activation().clone();
            assert_eq!(target.path == root, kind == "closed");
            if kind != "closed" {
                assert_eq!(target.path.parent(), root.parent());
                assert!(plan.wal.as_ref().unwrap().bytes > 0);
            }
            assert_eq!((plan.versions, plan.points, plan.notes), (6, 3, 15));
            current.queue_selection(*plan, Some(&db)).unwrap();
            drop(db);
            for _ in 0..2 {
                let (s, c, _) = Storage::discover(&fx.old, &pc).unwrap();
                assert_eq!(s.record.active, target);
                let cas = CasStore::managed(target.clone());
                let note = if kind == "closed" {
                    "version note"
                } else {
                    "newest"
                };
                assert_eq!(
                    c.query_row("SELECT COUNT(*) FROM snapshots WHERE note=?", [note], |r| r
                        .get::<_, usize>(0))
                        .unwrap(),
                    6
                );
                for id in 1..=3 {
                    let f = repo::get_folder(&c, id).unwrap().unwrap();
                    assert_eq!((f.active, f.paused), (id != 2, id != 2));
                    let timeline =
                        serde_json::to_value(folder::timeline(&c, &cas, id).unwrap()).unwrap();
                    assert_eq!(timeline["points"][0]["note"], "point note");
                }
            }
            if kind != "closed" {
                assert_eq!(tree(&root), before);
            }
        }
    }
}

#[cfg(windows)]
#[test]
fn direct_legacy_history_from_settings_and_failed_startup() {
    for interrupted in [true, false] {
        for parent in [true, false] {
            let tmp = tempfile::tempdir().unwrap();
            let local = paths::directory(tmp.path()).unwrap();
            let legacy = local.join("other");
            let project = local.join("namesake");
            fs::create_dir_all(project.join("sub/empty")).unwrap();
            let (s, db, _) = Storage::discover(&legacy, &local).unwrap();
            let cas = CasStore::managed(s.record.active.clone());
            let f = repo::insert_folder(
                &db,
                project.to_str().unwrap(),
                "project",
                &Default::default(),
            )
            .unwrap();
            for i in 0..57 {
                let rel = format!("sub/{i}.txt");
                let bytes = format!("fixture version {i}");
                fs::write(project.join(&rel), bytes.as_bytes()).unwrap();
                let h = cas
                    .put_with_compression(bytes.as_bytes(), i % 2 == 0)
                    .unwrap();
                let file = repo::upsert_file(&db, f.id, &rel, false, Some(&h), 0).unwrap();
                repo::increment_cas_ref(&db, &h, bytes.len() as i64).unwrap();
                repo::insert_snapshot(&db, file.id, &h, bytes.len() as i64, 0, "manual").unwrap();
            }
            folder::capture_manual(&db, &cas, f.id, Some("demo"))
                .unwrap()
                .unwrap();
            assert!(!crate::watcher::scan::is_complete(&db, &f).unwrap());
            drop(db);
            let expected = tree(&project);
            fs::rename(&project, local.join("saved")).unwrap();
            fs::create_dir(&project).unwrap();
            fs::write(project.join("other"), "unrelated").unwrap();
            let unrelated = tree(&project);
            let source = local.join("renamed");
            fs::rename(local.join("TimeFold"), &source).unwrap();
            let root = source.join("data");
            let frozen = tree(&source);
            let (mut current, db, _) = Storage::discover(&legacy, &local).unwrap();
            let active = if interrupted {
                leave_log(db, "uncertain");
                assert!(Storage::discover(&legacy, &local)
                    .err()
                    .unwrap()
                    .to_string()
                    .starts_with("storageWalTailUnproven"));
                current = Storage::diagnosis_context(&legacy, &local).unwrap();
                None
            } else {
                Some(db)
            };
            let mut session = Session::default();
            let chosen = if parent { &source } else { &root };
            if interrupted {
                let Preview::Recover(r) = session
                    .choose(&current, None, &current.record.active.path)
                    .unwrap()
                else {
                    panic!()
                };
                assert!(r.isolation.unwrap().starts_with("storageWalTailUnproven"));
                session.cancel(&r.token);
            }
            let before = tree(&current.record.active.path);
            let Preview::Switch(plan) = session.choose(&current, active.as_ref(), chosen).unwrap()
            else {
                panic!()
            };
            assert_eq!(plan.activation().path, root);
            assert_eq!(plan.activation().id, s.record.active.id);
            assert_eq!((plan.versions, plan.points), (57, 1));
            assert_eq!(tree(&source), frozen);
            assert_eq!(tree(&current.record.active.path), before);
            current.queue_selection(*plan, active.as_ref()).unwrap();
            drop(active);
            for boot in 1..=2 {
                let (new, c, notice) = Storage::discover(&legacy, &local).unwrap();
                assert_eq!(new.record.active.path, root);
                assert_eq!(new.record.active.id, s.record.active.id);
                assert!(notice.as_ref().is_none_or(|n| n.error.is_none()));
                assert!(repo::get_folder(&c, f.id).unwrap().unwrap().paused);
                let cas = CasStore::managed(new.record.active.clone());
                let out = local.join(format!("export{boot}"));
                fs::create_dir(&out).unwrap();
                let req = folder::Request {
                    folder_id: f.id,
                    point_id: 1,
                    destination: Some(out.display().to_string()),
                };
                let p = folder::preview(&c, &cas, &req).unwrap();
                folder::restore(&c, &cas, &req, &p.token, false).unwrap();
                assert_eq!(tree(&out), expected);
                assert_eq!(tree(&project), unrelated);
                println!("blocked={interrupted} parent={parent} boot={boot} original path and id, paused, 57 files and empty directory verified");
            }
            let after = tree(&source);
            for (p, v) in frozen {
                if !p.ends_with("db.sqlite") {
                    assert_eq!(after[&p], v);
                }
            }
            if interrupted {
                for (p, v) in before {
                    assert_eq!(tree(&current.record.active.path)[&p], v);
                }
            }
        }
    }
}

#[test]
fn direct_selection_routes_damage_and_rejects_isolated_output() {
    let fx = Fixture::new();
    let (storage, db, _) = Storage::discover(&fx.old, &fx.local.join("current")).unwrap();
    let mut session = Session::default();
    let broken = hex::encode(Sha256::digest(b"folder 3"));
    CasStore::new(fx.source.join("cas"))
        .remove(&broken)
        .unwrap();
    let before = tree(&fx.source);
    for ids in [vec![], vec![1, 2], vec![3], vec![1, 2, 3]] {
        let Preview::Recover(r) = session.choose(&storage, Some(&db), &fx.source).unwrap() else {
            panic!()
        };
        assert!(r.isolation.is_none());
        assert_eq!(r.folders.iter().filter(|f| f.complete).count(), 2);
        if ids.is_empty() {
            session.cancel(&r.token);
            continue;
        }
        let plan = session
            .prepare(
                &storage,
                Some(&db),
                r.token,
                fx.local.clone(),
                ids.iter().copied().collect(),
            )
            .unwrap();
        let selection = session
            .execute(&storage, Some(&db), &plan.token)
            .unwrap()
            .selection
            .unwrap();
        assert_eq!(
            selection.versions,
            ids.iter()
                .map(|&id| if id == 3 { 1 } else { 2 })
                .sum::<i64>()
        );
        let clone = existing(&plan.library.path).unwrap();
        assert_eq!(
            clone
                .query_row("SELECT count(*) FROM folders", [], |row| row
                    .get::<_, usize>(0))
                .unwrap(),
            ids.len()
        );
        assert_eq!(tree(&fx.source), before);
    }
    let evidence = fx.local.join("out/TimeFold-evidence-example");
    fs::create_dir_all(evidence.join("objects")).unwrap();
    fs::write(evidence.join("history-unknown.json"), "{}").unwrap();
    for path in [&*evidence, evidence.parent().unwrap()] {
        assert_eq!(
            session
                .choose(&storage, Some(&db), path)
                .err()
                .unwrap()
                .to_string(),
            "storageEvidenceOnly"
        );
    }
}

#[test]
fn direct_controller_change_blocks_before_activation_and_on_later_boot() {
    for published in [true, false] {
        let fx = Fixture::new();
        let pc = fx.local.join("machine-b");
        let (mut current, db, _) = Storage::discover(&fx.old, &pc).unwrap();
        let mut session = Session::default();
        let choice = choice_dir(&fx.source);
        fs::create_dir(&choice).unwrap();
        assert_eq!(
            session
                .choose(&current, Some(&db), &fx.source)
                .err()
                .unwrap()
                .to_string(),
            "storageForeignControl"
        );
        fs::remove_dir(&choice).unwrap();
        let Preview::Switch(plan) = session.choose(&current, Some(&db), &fx.source).unwrap() else {
            panic!()
        };
        current.queue_selection(*plan, Some(&db)).unwrap();
        drop(db);
        if published {
            drop(Storage::discover(&fx.old, &pc).unwrap());
        }
        let pin = receipts(&fx.source).join("000000000000.json");
        let mut bytes = fs::read(&pin).unwrap();
        bytes.push(b' ');
        fs::write(&pin, bytes).unwrap();
        let before = tree(&fx.source);
        if published {
            assert!(Storage::discover(&fx.old, &pc).is_err());
        } else {
            let (s, _, n) = Storage::discover(&fx.old, &pc).unwrap();
            assert!(n.unwrap().error.is_some());
            assert_eq!(s.record.active, current.record.active);
        }
        assert_eq!(tree(&fx.source), before);
    }
}

#[test]
fn direct_reconnect_after_second_offline_rename() {
    let fx = Fixture::new();
    let pc = fx.local.join("machine-b");
    let (mut current, db, _) = Storage::discover(&fx.old, &pc).unwrap();
    let mut session = Session::default();
    let Preview::Switch(plan) = session.choose(&current, Some(&db), &fx.source).unwrap() else {
        panic!()
    };
    current.queue_selection(*plan, Some(&db)).unwrap();
    drop(db);
    drop(Storage::discover(&fx.old, &pc).unwrap());
    let renamed = fx.local.join("elsewhere");
    fs::rename(fx.local.join("TimeFold"), &renamed).unwrap();
    assert!(Storage::discover(&fx.old, &pc).is_err());
    let mut failed = Storage::diagnosis_context(&fx.old, &pc).unwrap();
    let Preview::Switch(plan) = session.choose(&failed, None, &renamed).unwrap() else {
        panic!()
    };
    failed.queue_selection(*plan, None).unwrap();
    for _ in 0..2 {
        let (s, _, _) = Storage::discover(&fx.old, &pc).unwrap();
        assert_eq!(s.record.active.path, renamed.join("data"));
        assert_eq!(s.record.active.id, fx.storage.record.active.id);
    }
}

#[cfg(windows)]
#[test]
fn scratch_lifecycle() {
    const STAGE: &str = "TIMEFOLD_WAL_TEST_STAGE";
    if let Ok(stage) = std::env::var(STAGE) {
        let temp = std::env::temp_dir();
        assert_eq!(temp.file_name().unwrap(), "wal-test-temp");
        let fixture = temp.parent().unwrap();
        assert_eq!(
            fs::read(fixture.join("fixture")).unwrap(),
            b"local WAL test"
        );
        let local = fixture.join("local");
        let legacy = local.join("other");
        let source = local.join("renamed");
        let root = source.join("data");
        let check = |action: &str| {
            let remaining = tree(&temp);
            println!("{stage} {action} entries={}", remaining.len());
            assert!(remaining.is_empty());
        };
        match stage.as_str() {
            "setup" => {
                let project = local.join("namesake");
                fs::create_dir_all(project.join("sub/empty")).unwrap();
                let seed = fixture.join("seed");
                let (s, db, _) = Storage::discover(&legacy, &seed).unwrap();
                let cas = CasStore::managed(s.record.active.clone());
                let f = repo::insert_folder(
                    &db,
                    project.to_str().unwrap(),
                    "project",
                    &Default::default(),
                )
                .unwrap();
                for i in 0..57 {
                    let rel = format!("sub/{i}.txt");
                    let bytes = format!("fixture version {i}");
                    fs::write(project.join(&rel), bytes.as_bytes()).unwrap();
                    let h = cas
                        .put_with_compression(bytes.as_bytes(), i % 2 == 0)
                        .unwrap();
                    let file = repo::upsert_file(&db, f.id, &rel, false, Some(&h), 0).unwrap();
                    repo::increment_cas_ref(&db, &h, bytes.len() as i64).unwrap();
                    repo::insert_snapshot(&db, file.id, &h, bytes.len() as i64, 0, "manual")
                        .unwrap();
                }
                folder::capture_manual(&db, &cas, f.id, Some("demo"))
                    .unwrap()
                    .unwrap();
                assert!(!crate::watcher::scan::is_complete(&db, &f).unwrap());
                drop(db);

                drop(cas);
                drop(s);
                // Keep fixture setup independent of Windows directory rename
                // sharing. A copied, closed installation has the same stale path.
                copy_tree(&seed.join("TimeFold"), &source);
                assert_eq!(tree(&seed.join("TimeFold")), tree(&source));

                let (_, db, _) = Storage::discover(&legacy, &local).unwrap();
                repo::insert_folder(
                    &db,
                    project.to_str().unwrap(),
                    "current",
                    &Default::default(),
                )
                .unwrap();
                db.execute_batch("PRAGMA journal_mode=WAL;PRAGMA wal_autocheckpoint=0;PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
                let wal = local.join("TimeFold/data/db.sqlite-wal");
                repo::set_setting(&db, "example", "earlier").unwrap();
                let length = wal.metadata().unwrap().len();
                repo::set_setting(&db, "example", "latest").unwrap();
                assert!(wal.metadata().unwrap().len() > length);
                db.set_db_config(
                    rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
                    true,
                )
                .unwrap();
                drop(db);
                fs::OpenOptions::new()
                    .write(true)
                    .open(&wal)
                    .unwrap()
                    .set_len(length)
                    .unwrap();
                fs::remove_file(local.join("TimeFold/data/db.sqlite-shm")).unwrap();
            }
            "repeat" => {
                let mut session = Session::default();
                let s = Storage::diagnosis_context(&legacy, &local).unwrap();
                for _ in 0..5 {
                    let Preview::Recover(report) =
                        session.choose(&s, None, &s.record.active.path).unwrap()
                    else {
                        panic!()
                    };
                    assert!(report
                        .isolation
                        .as_ref()
                        .unwrap()
                        .starts_with("storageWalIndexAbsent|"));
                    check("evidence");
                    session.cancel(&report.token);
                    check("cancel");
                    let Preview::Switch(_) = session.choose(&s, None, &source).unwrap() else {
                        panic!()
                    };
                    check("healthy");
                }
            }
            "failure" => {
                let s = Storage::diagnosis_context(&legacy, &local).unwrap();
                let invalid = fixture.join("malformed");
                fs::create_dir(&invalid).unwrap();
                fs::write(invalid.join("db.sqlite"), [0x5a; 4096]).unwrap();
                fs::write(invalid.join("db.sqlite-wal"), [0x5a; 64]).unwrap();
                let before = tree(&invalid);
                for _ in 0..3 {
                    assert!(snapshot::evidence(&s, &invalid).is_err());
                    assert!(snapshot::reader(&s, &invalid, true).is_err());
                    check("malformed input");
                }
                assert_eq!(before, tree(&invalid));
            }
            "cancel" | "confirm" => {
                let err = Storage::discover(&legacy, &local)
                    .err()
                    .unwrap()
                    .to_string();
                assert!(err.starts_with("storageWalIndexAbsent|"), "{err}");
                println!("{err}");
                check("failed startup");
                let mut s = Storage::diagnosis_context(&legacy, &local).unwrap();
                let mut session = Session::default();
                let Preview::Switch(plan) = session.choose(&s, None, &source).unwrap() else {
                    panic!()
                };
                assert_eq!(plan.versions, 57);
                check("selection");
                if stage == "confirm" {
                    s.queue_selection(*plan, None).unwrap();
                    check("queue");
                }
            }
            "activate" | "reopen" => {
                let (s, db, _) = Storage::discover(&legacy, &local).unwrap();
                assert_eq!(s.record.active.path, root);
                assert!(repo::get_folder(&db, 1).unwrap().unwrap().paused);
                assert_eq!(repo::list_files(&db, 1, false).unwrap().len(), 57);
                check("open");
                drop(db);
            }
            _ => panic!(),
        }
        check("close");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = paths::directory(tmp.path()).unwrap();
    let temp = dir.join("wal-test-temp");
    fs::create_dir(&temp).unwrap();
    fs::write(dir.join("fixture"), b"local WAL test").unwrap();
    let current = dir.join("local/TimeFold/data");
    let target = dir.join("local/renamed");
    let mut before: Option<(BTreeMap<PathBuf, String>, BTreeMap<PathBuf, String>)> = None;
    for stage in [
        "setup", "cancel", "repeat", "failure", "confirm", "activate", "reopen",
    ] {
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "storage::select::recover::tests::scratch_lifecycle",
                "--nocapture",
            ])
            .env("TEMP", &temp)
            .env("TMP", &temp)
            .env(STAGE, stage)
            .status()
            .unwrap();
        assert!(run.success());
        println!("{stage} after exit entries={}", tree(&temp).len());
        assert!(tree(&temp).is_empty());
        let source = tree(&current);
        if let Some((old, saved)) = &before {
            for (p, v) in old {
                assert_eq!(source.get(p), Some(v));
            }
            if matches!(stage, "cancel" | "confirm") {
                assert_eq!(saved, &tree(&target));
            }
        } else {
            before = Some((source, tree(&target)));
        }
        assert_eq!(fs::read(dir.join("fixture")).unwrap(), b"local WAL test");
    }
}

#[cfg(test)]
mod whole_library {
    use super::*;
    use crate::storage::{commands, trash};
    use tauri::Manager;

    fn start(local: &Path) -> (Storage, Connection) {
        let (s, c, n) = Storage::launch_library(&local.join("previous"), local).unwrap();
        if let Some(n) = n {
            assert!(n.error.is_none(), "{:?}", n.error);
        }
        (s, c)
    }

    fn switch(local: &Path, chosen: &Path) -> (Storage, Connection) {
        let (mut s, c) = start(local);
        let before = tree(chosen);
        for _ in 0..2 {
            let Preview::Switch(p) = Session::default().choose(&s, Some(&c), chosen).unwrap()
            else {
                panic!("expected switch")
            };
            assert_eq!(before, tree(chosen));
            if s.record.phase == Phase::Ready {
                assert!(s.preview_selection(&p.target.path, Some(&c)).is_ok());
            }
        }
        let Preview::Switch(p) = Session::default().choose(&s, Some(&c), chosen).unwrap() else {
            panic!("expected switch")
        };
        s.queue_selection(*p, Some(&c)).unwrap();
        drop(c);
        let (s, c) = start(local);
        assert!(repo::list_folders(&c)
            .unwrap()
            .iter()
            .all(|f| f.active == f.paused));
        (s, c)
    }

    fn duplicate(src: &Path, dst: &Path) {
        fs::create_dir_all(dst).unwrap();
        for entry in fs::read_dir(src).unwrap() {
            let entry = entry.unwrap();
            let target = dst.join(entry.file_name());
            if entry.path().is_dir() {
                duplicate(&entry.path(), &target)
            } else {
                fs::copy(entry.path(), target).unwrap();
            }
        }
    }

    #[test]
    fn switch_remove_default_migrate_relocate_export_and_trash() {
        let fx = Fixture::setup(true);
        let other = tempfile::tempdir().unwrap();
        let local = paths::directory(other.path()).unwrap();
        let (s, c) = switch(&local, fx.source.parent().unwrap());
        assert_eq!(s.record.active.path, fx.source);
        drop(c);
        fs::rename(local.join("TimeFold"), local.join("offline")).unwrap();
        let offline = tree(&local.join("offline"));
        for _ in 0..2 {
            assert_eq!(start(&local).0.record.active.path, fx.source)
        }
        let (mut s, c) = start(&local);
        let moved = local.join("moved");
        fs::create_dir(&moved).unwrap();
        let plan = s.plan(&c, Some(moved.clone())).unwrap();
        s.queue(&c, plan).unwrap();
        drop(c);
        assert_eq!(start(&local).0.record.active.path, moved);
        fs::rename(&fx.source, fx.local.join("offline")).unwrap();
        for _ in 0..2 {
            assert_eq!(start(&local).0.record.active.path, moved);
        }
        assert_eq!(offline, tree(&local.join("offline")));
        let copy = fx.local.join("another-machine");
        duplicate(&moved, &copy);
        let remote = tempfile::tempdir().unwrap();
        let b = paths::directory(remote.path()).unwrap();
        drop(switch(&b, &copy));
        fs::rename(b.join("TimeFold"), b.join("offline")).unwrap();
        let (s, c) = start(&b);
        assert_eq!(s.record.active.path, copy);
        let cas = CasStore::managed(s.record.active.clone());
        let out = b.join("export");
        fs::create_dir(&out).unwrap();
        let req = folder::Request {
            folder_id: 1,
            point_id: 1,
            destination: Some(out.to_str().unwrap().into()),
        };
        let preview = folder::preview(&c, &cas, &req).unwrap();
        folder::restore(&c, &cas, &req, &preview.token, false).unwrap();
        assert_eq!(tree(&out), tree(&fx.local.join("project1")));
        let id = repo::insert_folder(
            &c,
            b.join("empty").to_str().unwrap(),
            "zero",
            &Default::default(),
        )
        .unwrap()
        .id;
        repo::stop_watching(&c, id).unwrap();
        let app = mock_builder().build(mock_context(noop_assets())).unwrap();
        commands::start_monitoring(app.handle(), s, c, None).unwrap();
        for id in [id, 2] {
            let plan =
                tauri::async_runtime::block_on(trash::preview_trash(id, app.state(), app.state()))
                    .unwrap();
            assert!(!tauri::async_runtime::block_on(trash::delete_trash(
                plan,
                app.state(),
                app.state()
            ))
            .unwrap());
        }
        let state = app.state::<crate::AppState>();
        let db = state.db.lock().unwrap();
        transfer::verify_existing(&db, &copy).unwrap();
        assert_eq!(repo::list_folders(&db).unwrap().len(), 2);
        assert!(!b.join("TimeFold").exists());
    }

    #[test]
    fn return_to_default_preserves_both_and_fails_closed_on_missing_location() {
        for absent in [false, true] {
            let fx = Fixture::setup(true);
            let dir = tempfile::tempdir().unwrap();
            let local = paths::directory(dir.path()).unwrap();
            let (mut s, c) = switch(&local, &fx.source);
            let original = local.join("TimeFold");
            if absent {
                fs::rename(&original, local.join("offline")).unwrap();
            }
            let plan = s.plan(&c, None).unwrap();
            let target = plan.target.clone();
            assert_eq!(target == original.join("data"), absent);
            s.queue(&c, plan).unwrap();
            drop(c);
            let (s, c) = start(&local);
            assert!(s.at_default());
            assert_eq!(s.record.active.path, target);
            drop(c);
            fs::rename(&target, local.join("disconnected")).unwrap();
            assert!(
                matches!(Storage::launch_library(&fx.old,&local),Err(AppError::Other(e)) if e=="storageLocationLost")
            );
            assert!(!target.exists());
            let mut lost = Storage::library_context(&fx.old, &local).unwrap();
            let p = lost.preview_selection(&fx.source, None).unwrap();
            lost.queue_selection(p, None).unwrap();
            assert_eq!(start(&local).0.record.active.path, fx.source);
        }
    }

    #[test]
    fn legacy_upgrades_active_only_and_keeps_originals() {
        for custom in [false, true] {
            let fx = Fixture::new();
            if custom {
                let (mut s, c, _) = Storage::discover(&fx.old, &fx.local).unwrap();
                let dst = fx.local.join("custom");
                fs::create_dir(&dst).unwrap();
                let plan = s.plan(&c, Some(dst)).unwrap();
                s.queue(&c, plan).unwrap();
                drop(c);
                drop(Storage::discover(&fx.old, &fx.local).unwrap());
            }
            let records = tree(&fx.source.join(LOG));
            let (s, c) = start(&fx.local);
            let root = s.record.active.path.clone();
            assert_eq!(custom, root != fx.source);
            assert!(root.join(".storage-v2/before-upgrade/db.sqlite").is_file());
            assert_eq!(records, tree(&fx.source.join(LOG)));
            assert_eq!(repo::list_folders(&c).unwrap().len(), 3);
            drop(c);
            if custom {
                fs::rename(&fx.source, fx.local.join("offline")).unwrap();
            }
            assert_eq!(start(&fx.local).0.record.active.path, root);
        }
    }

    #[test]
    fn legacy_recovery_builds_a_standalone_library_and_keeps_old_controls() {
        let mut fx = Fixture::new();
        fx.storage = Storage::library_context(&fx.old, &fx.local).unwrap();
        let before = tree(&fx.source);
        let mut session = Session::default();
        let dest = fx.prepare(&mut session, &[1, 2]);
        let selection = session
            .execute(&fx.storage, None, &dest.token)
            .unwrap()
            .selection
            .unwrap();
        fx.storage.queue_selection(selection, None).unwrap();
        assert_eq!(before, tree(&fx.source));
        fs::rename(fx.local.join("TimeFold"), fx.local.join("offline")).unwrap();
        let (s, c) = start(&fx.local);
        assert_eq!(s.record.active.path, dest.library.path);
        assert_eq!(repo::list_folders(&c).unwrap().len(), 2);
    }

    #[test]
    fn lost_preference_does_not_activate_a_retained_default() {
        let a = Fixture::setup(true);
        let b = Fixture::setup(true);
        drop(switch(&a.local, &b.source));
        let p = a.local.join("TimeFold-last-library.json");
        fs::rename(&p, a.local.join("lost")).unwrap();
        let before = tree(&a.source);
        let Err(e) = Storage::launch_library(&a.old, &a.local) else {
            panic!("fallback")
        };
        assert_eq!(e.to_string(), "storageLocationLost");
        let mut s = Storage::library_context(&a.old, &a.local).unwrap();
        let plan = s.preview_selection(&b.source, None).unwrap();
        s.queue_selection(plan, None).unwrap();
        assert_eq!(start(&a.local).0.record.active.path, b.source);
        assert_eq!(before, tree(&a.source));
        assert_eq!(
            serde_json::from_slice::<PathBuf>(&fs::read(p).unwrap()).unwrap(),
            b.source
        );
    }

    #[test]
    fn stolen_target_and_substituted_receipt_do_not_switch() {
        let fx = Fixture::setup(true);
        let (mut s, c) = start(&fx.local);
        let target = fx.local.join("target");
        fs::create_dir(&target).unwrap();
        let p = s.plan(&c, Some(target.clone())).unwrap();
        s.queue(&c, p).unwrap();
        drop(c);
        fs::write(target.join("sentinel"), b"preserve").unwrap();
        let before = tree(&target);
        let (s, c, n) = Storage::launch_library(&fx.old, &fx.local).unwrap();
        assert!(n.unwrap().error.is_some());
        assert_eq!(s.record.active.path, fx.source);
        assert_eq!(before, tree(&target));
        transfer::verify_existing(&c, &fx.source).unwrap();
        drop(c);
        fs::write(fx.source.join(".storage-v2/activation.json"), b"{}").unwrap();
        assert!(Storage::launch_library(&fx.old, &fx.local).is_err());
    }
    #[test]
    fn legacy_selected_library_upgrades_without_borrowing_controller() {
        let a = Fixture::new();
        let b = Fixture::new();
        let (mut current, c, _) = Storage::discover(&a.old, &a.local).unwrap();
        let p = current.preview_selection(&b.source, Some(&c)).unwrap();
        current.queue_selection(p, Some(&c)).unwrap();
        drop(c);
        let (s, c, _) = Storage::discover(&a.old, &a.local).unwrap();
        assert_eq!(s.record.active.path, b.source);
        drop(c);
        let other = tree(&a.source);
        let (s, c) = start(&a.local);
        assert_eq!(s.record.active.path, b.source);
        assert_eq!(other, tree(&a.source));
        assert!(b
            .source
            .join(".storage-v2/before-upgrade/db.sqlite")
            .is_file());
        assert!(!a.source.join(".storage-v2").exists());
        drop(c);
        fs::rename(a.source.parent().unwrap(), a.local.join("offline")).unwrap();
        fs::rename(receipts(&b.source), b.local.join("old-receipts")).unwrap();
        for _ in 0..2 {
            let (s, c) = start(&a.local);
            assert_eq!(s.record.active.path, b.source);
            assert_eq!(repo::list_folders(&c).unwrap().len(), 3);
        }
    }

    #[test]
    fn incomplete_or_conflicting_legacy_never_authorizes_upgrade() {
        for mode in ["missing", "conflict", "pending"] {
            let fx = Fixture::new();
            let pins = receipts(&fx.source);
            let expected = match mode {
                "missing" => {
                    fs::rename(&pins, fx.local.join("away")).unwrap();
                    "storageRecordsMissing"
                }
                "conflict" => {
                    fs::write(pins.join("000000000000.json"), b"{}").unwrap();
                    "storageRecordsInvalid"
                }
                _ => {
                    let (mut s, c, _) = Storage::discover(&fx.old, &fx.local).unwrap();
                    let out = fx.local.join("destination");
                    fs::create_dir(&out).unwrap();
                    s.queue(&c, s.plan(&c, Some(out)).unwrap()).unwrap();
                    "storageOperationPending"
                }
            };
            let before = tree(&fx.local);
            let Err(err) = Storage::launch_library(&fx.old, &fx.local) else {
                panic!("activated")
            };
            assert_eq!(err.to_string(), expected);
            assert_eq!(before, tree(&fx.local));
        }
    }

    #[test]
    fn copied_default_requires_consent_and_external_v1_is_backed_up() {
        let local = tempfile::tempdir().unwrap();
        let root = paths::directory(local.path()).unwrap();
        let fx = Fixture::setup(true);
        let copy = root.join("TimeFold/data");
        duplicate(&fx.source, &copy);
        let before = tree(&copy);
        let Err(e) = Storage::launch_library(&fx.old, &root) else {
            panic!("implicit activation")
        };
        assert_eq!(e.to_string(), "storageLocationLost");
        assert_eq!(before, tree(&copy));
        let mut s = Storage::library_context(&fx.old, &root).unwrap();
        let p = s.preview_selection(&copy, None).unwrap();
        s.queue_selection(p, None).unwrap();
        let (s, c) = start(&root);
        assert!(s.at_default());
        assert!(repo::list_folders(&c)
            .unwrap()
            .iter()
            .all(|f| f.active == f.paused));
        drop(c);
        let old = Fixture::new();
        let records = tree(&old.source.join(LOG));
        drop(switch(&root, &old.source));
        assert!(old
            .source
            .join(".storage-v2/before-upgrade/db.sqlite")
            .is_file());
        assert_eq!(records, tree(&old.source.join(LOG)));
        assert_eq!(start(&root).0.record.active.path, old.source);
    }

    #[cfg(windows)]
    fn abrupt(fx: &Fixture, mode: &str) {
        assert!(std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "storage::return_tests::journal_tests::writer_process"
            ])
            .env("TIMEFOLD_SYNTHETIC_JOURNAL_MODE", mode)
            .env("TIMEFOLD_SYNTHETIC_JOURNAL_PATH", &fx.source)
            .status()
            .unwrap()
            .success());
        assert!(fx.source.join("db.sqlite-wal").exists());
    }

    #[test]
    #[cfg(windows)]
    fn whole_wal_refusal_then_switch_without_touching_source() {
        let fx = Fixture::setup(true);
        let other = Fixture::setup(true);
        abrupt(&fx, "wal-only");
        let before = tree(&fx.source);
        for _ in 0..2 {
            let Err(e) = Storage::launch_library(&fx.old, &fx.local) else {
                panic!("unproven WAL opened")
            };
            assert!(e.to_string().starts_with("storageWalIndexAbsent"), "{e}");
            let s = Storage::library_context(&fx.old, &fx.local).unwrap();
            assert!(matches!(
                Session::default().choose(&s, None, &other.source).unwrap(),
                Preview::Switch(_)
            ));
            assert_eq!(before, tree(&fx.source));
        }
        let mut s = Storage::library_context(&fx.old, &fx.local).unwrap();
        let p = s.preview_selection(&other.source, None).unwrap();
        s.queue_selection(p, None).unwrap();
        for _ in 0..2 {
            assert_eq!(start(&fx.local).0.record.active.path, other.source);
        }
        assert_eq!(before, tree(&fx.source));
    }

    #[test]
    #[cfg(windows)]
    fn whole_wal_copy_preserves_history_and_proven_startup() {
        let a = Fixture::setup(true);
        let b = Fixture::setup(true);
        abrupt(&a, "abrupt");
        assert_eq!(
            repo::get_setting(&start(&a.local).1, "test")
                .unwrap()
                .unwrap(),
            "committed"
        );
        abrupt(&b, "abrupt");
        let before = tree(&b.source);
        let (s, c) = switch(&a.local, &b.source);
        assert_ne!(s.record.active.path, b.source);
        assert_eq!(repo::get_setting(&c, "test").unwrap().unwrap(), "committed");
        assert_eq!(tree(&b.source), before);
        drop(c);
        assert_eq!(start(&a.local).0.record.active.path, s.record.active.path);
    }
}
