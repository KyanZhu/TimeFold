//! Synthetic libraries only. Exercise the same startup registration and IPC
//! implementations as the app, without profile discovery or a desktop window.
use super::*;
use crate::{
    commands::{folders::*, rewind, snapshots, timeline},
    config::FolderConfig,
    db::repo,
    snapshot::folder,
};
use std::time::{Duration, Instant};
use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};

fn start(base: &Path) -> tauri::App<MockRuntime> {
    let (storage, conn, notice) = Storage::start(base).unwrap();
    assert!(notice.as_ref().is_none_or(|n| n.error.is_none()));
    let app = mock_builder().build(mock_context(noop_assets())).unwrap();
    start_monitoring(app.handle(), storage, conn, notice.as_ref()).unwrap();
    app
}

#[cfg(windows)]
#[test]
fn exit_event_closes_shared_database_before_process_exit() {
    use tauri::WebviewWindowBuilder;
    const ROOT: &str = "TIMEFOLD_MOCK_EXIT_ROOT";
    const FIXED: &str = "TIMEFOLD_MOCK_EXIT_HOOK";
    if let Some(path) = std::env::var_os(ROOT) {
        let root = PathBuf::from(path);
        let mut context = mock_context(noop_assets());
        context.config_mut().identifier = format!("test.timefold.{}", new_id());
        let builder = mock_builder().setup(move |app| {
            let (storage, conn, _) = Storage::start(&root)?;
            start_monitoring(app.handle(), storage, conn, None)?;
            let state = app.state::<AppState>();
            repo::set_setting(&state.db.lock().unwrap(), "test", "saved")?;
            let window = WebviewWindowBuilder::new(app, "test", Default::default()).build()?;
            window.hide()?;
            assert!(root.join("db.sqlite-wal").exists());
            use std::os::windows::fs::OpenOptionsExt;
            let err = fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(root.join("db.sqlite"))
                .unwrap_err();
            assert_eq!(err.raw_os_error(), Some(32));
            window.close()?;
            Ok(())
        });
        if std::env::var_os(FIXED).is_some() {
            restart::run_with_exit(builder, context, |_, code| std::process::exit(code));
        } else {
            builder.build(context).unwrap().run(|_, event| {
                if matches!(event, tauri::RunEvent::Exit) {
                    std::process::exit(0);
                }
            });
        }
        std::process::exit(0);
    }
    for fixed in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let root = ignore::strip_verbatim(tmp.path().canonicalize().unwrap()).join("library");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.args([
            "--exact",
            "storage::commands::unmonitor_tests::exit_event_closes_shared_database_before_process_exit",
            "--nocapture",
        ]).env(ROOT, &root);
        if fixed {
            child.env(FIXED, "1");
        }
        assert!(child.status().unwrap().success());
        assert_eq!(root.join("db.sqlite-wal").exists(), !fixed);
        assert_eq!(root.join("db.sqlite-shm").exists(), !fixed);
        let db = existing(&root).unwrap();
        assert_eq!(
            repo::get_setting(&db, "test").unwrap().as_deref(),
            Some("saved")
        );
    }
}

fn last_point(db: &Connection, id: i64) -> i64 {
    db.query_row(
        "SELECT COALESCE(MAX(id),0) FROM folder_points WHERE folder_id=?",
        [id],
        |r| r.get(0),
    )
    .unwrap()
}

fn wait_until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while !ready() {
        assert!(Instant::now() < deadline, "watcher did not publish");
        std::thread::sleep(Duration::from_millis(40));
    }
}

fn bytes(root: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    fn visit(dir: &Path, root: &Path, out: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(&path, root, out);
            } else {
                out.insert(
                    path.strip_prefix(root).unwrap().to_owned(),
                    fs::read(path).unwrap(),
                );
            }
        }
    }
    let mut result = Default::default();
    visit(root, root, &mut result);
    result
}

