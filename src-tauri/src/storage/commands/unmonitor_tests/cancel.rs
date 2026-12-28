//! Exercise real filesystem/SQLite/notify paths. Only Tauri's window is mocked.
use super::*;
use crate::{
    commands::{browse, requests::*},
    events::{FolderScanProgress, ScanStatus},
    watcher::scan,
};
use std::os::windows::fs::OpenOptionsExt;
use tauri::Listener;

fn pending(app: &tauri::App<MockRuntime>) -> String {
    begin_folder_request(app.state()).unwrap()
}

fn idle(app: &tauri::App<MockRuntime>, id: i64) {
    let state = app.state::<AppState>();
    let sup = state.supervisor.lock().unwrap();
    assert!(!sup.running(id));
    assert!(sup.registration(id).is_none());
}

fn open_for_read(path: &Path) -> bool {
    fs::File::options()
        .read(true)
        .share_mode(0)
        .open(path)
        .is_err_and(|e| e.raw_os_error() == Some(32))
}

#[tokio::test]
async fn preview_reselect_and_cancel_before_commit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("wide");
    fs::create_dir(&root).unwrap();
    for i in 0..3000 {
        fs::write(root.join(format!("{i:05}")), b"x").unwrap();
    }
    let app = start(&dir.path().join("library"));
    let token = pending(&app);
    let handle = app.handle().clone();
    let old = token.clone();
    let path = root.display().to_string();
    let listing = tauri::async_runtime::spawn(async move {
        browse::list_directory(path, String::new(), vec![], old, handle.state()).await
    });
    let requests = app.state::<Requests>();
    let deadline = Instant::now() + Duration::from_secs(3);
    while !requests.in_flight(&token) {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    std::thread::sleep(Duration::from_millis(5));
    let t = Instant::now();
    assert!(
        end_folder_request(token.clone(), true, app.handle().clone(), app.state())
            .await
            .unwrap()
            .is_none()
    );
    assert!(listing.await.unwrap().is_err());
    println!("preview 3000 cancelled {:?}", t.elapsed());
    assert!(browse::more_directory(token, app.state()).await.is_err());
    let token = pending(&app);
    let rows = browse::list_directory(
        root.display().to_string(),
        String::new(),
        vec![],
        token.clone(),
        app.state(),
    )
    .await
    .unwrap();
    let second = browse::more_directory(token.clone(), app.state())
        .await
        .unwrap();
    let last = browse::more_directory(token.clone(), app.state())
        .await
        .unwrap();
    assert_eq!((rows.len(), second.len(), last.len()), (1024, 1024, 952));
    assert_eq!(last.last().unwrap().name, "02999");
    end_folder_request(token, false, app.handle().clone(), app.state())
        .await
        .unwrap();
    let state = app.state::<AppState>();
    let db = state.db.lock().unwrap();
    for _ in 0..3 {
        let token = pending(&app);
        let id = token.clone();
        let path = root.display().to_string();
        let handle = app.handle().clone();
        let add = tauri::async_runtime::spawn(async move {
            confirm_folder(path, Default::default(), id, handle.clone(), handle.state()).await
        });
        let deadline = Instant::now() + Duration::from_secs(3);
        while !requests.in_flight(&token) {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        let t = Instant::now();
        assert!(
            end_folder_request(token.clone(), true, app.handle().clone(), app.state())
                .await
                .unwrap()
                .is_none()
        );
        assert!(add.await.unwrap().is_err());
        assert!(confirm_folder(
            root.display().to_string(),
            Default::default(),
            token,
            app.handle().clone(),
            app.state()
        )
        .await
        .is_err());
        println!("blocked add cancelled {:?}", t.elapsed());
    }
    assert!(repo::list_folders(&db).unwrap().is_empty());
    drop(db);
    assert!(cancel_open(app.handle(), false));
    close_on_exit(app.handle()).unwrap();
}

#[tokio::test]
async fn pause_point_other_project_reopen_resume_and_pause_hash() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().join("library");
    let big = tmp.path().join("big");
    let small = tmp.path().join("small");
    fs::create_dir(&big).unwrap();
    fs::create_dir(&small).unwrap();
    let file = big.join("a.txt");
    fs::write(&file, vec![65; 32 * 1024 * 1024]).unwrap();
    fs::write(small.join("note"), "safe").unwrap();
    let app = start(&base);
    let token = pending(&app);
    let f = confirm_folder(
        big.display().to_string(),
        Default::default(),
        token.clone(),
        app.handle().clone(),
        app.state(),
    )
    .await
    .unwrap();
    wait_until(|| open_for_read(&file));
    let t = Instant::now();
    assert_eq!(list_folders(None, app.state()).unwrap().len(), 1);
    println!("sync probe during point {:?}", t.elapsed());
    let t = Instant::now();
    let other = add_folder(
        small.display().to_string(),
        None,
        app.handle().clone(),
        app.state(),
    )
    .await
    .unwrap();
    let state = app.state::<AppState>();
    wait_until(|| scan::is_complete(&state.db.lock().unwrap(), &other).unwrap());
    println!("other folder complete {:?}", t.elapsed());
    let t = Instant::now();
    let paused = end_folder_request(token, true, app.handle().clone(), app.state())
        .await
        .unwrap()
        .unwrap();
    assert!(paused.paused && paused.active && f.id == paused.id);
    idle(&app, f.id);
    println!("point pause {:?}, workers=0", t.elapsed());
    assert_eq!(last_point(&state.db.lock().unwrap(), f.id), 0);
    assert!(!open_for_read(&file));
    assert!(state.supervisor.lock().unwrap().running(other.id));
    let t = Instant::now();
    close_on_exit(app.handle()).unwrap();
    drop(app);
    assert!(!base.join("db.sqlite-wal").exists());
    let app = start(&base);
    println!("close + reopen {:?}", t.elapsed());
    idle(&app, f.id);
    let state = app.state::<AppState>();
    assert!(
        repo::get_folder(&state.db.lock().unwrap(), f.id)
            .unwrap()
            .unwrap()
            .paused
    );
    let (tx, rx) = std::sync::mpsc::channel();
    let listener = app.listen("folder:scan-progress", move |e| {
        let p: FolderScanProgress = serde_json::from_str(e.payload()).unwrap();
        if p.folder_id == f.id && p.status == ScanStatus::Running {
            let _ = tx.send(());
        }
    });
    toggle_folder_pause(f.id, false, app.handle().clone(), app.state())
        .await
        .unwrap();
    rx.recv_timeout(Duration::from_secs(60)).unwrap();
    app.unlisten(listener);
    wait_until(|| open_for_read(&file));
    let t = Instant::now();
    toggle_folder_pause(f.id, true, app.handle().clone(), app.state())
        .await
        .unwrap();
    idle(&app, f.id);
    println!("file hash pause {:?}, workers=0", t.elapsed());
    assert!(!open_for_read(&file));
    let point = last_point(&state.db.lock().unwrap(), f.id);
    assert!(point > 0);
    toggle_folder_pause(f.id, false, app.handle().clone(), app.state())
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(90);
    while !scan::is_complete(&state.db.lock().unwrap(), &f).unwrap() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(40));
    }
    assert_eq!(last_point(&state.db.lock().unwrap(), f.id), point);
    let files = snapshots::list_files(f.id, app.state()).unwrap();
    assert_eq!((files.len(), files[0].snapshot_count), (1, 1));
    let snap = repo::get_latest_snapshot(&state.db.lock().unwrap(), files[0].id)
        .unwrap()
        .unwrap();
    assert_eq!(
        state.cas.get_verified(&snap.content_hash).unwrap(),
        fs::read(&file).unwrap()
    );
    assert_eq!(fs::read(small.join("note")).unwrap(), b"safe");
    close_on_exit(app.handle()).unwrap();
}

