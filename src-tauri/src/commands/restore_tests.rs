use super::recover::{run_bulk_recover, BulkRecoverArgs, BulkRecoverResult, ConflictPolicy, RecoverMode, SnapshotPoint};
use super::rewind::{rewind_to, RewindResult};
use crate::config::FolderConfig;
use crate::db::{migrations, repo};
use crate::store::cas::CasStore;
use crate::watcher::supervisor::{snapshot_file, Supervisor};
use crate::AppState;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::Manager;

const NAME: &str = "report.docx";
const OLD: &[u8] = b"old\0version";
const CURRENT: &[u8] = b"current\0data";

struct Case {
    app: tauri::App<MockRuntime>,
    dir: tempfile::TempDir,
    path: PathBuf,
    folder_id: i64,
    old: repo::Snapshot,
}

impl Case {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let watched = dir.path().join("watched");
        fs::create_dir(&watched).unwrap();
        let path = watched.join(NAME);
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        migrations::run(&conn).unwrap();
        let config = FolderConfig::default();
        let folder_id = repo::insert_folder(&conn, watched.to_str().unwrap(), "test", &config).unwrap().id;
        let app = mock_builder().build(mock_context(noop_assets())).unwrap();
        let db = Arc::new(Mutex::new(conn));
        let cas = Arc::new(CasStore::new(dir.path().join("cas")));
        app.manage(AppState {
            db: db.clone(),
            cas: cas.clone(),
            data_dir: dir.path().to_owned(),
            activity_log_path: dir.path().join("activity.log"),
            supervisor: Mutex::new(Supervisor::new()),
            close_to_tray: Arc::new(Mutex::new(false)),
        });
        fs::write(&path, OLD).unwrap();
        let old = snapshot_file(folder_id, &path, NAME, &config, &db, &cas, app.handle(), false, "change").unwrap().unwrap();
        fs::write(&path, CURRENT).unwrap();
        Self { app, dir, path, folder_id, old }
    }

    fn blob(&self, bytes: &[u8]) -> PathBuf {
        let hash = hex::encode(Sha256::digest(bytes));
        self.dir.path().join("cas").join(&hash[..2]).join(&hash[2..4]).join(hash)
    }

    fn save_current(&self) -> repo::Snapshot {
        let state = self.app.state::<AppState>();
        snapshot_file(self.folder_id, &self.path, NAME, &Default::default(), &state.db, &state.cas,
            self.app.handle(), false, "change").unwrap().unwrap()
    }

    fn single(&self, id: i64, protect: bool) -> Result<RewindResult, String> {
        tauri::async_runtime::block_on(rewind_to(id, protect, self.app.handle().clone(), self.app.state()))
    }

    fn bulk(&self, mode: RecoverMode, dry_run: bool) -> BulkRecoverResult {
        self.bulk_with_policy(mode, dry_run, ConflictPolicy::Overwrite)
    }

    fn bulk_with_policy(&self, mode: RecoverMode, dry_run: bool, policy: ConflictPolicy) -> BulkRecoverResult {
        let state = self.app.state::<AppState>();
        let args = BulkRecoverArgs {
            folder_id: self.folder_id,
            mode,
            destination: Some(self.dir.path().to_str().unwrap().into()),
            selected_paths: vec![NAME.into()],
            snapshot_point: SnapshotPoint::Latest,
            ignore_patterns: None,
            include_deleted: None,
            dry_run: Some(dry_run),
            conflict_policy: Some(policy),
            per_file_snapshots: Some([(NAME.into(), self.old.id)].into()),
        };
        run_bulk_recover(args, self.app.handle(), &state.db, &state.cas).unwrap()
    }

    fn assert_protected(&self) {
        let before = fs::read(&self.path).unwrap();
        let result = self.bulk(RecoverMode::Restore, false);
        assert!(fs::read(&self.path).unwrap() == before, "bulk overwrote the current file");
        assert_eq!((result.succeeded, result.bytes_written, result.failed.len()), (0, 0, 1));
        assert!(result.failed[0].error.contains("pre-rewind"));
        let result = self.single(self.old.id, true);
        assert!(fs::read(&self.path).unwrap() == before, "single overwrote the current file");
        assert!(result.unwrap_err().contains("pre-rewind"));
    }
}

