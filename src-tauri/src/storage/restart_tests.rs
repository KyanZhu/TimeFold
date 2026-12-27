//! Run the actual Windows wait gate across process boundaries, using the test
//! executable and only an injected synthetic library. No desktop app or profile.
use super::*;
use std::os::windows::fs::OpenOptionsExt;
use std::process::Command;
use std::time::{Duration, Instant};

const ROOT: &str = "TIMEFOLD_TEST_RESTART_ROOT";
const ROLE: &str = "TIMEFOLD_TEST_RESTART_ROLE";

fn worker(root: &Path, role: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "storage::restart_tests::migration_handoff",
            "--nocapture",
        ])
        .env(ROOT, root)
        .env(ROLE, role);
    command
}

fn wait_until(mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn competing_launch_during_startup_and_shutdown() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use tauri::test::{mock_builder, mock_context, noop_assets};
    use windows_sys::Win32::UI::WindowsAndMessaging::{PeekMessageW, PM_NOREMOVE};

    // A real single-instance plugin, but a unique namespace and no user profile.
    let tmp;
    let root = if let Some(path) = std::env::var_os(ROOT) {
        PathBuf::from(path)
    } else {
        tmp = tempfile::tempdir().unwrap();
        tmp.path().to_owned()
    };
    let mut context = mock_context(noop_assets());
    context.config_mut().identifier = format!(
        "test.timefold.{}",
        root.file_name().unwrap().to_string_lossy()
    );
    let activations = Arc::new(AtomicUsize::new(0));
    let count = activations.clone();
    let builder = mock_builder().plugin(tauri_plugin_single_instance::init(move |_, args, _| {
        if !args.iter().any(|a| a == "--hidden") {
            count.fetch_add(1, Ordering::SeqCst);
        }
    }));
    let lock = root.join("old-writer");
    if std::env::var_os(ROOT).is_some() {
        fs::write(root.join("attempt"), b"").unwrap();
        let built = root.join("built");
        let builder = builder.plugin(
            tauri::plugin::Builder::<_>::new("probe")
                .setup(move |_, _| {
                    fs::write(built, b"")?;
                    Ok(())
                })
                .build(),
        );
        let (app, _startup, _owner) = restart::build(builder, context).unwrap();
        let _writer = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(lock)
            .unwrap();
        fs::write(root.join("started"), b"").unwrap();
        tauri_plugin_single_instance::destroy(app.handle());
        return;
    }

    let mut launch = Command::new(std::env::current_exe().unwrap());
    launch
        .args([
            "--exact",
            "storage::restart_tests::competing_launch_during_startup_and_shutdown",
            "--nocapture",
        ])
        .env(ROOT, &root);
    let (app, startup, owner) = restart::build(builder, context).unwrap();
    // Until Ready there is no main window to receive activation.
    let mut duplicate = launch.spawn().unwrap();
    wait_until(|| root.join("attempt").exists());
    std::thread::sleep(Duration::from_millis(200));
    let pump = || unsafe {
        // Peek dispatches synchronous WM_COPYDATA to the plugin's native window.
        let mut msg = std::mem::zeroed();
        PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
    };
    pump();
    assert_eq!(activations.load(Ordering::SeqCst), 0);
    drop(startup);
    wait_until(|| {
        pump();
        duplicate.try_wait().unwrap().is_some()
    });
    assert!(duplicate.wait().unwrap().success());
    assert_eq!(activations.load(Ordering::SeqCst), 1);
    assert!(!root.join("built").exists());

    let writer = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .share_mode(0)
        .open(lock)
        .unwrap();
    // RunEvent::Exit destroys the plugin before the process closes its handles.
    tauri_plugin_single_instance::destroy(app.handle());
    let mut other = launch.spawn().unwrap();
    wait_until(|| root.join("built").exists());
    std::thread::sleep(Duration::from_millis(200));
    assert!(other.try_wait().unwrap().is_none());
    assert!(!root.join("started").exists());
    drop(writer);
    drop(owner);
    assert!(other.wait().unwrap().success());
    assert!(root.join("started").exists());
}