#[tokio::test]
async fn enumerate_pause_and_quit_unacknowledged_add() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().join("db");
    let root = tmp.path().join("src");
    fs::create_dir(&root).unwrap();
    for i in 0..1200 {
        fs::write(root.join(format!("item{i}")), b"small").unwrap();
    }
    let app = start(&base);
    let (tx, rx) = std::sync::mpsc::channel();
    app.listen("folder:scan-progress", move |e| {
        let p: FolderScanProgress = serde_json::from_str(e.payload()).unwrap();
        if p.status == ScanStatus::Running && p.total == 0 {
            let _ = tx.send(());
        }
    });
    let f = add_folder(
        root.display().to_string(),
        None,
        app.handle().clone(),
        app.state(),
    )
    .await
    .unwrap();
    rx.recv_timeout(Duration::from_secs(60)).unwrap();
    std::thread::sleep(Duration::from_millis(10));
    let t = Instant::now();
    for _ in 0..3 {
        assert!(
            toggle_folder_pause(f.id, true, app.handle().clone(), app.state())
                .await
                .unwrap()
                .paused
        );
        idle(&app, f.id);
    }
    println!("inventory + 3 pauses {:?}, workers=0", t.elapsed());
    let state = app.state::<AppState>();
    assert!(snapshots::list_files(f.id, app.state()).unwrap().is_empty());
    let point = last_point(&state.db.lock().unwrap(), f.id);
    assert!(point > 0);
    let next = tmp.path().join("next");
    fs::create_dir(&next).unwrap();
    let second = confirm_folder(
        next.display().to_string(),
        Default::default(),
        pending(&app),
        app.handle().clone(),
        app.state(),
    )
    .await
    .unwrap();
    let t = Instant::now();
    close_on_exit(app.handle()).unwrap();
    drop(app);
    let app = start(&base);
    println!("unacknowledged commit + exit + reopen {:?}", t.elapsed());
    idle(&app, f.id);
    idle(&app, second.id);
    let folders = list_folders(None, app.state()).unwrap();
    assert_eq!(folders.len(), 2);
    assert!(folders.iter().all(|f| f.active && f.paused));
    assert_eq!(
        last_point(&app.state::<AppState>().db.lock().unwrap(), f.id),
        point
    );
    close_on_exit(app.handle()).unwrap();
}

