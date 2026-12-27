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

#[test]
fn migration_handoff() {
    if let Some(root) = std::env::var_os(ROOT) {
        let root = PathBuf::from(root);
        let role = std::env::var(ROLE).unwrap();
        let base = root.join("default");
        let target = root.join("custom");
        let lock = root.join("single-instance");
        if role == "relaunch" {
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
            assert!(Storage::start(&base).unwrap().2.is_none());
            write_new(
                &root.join("done"),
                std::process::id().to_string().as_bytes(),
            )
            .unwrap();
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
        let plan = storage.plan(&db, Some(target.clone())).unwrap();
        assert!(matches!(storage.record.phase, Phase::Ready));
        storage.queue(&db, plan.clone()).unwrap();
        assert!(storage.queue(&db, plan).is_err());
        assert!(restart::spawn(&mut Command::new(root.join("missing.exe"))).is_err());
        let mut child = restart::spawn(&mut worker(&root, "relaunch")).unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        while !root.join("waiting").exists() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(child.try_wait().unwrap().is_none());
        assert!(!target.join("db.sqlite").exists());
        fs::write(root.join("expected"), child.id().to_string()).unwrap();
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = ignore::strip_verbatim(tmp.path().canonicalize().unwrap());
    assert!(worker(&root, "original").status().unwrap().success());
    let deadline = Instant::now() + Duration::from_secs(20);
    let expected = fs::read(root.join("expected")).unwrap();
    while fs::read(root.join("done")).ok().as_ref() != Some(&expected) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
}