#[test]
fn migration_handoff() {
    if let Some(root) = std::env::var_os(ROOT) {
        let root = PathBuf::from(root);
        let role = std::env::var(ROLE).unwrap();
        let base = root.join("default");
        let target = root.join("custom");
        let lock = root.join("single-instance");
        if role == "relaunch" {
            assert!(!std::env::args().any(|arg| arg == "--hidden"));
            fs::write(root.join("waiting"), b"ready").unwrap();
            restart::wait_for_exit().unwrap();
            assert!(std::env::var_os("TIMEFOLD_MIGRATION_PARENT").is_none());
            let _guard = fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(lock)
                .unwrap();
            let (storage, db, notice) = Storage::start(&base).unwrap();
            assert!(notice.unwrap().error.is_none());
            assert_eq!(storage.record.active.path, target);
            assert_eq!(
                db::repo::get_setting(&db, "test").unwrap().as_deref(),
                Some("saved")
            );
            drop(db);
            assert_eq!(
                fs::read_to_string(root.join("expected")).unwrap(),
                std::process::id().to_string()
            );
            let (mut storage, db, note) = Storage::start(&base).unwrap();
            assert!(note.is_none());
            let back = storage.preview_selection(&base, Some(&db)).unwrap();
            storage.queue_selection(back, Some(&db)).unwrap();
            let mut child = restart::spawn(&mut worker(&root, "reselect")).unwrap();
            fs::write(root.join("expected-select"), child.id().to_string()).unwrap();
            wait_until(|| root.join("selecting").exists());
            assert!(child.try_wait().unwrap().is_none());
            return;
        }
        if role == "reselect" {
            fs::write(root.join("selecting"), b"ready").unwrap();
            restart::wait_for_exit().unwrap();
            let (storage, db, notice) = Storage::start(&base).unwrap();
            assert_eq!(notice.unwrap().error, None);
            assert_eq!(storage.record.active.path, base);
            assert!(target.join("db.sqlite").exists());
            drop(db);
            assert!(Storage::start(&base).unwrap().2.is_none());
            assert_eq!(
                fs::read_to_string(root.join("expected-select")).unwrap(),
                std::process::id().to_string()
            );
            write_new(&root.join("done"), b"reselected").unwrap();
            return;
        }
        let _guard = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(lock)
            .unwrap();
        let (mut storage, db, _) = Storage::start(&base).unwrap();
        db::repo::set_setting(&db, "test", "saved").unwrap();
        fs::create_dir(&target).unwrap();
        // Cancelling discards the preview. The same process can preview again.
        drop(storage.plan(&db, Some(target.clone())).unwrap());
        assert!(matches!(storage.record.phase, Phase::Ready));
        let plan = storage.plan(&db, Some(target.clone())).unwrap();
        storage.queue(&db, plan.clone()).unwrap();
        assert!(storage.queue(&db, plan).is_err());
        let error = restart::spawn(&mut Command::new(root.join("missing.exe"))).unwrap_err();
        let warning = restart::warning_text(&error);
        assert!(warning.contains("手动重新打开"));
        assert!(warning.contains("manually reopen"));
        assert!(warning.contains(&error.to_string()));
        let mut child = restart::spawn(&mut worker(&root, "relaunch")).unwrap();
        wait_until(|| root.join("waiting").exists());
        assert!(child.try_wait().unwrap().is_none());
        assert!(!target.join("db.sqlite").exists());
        fs::write(root.join("expected"), child.id().to_string()).unwrap();
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = ignore::strip_verbatim(tmp.path().canonicalize().unwrap());
    assert!(worker(&root, "original").status().unwrap().success());
    wait_until(|| fs::read(root.join("done")).ok().as_deref() == Some(b"reselected"));
}