#[tokio::test]
async fn stale_cancel_never_pauses_replacement_or_claims_failed_stop() {
    let tmp = tempfile::tempdir().unwrap();
    let app = start(&tmp.path().join("db"));
    let root = tmp.path().join("source");
    fs::create_dir(&root).unwrap();
    let token = pending(&app);
    let f = confirm_folder(
        root.display().to_string(),
        Default::default(),
        token.clone(),
        app.handle().clone(),
        app.state(),
    )
    .await
    .unwrap();
    let state = app.state::<AppState>();
    let pause = |paused| toggle_folder_pause(f.id, paused, app.handle().clone(), app.state());
    pause(true).await.unwrap();
    pause(false).await.unwrap();
    assert!(
        end_folder_request(token, true, app.handle().clone(), app.state())
            .await
            .is_err()
    );
    assert!(state.supervisor.lock().unwrap().running(f.id));
    state.db.lock().unwrap().execute_batch("CREATE TRIGGER reject_pause BEFORE UPDATE OF paused ON folders BEGIN SELECT RAISE(ABORT,'pause fault'); END;").unwrap();
    assert!(pause(true).await.is_err());
    assert!(!list_folders(None, app.state()).unwrap()[0].paused);
    state
        .db
        .lock()
        .unwrap()
        .execute_batch("DROP TRIGGER reject_pause")
        .unwrap();
    fs::write(root.join("after"), "still active").unwrap();
    wait_until(|| !snapshots::list_files(f.id, app.state()).unwrap().is_empty());
    assert!(pause(true).await.unwrap().paused);
    idle(&app, f.id);
    close_on_exit(app.handle()).unwrap();
}

#[tokio::test]
async fn quit_waits_for_an_accepted_pause_before_checkpoint_close() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().join("db");
    let app = start(&base);
    let root = tmp.path().join("source");
    fs::create_dir(&root).unwrap();
    let f = add_folder(
        root.display().to_string(),
        None,
        app.handle().clone(),
        app.state(),
    )
    .await
    .unwrap();
    let state = app.state::<AppState>();
    let sup = state.supervisor.lock().unwrap();
    let pause = toggle_folder_pause(f.id, true, app.handle().clone(), app.state());
    tokio::pin!(pause);
    tokio::select! {
        biased;
        _ = &mut pause => panic!("pause was not queued"),
        _ = tokio::task::yield_now() => {}
    }
    assert_eq!(
        try_close(app.handle()).unwrap_err(),
        "Finishing folder requests"
    );
    drop(sup);
    assert!(pause.await.unwrap().paused);
    close_on_exit(app.handle()).unwrap();
    let (_, db, _) = Storage::start(&base).unwrap();
    assert!(repo::get_folder(&db, f.id).unwrap().unwrap().paused);
}