#[tokio::test]
async fn stopped_history_survives_restart_cleanup_restore_and_readd() {
    for custom in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("default");
        let target = tmp.path().join("备份 空间");
        let root = tmp.path().join("project");
        let other = tmp.path().join("other");
        fs::create_dir_all(root.join("子目录/empty")).unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(root.join("子目录/a.bin"), [0, 1, 200, 255]).unwrap();
        fs::write(root.join("b.txt"), b"shared").unwrap();
        fs::write(other.join("same.txt"), b"shared").unwrap();
        let original = bytes(&root);
        if custom {
            fs::create_dir(&target).unwrap();
            let (mut storage, db, _) = Storage::start(&base).unwrap();
            let plan = storage.plan(&db, Some(target.clone())).unwrap();
            storage.queue(&db, plan).unwrap();
        }
        let cfg = FolderConfig {
            debounce_ms: Some(100),
            ..Default::default()
        };
        let app = start(&base);
        let location = storage_location(app.state()).unwrap();
        assert_eq!(location.default, !custom);
        assert_eq!(&location.path, if custom { &target } else { &base });
        let state = app.state::<AppState>();
        let add = |path: &Path| {
            add_folder(
                path.display().to_string(),
                Some(cfg.clone()),
                app.handle().clone(),
                app.state(),
            )
        };
        let id = add(&root).await.unwrap().id;
        let second = add(&other).await.unwrap().id;
        wait_until(|| {
            let db = state.db.lock().unwrap();
            repo::list_files(&db, id, true).unwrap().len() == 2
                && repo::list_files(&db, second, true).unwrap().len() == 1
                && last_point(&db, id) > 0
                && last_point(&db, second) > 0
        });
        let snap;
        let point;
        {
            let db = state.db.lock().unwrap();
            let file = repo::get_file_by_path(&db, id, "b.txt").unwrap().unwrap();
            snap = repo::get_latest_snapshot(&db, file.id).unwrap().unwrap();
            repo::set_file_note(&db, file.id, Some("file note")).unwrap();
            repo::set_snapshot_note(&db, snap.id, Some("version note")).unwrap();
            point = last_point(&db, id);
            folder::set_note(&db, id, point, Some("快照备注")).unwrap();
            db.execute_batch(
                "CREATE TEMP TRIGGER fail_stop BEFORE UPDATE OF active ON folders
                BEGIN SELECT RAISE(ABORT,'fault'); END;",
            )
            .unwrap();
        }
        assert!(remove_folder(id, app.state()).await.is_err());
        assert_eq!(list_folders(None, app.state()).unwrap().len(), 2);
        state
            .db
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER fail_stop")
            .unwrap();
        fs::write(root.join("b.txt"), b"watch still works").unwrap();
        wait_until(|| {
            snapshots::list_snapshots(snap.file_id, app.state())
                .unwrap()
                .len()
                == 2
        });
        if custom {
            toggle_folder_pause(id, true, app.handle().clone(), app.state())
                .await
                .unwrap();
            let saved = update_folder_config(id, cfg.clone(), app.handle().clone(), app.state())
                .await
                .unwrap();
            assert!(saved.paused);
        }
        let before = bytes(&root);
        remove_folder(id, app.state()).await.unwrap();
        assert_eq!(bytes(&root), before);
        assert!(
            toggle_folder_pause(id, false, app.handle().clone(), app.state())
                .await
                .is_err()
        );
        assert!(
            update_folder_config(id, cfg.clone(), app.handle().clone(), app.state())
                .await
                .is_err()
        );
        let archived = list_folders(Some(true), app.state()).unwrap().remove(0);
        assert!(!archived.active && !archived.paused && archived.deleted_at.is_none());
        let count = serde_json::to_value(timeline::folder_timeline(id, app.state()).await.unwrap())
            .unwrap()["points"]
            .as_array()
            .unwrap()
            .len();
        fs::write(root.join("b.txt"), b"unmonitored").unwrap();
        fs::write(other.join("same.txt"), b"other change").unwrap();
        wait_until(|| snapshots::list_files(second, app.state()).unwrap()[0].snapshot_count == 2);
        assert!(timeline::capture_folder(id, None, app.state())
            .await
            .is_err());
        assert!(snapshots::trigger_manual_snapshot(
            snap.file_id,
            None,
            None,
            app.handle().clone(),
            app.state()
        )
        .await
        .is_err());
        assert_eq!(
            snapshots::list_snapshots(snap.file_id, app.state())
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            serde_json::to_value(timeline::folder_timeline(id, app.state()).await.unwrap())
                .unwrap()["points"]
                .as_array()
                .unwrap()
                .len(),
            count
        );
        state.supervisor.lock().unwrap().stop_all();
        // Simulate an older installation with one surviving eight-day-old
        // deletion as well as a newly stopped folder (no deletion deadline).
        {
            let db = state.db.lock().unwrap();
            let legacy = repo::insert_folder(
                &db,
                tmp.path().join("legacy").to_str().unwrap(),
                "legacy",
                &cfg,
            )
            .unwrap();
            let file = repo::upsert_file(&db, legacy.id, "note.txt", false, None, 1).unwrap();
            repo::set_file_note(&db, file.id, Some("legacy note")).unwrap();
            db.execute(
                "UPDATE folders SET deleted_at=?1 WHERE id=?2",
                rusqlite::params![repo::now_unix() - 8 * 86_400_000, legacy.id],
            )
            .unwrap();
        }
        let other_point = last_point(&state.db.lock().unwrap(), second);
        let marker = location.path.join(MARKER);
        let good = fs::read(&marker).unwrap();
        fs::write(&marker, "wrong drive").unwrap();
        // Marker failure must be reported before the OS opener runs.
        assert!(open_storage_location(app.state()).is_err());
        drop(state);
        #[cfg(windows)]
        close_on_exit(app.handle()).unwrap();
        drop(app);
        assert!(Storage::start(&base).is_err());
        fs::write(&marker, good).unwrap();
        fs::create_dir(other.join("offline")).unwrap();
        let app = start(&base);
        let state = app.state::<AppState>();
        let active = list_folders(None, app.state()).unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, second);
        snapshots::cleanup_orphaned_files(app.state()).unwrap();
        snapshots::run_gc(app.state()).unwrap();
        let all = list_folders(Some(true), app.state()).unwrap();
        assert_eq!(all.len(), 3);
        assert!(!all[2].active);
        assert_eq!(
            snapshots::list_files(all[2].id, app.state()).unwrap()[0]
                .note
                .as_deref(),
            Some("legacy note")
        );
        wait_until(|| last_point(&state.db.lock().unwrap(), second) > other_point);
        fs::write(root.join("b.txt"), b"after restart").unwrap();
        fs::write(other.join("new.txt"), b"live").unwrap();
        wait_until(|| snapshots::list_files(second, app.state()).unwrap().len() == 2);
        let preserved =
            serde_json::to_value(timeline::folder_timeline(id, app.state()).await.unwrap())
                .unwrap();
        let points = preserved["points"].as_array().unwrap();
        assert_eq!(points.len(), count);
        assert!(points
            .iter()
            .any(|p| p["id"] == point && p["note"] == "快照备注"));
        assert_eq!(
            snapshots::list_snapshots(snap.file_id, app.state())
                .unwrap()
                .len(),
            2
        );
        let verify = || {
            let db = state.db.lock().unwrap();
            let file = repo::get_file_by_id(&db, snap.file_id).unwrap().unwrap();
            assert_eq!(file.note.as_deref(), Some("file note"));
            assert_eq!(file.rel_path, "b.txt");
            let saved = repo::get_snapshot(&db, snap.id).unwrap().unwrap();
            assert_eq!(saved.note.as_deref(), Some("version note"));
            assert_eq!(
                state.cas.get_verified(&saved.content_hash).unwrap(),
                b"shared"
            );
            let shared = repo::get_file_by_path(&db, second, "same.txt")
                .unwrap()
                .unwrap();
            assert!(
                repo::snapshot_id_for_hash(&db, shared.id, &saved.content_hash)
                    .unwrap()
                    .is_some()
            );
        };
        verify();
        let restored = rewind::rewind_to(snap.id, true, app.handle().clone(), app.state())
            .await
            .unwrap();
        let safety = repo::get_snapshot(
            &state.db.lock().unwrap(),
            restored.pre_rewind_snapshot_id.unwrap(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            state.cas.get_verified(&safety.content_hash).unwrap(),
            b"after restart"
        );
        assert_eq!(bytes(&root), original);
        fs::write(root.join("extra.txt"), b"new").unwrap();
        let out = tmp.path().join("export");
        fs::create_dir(&out).unwrap();
        for destination in [Some(out.display().to_string()), None] {
            let req = folder::Request {
                folder_id: id,
                point_id: point,
                destination,
            };
            let db = state.db.lock().unwrap();
            let plan = folder::preview(&db, &state.cas, &req).unwrap();
            folder::restore(
                &db,
                &state.cas,
                &req,
                &plan.token,
                req.destination.is_none(),
            )
            .unwrap();
            let result = if req.destination.is_some() {
                &out
            } else {
                &root
            };
            assert_eq!(bytes(result), original);
            assert!(result.join("子目录/empty").is_dir());
        }
        let last = last_point(&state.db.lock().unwrap(), id);
        fs::create_dir(root.join("untracked")).unwrap();
        let again = add_folder(
            root.display().to_string(),
            Some(cfg.clone()),
            app.handle().clone(),
            app.state(),
        )
        .await
        .unwrap();
        assert!(again.active && !again.paused && again.id == id);
        wait_until(|| last_point(&state.db.lock().unwrap(), id) > last);
        fs::write(root.join("resumed.txt"), b"resumed").unwrap();
        wait_until(|| {
            repo::get_file_by_path(&state.db.lock().unwrap(), id, "resumed.txt")
                .unwrap()
                .is_some()
        });
        verify();
        assert_eq!(fs::read(other.join("same.txt")).unwrap(), b"other change");
        assert_eq!(list_folders(Some(true), app.state()).unwrap().len(), 3);
        state.supervisor.lock().unwrap().stop_all();
        println!("PASS custom={custom}: restart, rollback, cleanup, notes, byte-exact trees, shared history and re-add");
    }
}

mod archive_safety;
#[cfg(windows)]
mod scan_restart;
#[cfg(windows)]
mod cancel;