#[test]
fn corrupt_single_never_replaces_original_even_without_protection() {
    let c = Case::new();
    fs::write(c.blob(OLD), b"bad\0version").unwrap();
    assert!(super::rewind::preview_diff(c.old.id, true, c.app.state()).is_err());
    for protect in [true, false] {
        let result = c.single(c.old.id, protect);
        assert_eq!(fs::read(&c.path).unwrap(), CURRENT);
        assert!(result.unwrap_err().contains("hash"));
    }
    assert!(!c.blob(CURRENT).exists());
}

#[test]
fn corrupt_bulk_never_replaces_original() {
    let c = Case::new();
    fs::write(c.blob(OLD), b"broken").unwrap();
    let result = c.bulk(RecoverMode::Restore, false);
    assert_eq!(fs::read(&c.path).unwrap(), CURRENT);
    assert_eq!((result.succeeded, result.failed.len()), (0, 1));
    assert!(result.pre_rewind_snapshot_ids.is_empty());
}

#[test]
fn valid_zstd_frame_with_wrong_content_fails_preview_and_export() {
    let c = Case::new();
    fs::write(c.blob(OLD).with_extension("zst"), zstd::encode_all(&b"wrong"[..], 3).unwrap()).unwrap();
    let destination = c.dir.path().join(NAME);
    fs::write(&destination, CURRENT).unwrap();
    for dry_run in [true, false] {
        let r = c.bulk(RecoverMode::Export, dry_run);
        assert_eq!(fs::read(&destination).unwrap(), CURRENT);
        assert_eq!((r.succeeded, r.bytes_written, r.failed.len()), (0, 0, 1));
        if dry_run {
            assert_eq!(r.preview.unwrap()[0].skip_reason.as_ref(), Some(&r.failed[0].error));
        }
    }
}

#[test]
fn protection_io_error_blocks_both_paths() {
    let c = Case::new();
    let blob = c.blob(CURRENT);
    let hash = blob.file_name().unwrap().to_str().unwrap();
    fs::create_dir_all(blob.with_file_name(format!(".tmp.{}", &hash[..16]))).unwrap();
    c.assert_protected();
}

#[test]
fn size_skip_blocks_restore_but_allows_export_and_explicit_opt_out() {
    let c = Case::new();
    let state = c.app.state::<AppState>();
    let large = vec![0; 1024 * 1024 + 1];
    fs::write(&c.path, &large).unwrap();
    let config = FolderConfig { binary_max_mb: 1, ..Default::default() };
    repo::update_folder_config(&state.db.lock().unwrap(), c.folder_id, &config).unwrap();
    c.assert_protected();
    assert_eq!(c.bulk(RecoverMode::Restore, true).failed.len(), 1);
    assert_eq!(c.bulk(RecoverMode::Export, false).succeeded, 1);
    assert_eq!(fs::read(c.dir.path().join(NAME)).unwrap(), OLD);
    assert!(fs::read(&c.path).unwrap() == large);
    assert!(c.single(c.old.id, false).unwrap().pre_rewind_snapshot_id.is_none());
    assert_eq!(fs::read(&c.path).unwrap(), OLD);
}

#[test]
fn mismatched_file_pin_never_counts_as_a_success() {
    let c = Case::new();
    let state = c.app.state::<AppState>();
    let other = repo::upsert_file(&state.db.lock().unwrap(), c.folder_id, "other", false, None, 0).unwrap();
    state.db.lock().unwrap().execute("UPDATE snapshots SET file_id=? WHERE id=?",
        rusqlite::params![other.id, c.old.id]).unwrap();
    for dry_run in [true, false] {
        let r = c.bulk(RecoverMode::Restore, dry_run);
        assert_eq!((r.succeeded, r.bytes_written, r.failed.len()), (0, 0, 1));
        assert_eq!(fs::read(&c.path).unwrap(), CURRENT);
    }
}

#[test]
fn missing_snapshot_object_blocks_restore_and_preview() {
    let c = Case::new();
    fs::remove_file(c.blob(OLD)).unwrap();
    for dry_run in [true, false] {
        let r = c.bulk(RecoverMode::Restore, dry_run);
        assert_eq!((r.succeeded, r.bytes_written, r.failed.len()), (0, 0, 1));
        assert_eq!(fs::read(&c.path).unwrap(), CURRENT);
    }
    assert!(c.single(c.old.id, true).is_err());
    assert_eq!(fs::read(&c.path).unwrap(), CURRENT);
    assert!(!c.blob(CURRENT).exists());
}

