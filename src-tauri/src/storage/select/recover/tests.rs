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
        let tmp = tempfile::tempdir().unwrap();
        let local = paths::directory(tmp.path()).unwrap();
        let old = local.join("previous");
        let (s, db, _) = Storage::discover(&old, &local).unwrap();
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
        let storage = Storage::diagnosis_context(&old, &local).unwrap();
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
    for ids in [vec![], vec![1, 2], vec![3], vec![1, 2, 3]] {
        let fx = Fixture::new();
        let before = tree(&fx.local);
        let mut session = Session::default();
        let report = fx.audit(&mut session);
        assert!(Storage::startup_selection(&fx.old, &fx.local).is_err());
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
        session
            .queue_choice(&fx.old, &fx.storage.preferred, approved)
            .unwrap();
        for boot in 1..=2 {
            let (s, db, notice) = Storage::discover(&fx.old, &fx.local).unwrap();
            assert_eq!(s.record.active, plan.library);
            assert_eq!(notice.is_some(), boot == 1);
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
    // The other controller prevents switching directly. Diagnosis may
    // inspect an independently validated, closed copy without changing it.
    assert!(storage.preview_selection(&fx.source, Some(&db)).is_err());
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