#[tokio::test]
async fn switch_preserves_pending_pause_and_rejects_old_requests() {
    let dir = tempfile::tempdir().unwrap();
    let root = paths::directory(dir.path()).unwrap();
    let base = root.join("old");
    let small = root.join("small");
    let big = root.join("big");
    let target = root.join("other");
    let remote = root.join("offline");
    for path in [&small, &big, &remote, &target] {
        fs::create_dir(path).unwrap();
    }
    fs::write(small.join("one.txt"), "one").unwrap();
    let file = big.join("a.txt");
    fs::write(&file, vec![65; 32 * 1024 * 1024]).unwrap();
    let (other, db, _) = Storage::discover(&root.join("legacy"), &target).unwrap();
    let pick = other.record.active.path.clone();
    let newrow = repo::insert_folder(
        &db,
        remote.to_str().unwrap(),
        "offline",
        &Default::default(),
    )
    .unwrap();
    drop(db);
    drop(other);
    let unchanged = bytes(&target);
    let app = start(&base);
    let f = add_folder(
        small.display().to_string(),
        None,
        app.handle().clone(),
        app.state(),
    )
    .await
    .unwrap();
    let state = app.state::<AppState>();
    wait_until(|| scan::is_complete(&state.db.lock().unwrap(), &f).unwrap());
    assert_eq!(f.id, newrow.id);
    let registered = state
        .supervisor
        .lock()
        .unwrap()
        .registration(f.id)
        .unwrap()
        .clone();
    let preview = || {
        let s = app.state::<Mutex<Storage>>();
        let s = s.lock().unwrap();
        let db = state.db.lock().unwrap();
        s.preview_selection(&pick, Some(&db)).unwrap()
    };
    drop(preview());
    assert_eq!(unchanged, bytes(&target));
    fs::write(small.join("two.txt"), "two").unwrap();
    wait_until(|| {
        repo::list_files(&state.db.lock().unwrap(), f.id, false)
            .unwrap()
            .len()
            == 2
    });
    assert!(Arc::ptr_eq(
        &registered,
        state.supervisor.lock().unwrap().registration(f.id).unwrap()
    ));
    println!("cancelled switch: same registration, 2 files, untouched target");
    let token = pending(&app);
    let second = pending(&app);
    let large = confirm_folder(
        big.display().to_string(),
        Default::default(),
        token.clone(),
        app.handle().clone(),
        app.state(),
    )
    .await
    .unwrap();
    wait_until(|| open_for_read(&file));
    let plan = preview();
    {
        let s = app.state::<Mutex<Storage>>();
        let mut s = s.lock().unwrap();
        let db = state.db.lock().unwrap();
        s.queue_selection(plan, Some(&db)).unwrap();
    }
    assert!(state.supervisor.lock().unwrap().running(large.id));
    println!("queued: active scan and unacknowledged add, second pending request");
    let (tx, rx) = std::sync::mpsc::channel();
    app.listen("folder:cancel-error", move |e| {
        let _ = tx.send(e.payload().to_owned());
    });
    prepare_restart(app.handle());
    assert!(begin_folder_request(app.state()).is_err());
    close_on_exit(app.handle()).unwrap();
    let cancel_err = rx.try_recv().ok();
    println!("cancel_error={cancel_err:?}");
    idle(&app, f.id);
    idle(&app, large.id);
    assert!(!open_for_read(&file));
    drop(app);
    let db = existing(&base).unwrap();
    let paused = repo::get_folder(&db, large.id).unwrap().unwrap().paused;
    println!("old committed add paused={paused}");
    drop(db);
    let app = start(&base);
    let state = app.state::<AppState>();
    assert_eq!(state.data_dir, pick);
    idle(&app, newrow.id);
    for old in [token, second] {
        assert!(confirm_folder(
            big.display().to_string(),
            Default::default(),
            old,
            app.handle().clone(),
            app.state()
        )
        .await
        .is_err());
    }
    fs::write(small.join("three.txt"), "three").unwrap();
    std::thread::sleep(Duration::from_secs(2));
    {
        let db = state.db.lock().unwrap();
        let rows = repo::list_folders(&db).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].paused);
        assert_eq!(rows[0].path, remote.to_str().unwrap());
        assert_eq!(repo::list_files(&db, newrow.id, false).unwrap().len(), 0);
    }
    println!("new library only paused original row, old tokens rejected, no cross writes");
    close_on_exit(app.handle()).unwrap();
    assert!(paused && cancel_err.is_none());
}