#[test]
fn current_hash_without_recoverable_snapshot_is_insufficient() {
    let c = Case::new();
    let saved = c.save_current();
    fs::remove_file(c.blob(CURRENT)).unwrap();
    assert_eq!(c.bulk(RecoverMode::Restore, true).failed.len(), 1);
    c.assert_protected();
    fs::write(c.blob(CURRENT), b"damaged").unwrap();
    c.assert_protected();
    fs::write(c.blob(CURRENT), CURRENT).unwrap();
    let state = c.app.state::<AppState>();
    repo::delete_snapshot(&state.db.lock().unwrap(), saved.id).unwrap();
    c.assert_protected();
}

#[test]
fn corrupt_deduplicated_object_invalidates_new_backup() {
    let c = Case::new();
    fs::create_dir_all(c.blob(CURRENT).parent().unwrap()).unwrap();
    fs::write(c.blob(CURRENT), b"damaged").unwrap();
    assert_eq!(c.bulk(RecoverMode::Restore, true).failed.len(), 1);
    c.assert_protected();
    let state = c.app.state::<AppState>();
    assert_eq!(repo::count_snapshots(&state.db.lock().unwrap(), c.old.file_id).unwrap(), 1);
}

#[test]
fn size_skip_with_verified_existing_backup_can_restore() {
    let c = Case::new();
    let saved = c.save_current();
    let state = c.app.state::<AppState>();
    let config = FolderConfig { binary_max_mb: 0, ..Default::default() };
    repo::update_folder_config(&state.db.lock().unwrap(), c.folder_id, &config).unwrap();
    assert_eq!(c.bulk(RecoverMode::Restore, true).succeeded, 1);
    assert_eq!(fs::read(&c.path).unwrap(), CURRENT);
    assert_eq!(c.bulk(RecoverMode::Restore, false).succeeded, 1);
    assert_eq!(fs::read(&c.path).unwrap(), OLD);
    c.single(saved.id, true).unwrap();
    assert_eq!(fs::read(&c.path).unwrap(), CURRENT);
    assert_eq!(repo::count_snapshots(&state.db.lock().unwrap(), c.old.file_id).unwrap(), 2);
}

#[test]
fn missing_file_can_be_recreated_without_backup() {
    let c = Case::new();
    fs::remove_file(&c.path).unwrap();
    assert!(c.single(c.old.id, true).unwrap().pre_rewind_snapshot_id.is_none());
    assert_eq!(fs::read(&c.path).unwrap(), OLD);
    fs::remove_file(&c.path).unwrap();
    assert_eq!(c.bulk(RecoverMode::Restore, false).succeeded, 1);
    assert_eq!(fs::read(&c.path).unwrap(), OLD);
}

#[test]
fn export_skip_matches_preview_and_preserves_probe_name() {
    let c = Case::new();
    let dest = c.dir.path().join(NAME);
    let probe = c.dir.path().join(".zftm_probe");
    fs::write(&dest, CURRENT).unwrap();
    fs::write(&probe, b"keep").unwrap();
    for dry_run in [true, false] {
        let r = c.bulk_with_policy(RecoverMode::Export, dry_run, ConflictPolicy::Skip);
        assert_eq!((r.skipped, r.succeeded, r.bytes_written), (1, 0, 0));
        if dry_run {
            assert!(r.preview.unwrap()[0].skip_reason.is_some());
        }
        assert_eq!(fs::read(&dest).unwrap(), CURRENT);
        assert_eq!(fs::read(&probe).unwrap(), b"keep");
    }
}

#[test]
fn legacy_restore_cannot_write_into_protected_storage() {
    let c = Case::new();
    crate::watcher::ignore::protect_path(c.path.parent().unwrap());
    assert!(c.single(c.old.id, false).is_err());
    assert_eq!(fs::read(&c.path).unwrap(), CURRENT);
    assert!(!c.path.parent().unwrap().join(".zftm_probe").exists());
    assert!(crate::util::fs::check_restore_path(&c.path).is_err());
}

#[test]
fn restore_and_undo_with_new_or_existing_backup() {
    for bulk in [false, true] {
        let c = Case::new();
        let id = if bulk {
            c.bulk(RecoverMode::Restore, false).pre_rewind_snapshot_ids[0]
        } else {
            c.single(c.old.id, true).unwrap().pre_rewind_snapshot_id.unwrap()
        };
        assert_eq!(fs::read(&c.path).unwrap(), OLD);
        c.single(id, true).unwrap();
        assert_eq!(fs::read(&c.path).unwrap(), CURRENT);
        assert_eq!(c.bulk(RecoverMode::Restore, false).succeeded, 1);
        assert_eq!(fs::read(&c.path).unwrap(), OLD);
    }
}
