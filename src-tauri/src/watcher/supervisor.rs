use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::Duration;
use notify::{RecursiveMode, Watcher};
use notify_debouncer_full::{new_debouncer, DebounceEventResult, Debouncer, FileIdMap};
use rusqlite::Connection;
use crate::snapshot::hasher;
use tauri::{AppHandle, Emitter, Manager, Runtime};
use crate::config::{BackupTrigger, FolderConfig};
use crate::db::repo::{self, Snapshot};
use crate::error::AppError;
use crate::events::{
    emit_error, emit_snapshot_created, emit_snapshot_skipped,
    ErrorOccurred, SnapshotCreated, SnapshotSkipped,
};
use crate::snapshot::{binary, retention};
use crate::store::cas::CasStore;
use crate::watcher::ignore::{self, IgnoreMatcher};
use crate::rename;

// Own the native watch separately from the worker, which may be waiting
// for SQLite. A replacement closes the old handle before registering.
type WatchSlot = Arc<Mutex<Option<Debouncer<notify::RecommendedWatcher, FileIdMap>>>>;

// Include queued jobs. A stop request only signals workers. Pause and
// shutdown must also observe them leaving their last filesystem operation.
type Worker = std::sync::OnceLock<std::thread::ThreadId>;
type Lease = std::sync::Weak<Worker>;
#[derive(Default)]
pub(crate) struct Drain(Vec<Lease>);

impl Drain {
    pub(crate) fn wait(&self, caller: std::thread::ThreadId) {
        // A synchronous progress listener can request pause on the watcher
        // itself. It is already at a checkpoint and must not wait on itself.
        while self.0.iter().filter_map(Lease::upgrade).any(|job| job.get() != Some(&caller)) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

pub struct Supervisor {
    workers: HashMap<i64, Vec<Lease>>,
    watches: HashMap<i64, WatchSlot>,
    closing: bool,

    stop_flags: HashMap<i64, Arc<AtomicBool>>,
    recoveries: HashMap<i64, std::sync::Weak<()>>,
    // A one-use confirmation belongs to this watch generation only.
    pub(crate) trash_previews: HashMap<i64, (String, Vec<u8>)>,
}

impl Supervisor {
    pub fn new() -> Self {
        Self { workers: HashMap::new(), closing: false, watches: HashMap::new(), stop_flags: HashMap::new(), trash_previews: HashMap::new(), recoveries: HashMap::new() }
    }

    // File recovery and export release the DB between reads and writes.
    // Keep an operation alive even if its IPC caller leaves the page.
    pub(crate) fn begin_recovery(&mut self, id: i64) -> Result<Arc<()>, String> {
        self.accepting()?;
        self.trash_previews.remove(&id);
        self.recoveries.retain(|_, token| token.strong_count() > 0);
        let entry = self.recoveries.entry(id).or_default();
        let lease = entry.upgrade().unwrap_or_default();
        *entry = Arc::downgrade(&lease);
        Ok(lease)
    }

    pub(crate) fn recovering(&self, id: i64) -> bool {
        self.recoveries.get(&id).is_some_and(|token| token.strong_count() > 0)
    }

    // Manual requests join this registration before entering the blocking queue.
    // Paused folders may have no worker, but still need a cancellable generation.
    // The caller holds supervisor then DB and has verified the folder is active.
    pub(crate) fn manual_token(&mut self, folder_id: i64) -> Arc<AtomicBool> {
        if self.closing { return Arc::new(AtomicBool::new(true)); }
        Arc::clone(self.stop_flags.entry(folder_id).or_default())
    }

    pub(crate) fn track(&mut self, id: i64) -> Arc<Worker> {
        self.workers.retain(|_, jobs| {
            jobs.retain(|job| job.strong_count() > 0);
            !jobs.is_empty()
        });
        let job = Arc::new(Worker::new());
        self.workers.entry(id).or_default().push(Arc::downgrade(&job));
        job
    }

    pub(crate) fn drain(&self, id: i64) -> Drain {
        Drain(self.workers.get(&id).cloned().unwrap_or_default())
    }

    pub(crate) fn running(&self, id: i64) -> bool {
        self.workers.get(&id).is_some_and(|jobs| jobs.iter().any(|j| j.strong_count() > 0))
    }

    pub(crate) fn registration(&self, id: i64) -> Option<&Arc<AtomicBool>> {
        self.stop_flags.get(&id)
    }

    pub fn start_folder<R: Runtime>(
        &mut self,
        folder_id: i64,
        path: PathBuf,
        config: FolderConfig,
        db: Arc<Mutex<Connection>>,
        cas: Arc<CasStore>,
        app: AppHandle<R>,
    ) -> Arc<AtomicBool> {
        self.start_folder_on_add(folder_id, path, config, db, cas, app, false)
    }

    pub fn start_folder_on_add<R: Runtime>(
        &mut self,
        folder_id: i64,
        path: PathBuf,
        config: FolderConfig,
        db: Arc<Mutex<Connection>>,
        cas: Arc<CasStore>,
        app: AppHandle<R>,
        first_add: bool,
    ) -> Arc<AtomicBool> {
        self.register(folder_id, path, config, db, cas, app, first_add, None)
    }

    // Restore waits for OS registration before committing the DB change.
    // The worker signals before acquiring the DB lock to publish any history.
    pub(crate) fn register<R: Runtime>(
        &mut self,
        folder_id: i64,
        path: PathBuf,
        config: FolderConfig,
        db: Arc<Mutex<Connection>>,
        cas: Arc<CasStore>,
        app: AppHandle<R>,
        first_add: bool,
        mut ready: Option<std::sync::mpsc::Sender<()>>,
    ) -> Arc<AtomicBool> {
        if self.closing { return Arc::new(AtomicBool::new(true)); }
        self.stop_folder(folder_id);

        let stop = Arc::new(AtomicBool::new(false));
        self.stop_flags.insert(folder_id, Arc::clone(&stop));


        let should_watch = !matches!(config.trigger, BackupTrigger::Manual);
        if should_watch {
            let watch = WatchSlot::default();
            self.watches.insert(folder_id, watch.clone());
            let s = Arc::clone(&stop);
            let db2 = Arc::clone(&db);
            let cas2 = Arc::clone(&cas);
            let app2 = app.clone();
            let path2 = path.clone();
            let cfg2 = config.clone();

            let job = self.track(folder_id);
            std::thread::spawn(move || {
                let _ = job.set(std::thread::current().id());
                let mut attempt = 0u32;
                loop {
                    if s.load(Ordering::Relaxed) { break; }
                    if attempt > 0 {
                        let backoff = Duration::from_secs(5u64 * 2u64.saturating_pow(attempt.min(4) - 1));
                        let mut waited = Duration::ZERO;
                        while waited < backoff && !s.load(Ordering::Relaxed) {
                            std::thread::sleep(Duration::from_millis(50));
                            waited += Duration::from_millis(50);
                        }
                        if s.load(Ordering::Relaxed) { break; }
                        tracing::warn!("Restarting watcher for folder {folder_id} (attempt {attempt})");
                        let _ = app2.emit("watcher:restarted", serde_json::json!({ "folderId": folder_id }));
                    }
                    run_watcher_thread(folder_id, path2.clone(), cfg2.clone(), db2.clone(), cas2.clone(), app2.clone(), Arc::clone(&s), first_add && attempt == 0, ready.take(), &watch);
                    let native = watch.lock().unwrap_or_else(|e| e.into_inner()).take();
                    if let Some(native) = native { native.stop(); }
                    if !s.load(Ordering::Relaxed) {
                        if let Ok(conn) = db2.lock() {
                            if !s.load(Ordering::Relaxed) {
                                if let Err(e) = super::scan::unavailable(&conn, folder_id, &app2) {
                                    tracing::warn!("Failed to record watcher interruption: {e}");
                                }
                            }
                        }
                    }
                    attempt += 1;
                    if s.load(Ordering::Relaxed) { break; }
                }
            });
        }


        let interval_mins = match &config.trigger {
            BackupTrigger::Interval { minutes } => Some(*minutes as u64),
            BackupTrigger::Hybrid { interval_minutes, .. } => Some(*interval_minutes as u64),
            _ => None,
        };

        if let Some(mins) = interval_mins {
            let s = Arc::clone(&stop);
            let db3 = Arc::clone(&db);
            let cas3 = Arc::clone(&cas);
            let app3 = app.clone();
            let path3 = path.clone();
            let cfg3 = config.clone();
            let job = self.track(folder_id);
            std::thread::spawn(move || {
                let _ = job.set(std::thread::current().id());
                run_interval_thread(folder_id, path3, cfg3, db3, cas3, app3, s, mins);
            });
        }
        stop
    }

    // Pause drains the worker outside the lifecycle locks. Let that worker
    // close and join its debouncer, including a registration still in flight.
    pub(crate) fn pause_folder(&mut self, id: i64) {
        self.watches.remove(&id);
        self.stop_folder(id);
    }

    pub fn stop_folder(&mut self, folder_id: i64) {
        self.trash_previews.remove(&folder_id);
        if let Some(flag) = self.stop_flags.remove(&folder_id) {
            flag.store(true, Ordering::Relaxed);
        }
        if let Some(slot) = self.watches.remove(&folder_id) {
            slot.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
    }

    pub(crate) fn accepting(&self) -> Result<(), String> {
        if self.closing { Err("TimeFold is closing".into()) } else { Ok(()) }
    }

    #[cfg(windows)]
    pub(crate) fn shutdown(&mut self) -> Result<(), String> {
        self.closing = true;
        for flag in self.stop_flags.values() {
            flag.store(true, Ordering::Relaxed);
        }
        // A watch can be registering on a slow volume. Do not block the
        // shutdown deadline on this mutex or abandon a recovery between writes.
        if self.workers.keys().any(|id| self.running(*id)) {
            return Err("Finishing folder scan".into());
        }
        self.stop_all();
        if self.recoveries.values().any(|lease| lease.strong_count() > 0) {
            return Err("File recovery in progress".into());
        }
        Ok(())
    }

    pub fn stop_all(&mut self) {
        for flag in self.stop_flags.values() {
            flag.store(true, Ordering::Relaxed);
        }
        for (_, slot) in self.watches.drain() {
            slot.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
        self.stop_flags.clear();
        self.trash_previews.clear();
    }
}

impl Default for Supervisor {
    fn default() -> Self { Self::new() }
}


fn run_watcher_thread<R: Runtime>(
    folder_id: i64,
    path: PathBuf,
    config: FolderConfig,
    db: Arc<Mutex<Connection>>,
    cas: Arc<CasStore>,
    app: AppHandle<R>,
    stop: Arc<AtomicBool>,
    first_add: bool,
    ready: Option<std::sync::mpsc::Sender<()>>,
    watch: &WatchSlot,
) {
    let debounce_ms = config.debounce_ms.unwrap_or_else(|| match &config.trigger {
        BackupTrigger::Hybrid { debounce_secs, .. } => *debounce_secs * 1000,
        _ => 2000,
    }) as u64;

    if stop.load(Ordering::Relaxed) { return; }
    let (event_tx, event_rx) = std::sync::mpsc::channel::<DebounceEventResult>();
    let mut debouncer = match new_debouncer(
        Duration::from_millis(debounce_ms),
        Some(Duration::from_millis((debounce_ms / 4).min(100))),
        move |result: DebounceEventResult| { let _ = event_tx.send(result); },
    ) {
        Ok(d) => d,
        Err(e) => {
            emit_error(&app, ErrorOccurred {
                code: "WATCHER_INIT".into(),
                message: e.to_string(),
                context: format!("folder_id={folder_id}"),
            });
            return;
        }
    };

    let mut slot = watch.lock().unwrap_or_else(|e| e.into_inner());
    if stop.load(Ordering::Relaxed) { debouncer.stop(); return; }
    if let Err(e) = debouncer.watcher().watch(&path, RecursiveMode::Recursive) {
        debouncer.stop();
        emit_error(&app, ErrorOccurred {
            code: "WATCHER_START".into(),
            message: e.to_string(),
            context: format!("folder_id={folder_id}"),
        });
        return;
    }

    *slot = Some(debouncer);
    drop(slot);
    if let Some(ready) = ready {
        if ready.send(()).is_err() { return; }
    }
    let Ok(ignore_matcher) = IgnoreMatcher::checked(&path, &config.ignore_globs) else {
        emit_error(&app, ErrorOccurred {
            code: "WATCHER_FILTER".into(), message: "Invalid file filter".into(),
            context: format!("folder_id={folder_id}"),
        });
        return;
    };
    tracing::info!("Watcher started for folder {folder_id} at {path:?}");
    automatic_point(folder_id, scan_source(first_add), &db, &cas, &app, &stop);

    // Queue live events during reconciliation. Never publish an older read
    // over a newer notification from the same registration.
    for pass in 0..2 {
        if stop.load(Ordering::Relaxed) { return; }
        match super::scan::run(folder_id, &path, &config, &db, &cas, &app, first_add && pass == 0, &stop, false) {
            Ok(()) => break,
            Err(_) if stop.load(Ordering::Relaxed) => return,
            Err(e) if pass == 0 => tracing::warn!("Retrying interrupted scan for folder {folder_id}: {e}"),
            Err(e) => emit_error(&app, ErrorOccurred {
                code: "FILE_SCAN".into(), message: e.to_string(), context: format!("folder_id={folder_id}"),
            }),
        }
    }

    while !stop.load(Ordering::Relaxed) {
        match event_rx.recv_timeout(Duration::from_millis(75)) {
            Ok(Ok(events)) => {
                let changed = events.iter().any(|e| !matches!(e.event.kind, notify::EventKind::Access(_))
                    && e.event.paths.iter().any(|p| !ignore_matcher.is_ignored(p,p.is_dir()) && !crate::util::fs::is_temp_file(p)));
                for event in events {
                    if stop.load(Ordering::Relaxed) { break; }
                    handle_event(folder_id, &path, &event, &config, &db, &cas, &app, &ignore_matcher, &stop);
                }
                if changed && !stop.load(Ordering::Relaxed) && !matches!(config.trigger, BackupTrigger::Interval { .. }) {
                    automatic_point(folder_id, "change", &db, &cas, &app, &stop);
                }
            }
            Ok(Err(errs)) => {
                for e in errs { tracing::warn!("Watcher error: {e:?}"); }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    tracing::info!("Watcher stopped for folder {folder_id}");
}


fn automatic_point<R: Runtime>(
    folder_id: i64,
    source: &str,
    db: &Mutex<Connection>,
    cas: &CasStore,
    app: &AppHandle<R>,
    stop: &AtomicBool,
) {
    use crate::snapshot::folder::{capture_until, CaptureDb};
    let result = capture_until(
        CaptureDb::Shared(db), cas, folder_id, source, None, || {}, || stop.load(Ordering::Relaxed),
    );
    if stop.load(Ordering::Relaxed) { return; }
    match result {
        Ok(Some(_)) => {
            let _ = app.emit("folder:point", folder_id);
        }
        Ok(None) => {}
        Err(e) => emit_error(
            app,
            ErrorOccurred {
                code: "FOLDER_SNAPSHOT".into(),
                message: e.to_string(),
                context: format!("folder_id={folder_id}"),
            },
        ),
    }
}

fn run_interval_thread<R: Runtime>(
    folder_id: i64,
    path: PathBuf,
    config: FolderConfig,
    db: Arc<Mutex<Connection>>,
    cas: Arc<CasStore>,
    app: AppHandle<R>,
    stop: Arc<AtomicBool>,
    interval_mins: u64,
) {
    let tick = Duration::from_secs(interval_mins * 60);
    tracing::info!("Interval watcher ({interval_mins}min) started for folder {folder_id}");


    let mut elapsed = Duration::ZERO;
    while !stop.load(Ordering::Relaxed) {
        for _ in 0..50 {
            if stop.load(Ordering::Relaxed) { return; }
            std::thread::sleep(Duration::from_millis(100));
        }
        elapsed += Duration::from_secs(5);

        if elapsed >= tick {
            elapsed = Duration::ZERO;
            if stop.load(Ordering::Relaxed) { break; }
            run_interval_scan(folder_id, &path, &config, &db, &cas, &app, &stop);
        }
    }
    tracing::info!("Interval watcher stopped for folder {folder_id}");
}

fn run_interval_scan<R: Runtime>(
    folder_id: i64,
    root: &std::path::Path,
    config: &FolderConfig,
    db: &Arc<Mutex<Connection>>,
    cas: &Arc<CasStore>,
    app: &AppHandle<R>,
    stop: &AtomicBool,
) {
    let Ok(ignore_matcher) = IgnoreMatcher::checked(root, &config.ignore_globs) else { return };
    let entries = match collect_files(root, &ignore_matcher, config.max_depth, stop) {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!("Interval scan failed to collect files: {e}");
            return;
        }
    };

    for abs_path in entries {
        if stop.load(Ordering::Relaxed) { return; }
        let rel_path = match abs_path.strip_prefix(root) {
            Ok(r) => r.to_string_lossy().replace('\\', "/"),
            Err(_) => continue,
        };


        let skip = {
            match db.lock() {
                Ok(conn) => {
                    match repo::get_file_by_path(&conn, folder_id, &rel_path) {
                        Ok(Some(f)) => {

                            match hasher::hash_until(&abs_path, &|| stop.load(Ordering::Relaxed)) {
                                Ok(h) => f.current_hash.as_deref() == Some(&h),
                                Err(_) => true,
                            }
                        }
                        _ => false,
                    }
                }
                Err(_) => true,
            }
        };

        if !skip {
            if let Err(e) = snapshot_file_inner(folder_id, &abs_path, &rel_path, config, db, cas, app, false, "interval", false, None, stop) {
                tracing::debug!("Interval snapshot error for {rel_path}: {e}");
            }
        }
    }
    automatic_point(folder_id, "interval", db, cas, app, stop);
}


fn handle_event<R: Runtime>(
    folder_id: i64,
    root: &std::path::Path,
    event: &notify_debouncer_full::DebouncedEvent,
    config: &FolderConfig,
    db: &Arc<Mutex<Connection>>,
    cas: &Arc<CasStore>,
    app: &AppHandle<R>,
    ignore_matcher: &IgnoreMatcher,
    stop: &AtomicBool,
) {
    use notify::EventKind::*;
    for abs_path in &event.event.paths {
        if abs_path.is_dir() || crate::util::fs::is_temp_file(abs_path) { continue; }
        if abs_path.ancestors().take_while(|p| p.starts_with(root))
            .any(|p| p.exists() && crate::snapshot::folder::plain(p).is_err()) { continue; }
        let rel_path = match abs_path.strip_prefix(root) {
            Ok(r) => r.to_string_lossy().replace('\\', "/"),
            Err(_) => continue,
        };
        if ignore_matcher.is_ignored(abs_path, false)
            || config.max_depth.is_some_and(|d| rel_path.split('/').count() > d as usize) { continue; }
        match &event.event.kind {
            Create(_) | Modify(_) => {
                if let Err(e) = snapshot_file_inner(folder_id, abs_path, &rel_path, config, db, cas, app, true, "change", false, None, stop) {
                    tracing::warn!("snapshot error for {rel_path}: {e}");
                }
            }
            Remove(_) => {


                if abs_path.try_exists().unwrap_or(true) {
                    if let Err(e) = snapshot_file_inner(folder_id, abs_path, &rel_path, config, db, cas, app, false, "change", false, None, stop) {
                        tracing::warn!("snapshot error for {rel_path}: {e}");
                    }
                    continue;
                }
                if let Ok(conn) = db.lock() {
                    if stop.load(Ordering::Relaxed) { return; }
                    if !super::scan::confirmed_missing(root, &rel_path).unwrap_or(false) { continue; }
                    if let Ok(Some(file)) = repo::get_file_by_path(&conn, folder_id, &rel_path) {
                        let now = now_unix();
                        let _ = repo::mark_file_deleted(&conn, file.id, now);
                        let _ = repo::log_activity(&conn, folder_id, now, "file_deleted", Some(&rel_path), None, None);
                        append_activity_log(app, "file_deleted", Some(&rel_path), None);
                        let _ = app.emit("file:deleted", serde_json::json!({
                            "folderId": folder_id,
                            "fileId": file.id,
                            "relPath": rel_path,
                        }));
                    }
                }
            }
            _ => {}
        }
    }
}


pub fn snapshot_file<R: Runtime>(
    folder_id: i64,
    abs_path: &std::path::Path,
    rel_path: &str,
    config: &FolderConfig,
    db: &Arc<Mutex<Connection>>,
    cas: &Arc<CasStore>,
    app: &AppHandle<R>,
    check_rename: bool,
    source: &str,
) -> Result<Option<Snapshot>, AppError> {
    snapshot_file_inner(folder_id, abs_path, rel_path, config, db, cas, app, check_rename, source, false, None, &AtomicBool::new(false))
}

pub(crate) fn size_skip_reason(config: &FolderConfig, is_binary: bool, file_size: u64) -> Option<String> {
    let (kind, max_mb) = if is_binary {
        ("binary", config.binary_max_mb)
    } else {
        ("text", config.skip_files_larger_than_mb?)
    };
    (file_size > max_mb.saturating_mul(1024 * 1024)).then(|| format!("{kind} file exceeds {max_mb}MB cap"))
}

pub(crate) fn snapshot_file_inner<R: Runtime>(
    folder_id: i64,
    abs_path: &std::path::Path,
    rel_path: &str,
    config: &FolderConfig,
    db: &Arc<Mutex<Connection>>,
    cas: &Arc<CasStore>,
    app: &AppHandle<R>,
    check_rename: bool,
    source: &str,
    silent: bool,
    manual_request: Option<(i64, Option<&str>)>,
    stop: &AtomicBool,
) -> Result<Option<Snapshot>, AppError> {
    if stop.load(Ordering::Relaxed) || !abs_path.try_exists()? {
        return Ok(None);
    }

    if ignore::is_protected(&ignore::strip_verbatim(abs_path.canonicalize()?)) {
        return Ok(None);
    }
    let metadata = abs_path.metadata()?;
    let file_size = metadata.len();
    let last_modified = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);

    let is_binary = binary::is_binary_file(abs_path)?;

    if let Some(reason) = size_skip_reason(config, is_binary, file_size) {
        if !silent {
            emit_snapshot_skipped(app, SnapshotSkipped {
                folder_id,
                rel_path: rel_path.to_string(),
                reason,
            });
        }
        return Ok(None);
    }

    let cancelled = || stop.load(Ordering::Relaxed);
    let (data, hash) = hasher::read_until(abs_path, &cancelled)?;
    let automatic = source != "manual" && source != "pre-rewind";

    let lock = || db.lock().map_err(|_| AppError::Other("db lock poisoned".into()));
    // A folder point normally stored this object already. Verify it and
    // re-read the source without excluding other projects. On intervening
    // writes fall back to the original under-lock source check. GC also
    // invalidates any cached verification, even if a delete later failed.
    let changes = |conn: &Connection| conn.query_row("SELECT total_changes()", [], |r| r.get::<_, i64>(0));
    let epoch = cas.removals();
    let checked_blob = silent && cas.exists(&hash);
    if checked_blob { cas.verify_until(&hash, file_size, &cancelled)?; }
    let before = if silent && automatic {
        let count = changes(&*lock()?)?;
        if file_size != data.len() as u64 || hasher::hash_until(abs_path, &cancelled)? != hash {
            return Err(AppError::Other("File changed during scan".into()));
        }
        Some(count)
    } else { None };
    let conn = lock()?;
    let checked_blob = checked_blob && epoch == cas.removals();
    let checked_source = before.is_some() && before == Some(changes(&conn)?);

    // Check this watch's token under the same lock as publication. An old
    // worker must never write under the new configuration after a quick re-add.
    if stop.load(Ordering::Relaxed) { return Ok(None); }
    let folder = repo::get_folder(&conn, folder_id)?
        .filter(|f| f.deleted_at.is_none())
        .ok_or_else(|| AppError::NotFound(format!("folder {folder_id}")))?;
    // An explicitly requested safety copy before restore remains available.
    if (!folder.active && source != "pre-rewind") || (folder.paused && automatic) {
        return Ok(None);
    }
    // The scan reads outside the DB lock. Validate the bytes again before
    // deduplication or pruning, including same-size, same-mtime edits.
    if automatic && !checked_source && (data.len() as u64 != file_size || hasher::hash_until(abs_path, &cancelled)? != hash) {
        return Err(AppError::Other("File changed during scan".into()));
    }
    let existing = repo::get_file_by_path(&conn, folder_id, rel_path)?;
    if let Some((id, _)) = manual_request {
        if source != "manual" || existing.as_ref().map(|f| f.id) != Some(id)
            || hasher::hash_until(abs_path, &cancelled)? != hash {
            return Err(AppError::Other("Folder changed during operation".into()));
        }
        if existing.as_ref().and_then(|f| f.current_hash.as_ref()) == Some(&hash)
            && repo::snapshot_id_for_hash(&conn, id, &hash)?.is_some() {
            cas.get_verified(&hash)?;
            return Err(AppError::Other("No file changes".into()));
        }
    }
    if let Some(f) = &existing {
        if f.current_hash.as_deref() == Some(&hash) && source != "manual" {
            // A files row can outlive its last version. Only a verified,
            // recoverable version counts as a successful scan.
            // Rewind can set current_hash to an older saved version.
            let saved = if silent {
                match repo::snapshot_id_for_hash(&conn, f.id, &hash)? {
                    Some(id) => repo::get_snapshot(&conn, id)?,
                    None => None,
                }
            } else { None };
            if !silent || saved.is_some() {
                if silent && !checked_blob { cas.verify_until(&hash, file_size, &cancelled)?; }
                if repo::revive_file(&conn, f.id)? {
                    emit_file_restored(app, folder_id, f.id, rel_path);
                }
                return Ok(saved);
            }
        }
        if f.no_auto_snapshot && automatic {
            if let Ok(true) = repo::revive_file(&conn, f.id) {
                emit_file_restored(app, folder_id, f.id, rel_path);
            }
            if !silent {
                emit_snapshot_skipped(app, SnapshotSkipped {
                    folder_id,
                    rel_path: rel_path.to_string(),
                    reason: "manual-only mode".to_string(),
                });
            }
            return Ok(None);
        }

        if let Some(min_secs) = config.min_snapshot_interval_secs {
            if automatic {
                if let Ok(Some(latest)) = repo::get_latest_snapshot(&conn, f.id) {
                    let elapsed_secs = (now_unix() - latest.created_at) / 1000;
                    if elapsed_secs < min_secs as i64 {
                        return Ok(None);
                    }
                }
            }
        }
    }

    let in_paused_dir = existing.is_none() && automatic && repo::path_paused(&conn, folder_id, rel_path, false)?;

    if check_rename {
        let root = Path::new(&folder.path);
        if let Ok(true) = rename::detect_and_handle(&conn, app, folder_id, root, rel_path, &hash) {
            if in_paused_dir {
                if let Some(moved) = repo::get_file_by_path(&conn, folder_id, rel_path)? {
                    repo::set_file_override(&conn, moved.id, true)?;
                }
            }
            return Ok(None);
        }
    }

    if in_paused_dir {
        let file = repo::insert_paused_file(&conn, folder_id, rel_path, is_binary, last_modified)?;
        emit_file_restored(app, folder_id, file.id, rel_path);
        if !silent {
            emit_snapshot_skipped(app, SnapshotSkipped {
                folder_id,
                rel_path: rel_path.to_string(),
                reason: "manual-only mode".to_string(),
            });
        }
        return Ok(None);
    }

    let compress = config.compression_enabled.unwrap_or(false);
    if manual_request.is_some() || automatic {
        // If saving the note or retaining the new row fails, GC can still
        // reclaim a newly written object after the transaction rolls back.
        conn.execute("INSERT OR IGNORE INTO cas_refs(content_hash,size_bytes,ref_count) VALUES (?,?,0)",
            rusqlite::params![hash,file_size])?;
    }
    if !checked_blob { cas.put_until(&data, compress, &cancelled)?; }
    if (silent && !checked_blob) || source == "pre-rewind" || manual_request.is_some() {
        // A deduplicated put may have reused a corrupt object. Check it before
        // recording a backup or pruning any of the file's existing history.
        cas.verify_until(&hash, file_size, &cancelled)?;
    }
    if cancelled() { return Ok(None); }

    let tx = conn.unchecked_transaction()?;
    let file = repo::upsert_file(&tx, folder_id, rel_path, is_binary, Some(&hash), last_modified)?;

    let prev_size = repo::get_latest_snapshot(&tx, file.id)?
        .map(|s| s.size_bytes)
        .unwrap_or(0);
    let delta = file_size as i64 - prev_size;

    repo::increment_cas_ref(&tx, &hash, file_size as i64)?;
    let mut snap = repo::insert_snapshot(&tx, file.id, &hash, file_size as i64, delta, source)?;
    if let Some(note) = manual_request.and_then(|(_, note)| note).map(str::trim).filter(|s| !s.is_empty()) {
        repo::set_snapshot_note(&tx, snap.id, Some(note))?;
        snap.note = Some(note.to_owned());
    }
    if folder.active {
        // Restore safety copies are explicitly allowed while archived. If the
        // folder was re-added in the meantime, never prune with a stale policy.
        let rule = if source == "pre-rewind" { &folder.config.retention } else { &config.retention };
        retention::enforce(&tx, cas, file.id, rule)?;
    }
    if (silent || manual_request.is_some()) && repo::get_snapshot(&tx, snap.id)?.is_none() {
        return Err(AppError::Other("No snapshot created".into()));
    }
    if cancelled() { return Ok(None); }
    tx.commit()?;

    if !silent {
        emit_snapshot_created(app, SnapshotCreated {
            folder_id,
            file_id: file.id,
            snapshot_id: snap.id,
        });
        let _ = repo::log_activity(&conn, folder_id, now_unix(), "snapshot_created", Some(rel_path), Some(source), Some(snap.id));
        append_activity_log(app, "snapshot_created", Some(rel_path), Some(source));


        if let Ok(Some(cap_mb)) = repo::get_setting(&conn, "global_size_cap_mb")
            .map(|v| v.and_then(|s| s.parse::<u64>().ok()))
        {
            let cap_bytes = cap_mb * 1024 * 1024;
            let used_bytes = cas.estimate_size_bytes();
            let percent = (used_bytes * 100 / cap_bytes.max(1)).min(255) as u8;
            if percent >= 90 {
                crate::events::emit_storage_warning(app, crate::events::StorageWarning {
                    used_bytes,
                    cap_bytes,
                    percent,
                });
            }
        }
    }

    Ok(Some(snap))
}


// Only the original add owns this source, even if a restart races enumeration.
pub(super) fn scan_source(first_add: bool) -> &'static str {
    if first_add { "first-scan" } else { "change" }
}

pub fn initial_scan<R: Runtime>(
    folder_id: i64,
    root: &Path,
    config: &FolderConfig,
    db: &Arc<Mutex<Connection>>,
    cas: &Arc<CasStore>,
    app: &AppHandle<R>,
    stop: &AtomicBool,
) -> Result<(), AppError> {
    scan_on_add(folder_id, root, config, db, cas, app, true, stop)
}

pub fn scan_on_add<R: Runtime>(
    folder_id: i64,
    root: &std::path::Path,
    config: &FolderConfig,
    db: &Arc<Mutex<Connection>>,
    cas: &Arc<CasStore>,
    app: &AppHandle<R>,
    first_add: bool,
    stop: &AtomicBool,
) -> Result<(), AppError> {
    super::scan::run(folder_id, root, config, db, cas, app, first_add, stop, true)
}

fn collect_files(root: &std::path::Path, ignore: &IgnoreMatcher, max_depth: Option<u32>, stop: &AtomicBool) -> Result<Vec<PathBuf>, AppError> {
    let mut out = Vec::new();
    collect_recursive(root, root, ignore, &mut out, 0, max_depth, stop)?;
    Ok(out)
}

fn collect_recursive(
    root: &std::path::Path,
    dir: &std::path::Path,
    ignore: &IgnoreMatcher,
    out: &mut Vec<PathBuf>,
    depth: u32,
    max_depth: Option<u32>,
    stop: &AtomicBool,
) -> Result<(), AppError> {
    if let Some(max) = max_depth {
        if depth >= max {
            return Ok(());
        }
    }
    if stop.load(Ordering::Relaxed) { return Ok(()); }
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!("read_dir failed for {dir:?}: {e}");
            return Ok(());
        }
    };
    for entry in entries {
        if stop.load(Ordering::Relaxed) { break; }
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };
        let path = entry.path();
        let Ok(meta) = crate::snapshot::folder::plain(&path) else { continue };
        let is_dir = meta.is_dir();
        if ignore.is_ignored(&path, is_dir) { continue; }
        if is_dir {
            collect_recursive(root, &path, ignore, out, depth + 1, max_depth, stop)?;
        } else {
            out.push(path);
        }
    }
    Ok(())
}


fn emit_file_restored<R: Runtime>(app: &AppHandle<R>, folder_id: i64, file_id: i64, rel_path: &str) {
    let _ = app.emit("file:restored", serde_json::json!({
        "folderId": folder_id,
        "fileId": file_id,
        "relPath": rel_path,
    }));
}


pub fn purge_protected_files(conn: &Connection, cas: &CasStore, folder_id: i64, root: &Path) -> u64 {
    let mut total = 0;
    for prefix in ignore::protected_prefixes_in(root) {
        match repo::purge_files_under(conn, folder_id, &prefix) {
            Ok((removed, unreferenced)) => {
                for hash in &unreferenced {
                    if cas.remove(hash).is_ok() {
                        let _ = repo::delete_cas_ref(conn, hash);
                    }
                }
                if removed > 0 {
                    tracing::info!("Removed {removed} tracked files of the app's own data in {prefix:?} from folder {folder_id}");
                    let _ = repo::log_activity(
                        conn, folder_id, now_unix(), "app_data_excluded", Some(&prefix),
                        Some(&format!("removed={removed}")), None,
                    );
                }
                total += removed;
            }
            Err(e) => tracing::warn!("Could not remove app data files in {prefix:?} from folder {folder_id}: {e}"),
        }
    }
    total
}


pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}


pub fn append_activity_log<R: Runtime>(app: &AppHandle<R>, action: &str, rel_path: Option<&str>, reason: Option<&str>) {
    let state = app.state::<crate::AppState>();
    let path = &state.activity_log_path;
    if state.cas.check_library().is_err() || crate::storage::paths::check_components(path).is_err() { return; }
    let ts = {
        use std::time::{SystemTime, UNIX_EPOCH};
        let ms = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();

        chrono::DateTime::from_timestamp(ms as i64, 0)
            .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
            .unwrap_or_else(|| ms.to_string())
    };
    let rel = rel_path.unwrap_or("-");
    let why = reason.unwrap_or("-");
    let line = format!("{ts} UTC | {action:<20} | {rel} | {why}\n");
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}

#[cfg(test)]
mod tests {

    use super::*;
    mod resume;
    use sha2::Digest;
    use crate::commands::rewind::write_snapshot_to_disk;
    use crate::db::migrations;
    use notify::event::{CreateKind, EventKind, ModifyKind, RemoveKind, RenameMode};
    use notify_debouncer_full::DebouncedEvent;
    use std::path::Path;
    use std::time::Instant;
    use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};

    struct Env {
        _dir: tempfile::TempDir,
        root: PathBuf,
        folder_id: i64,
        config: FolderConfig,
        db: Arc<Mutex<Connection>>,
        cas: Arc<CasStore>,
        app: tauri::App<MockRuntime>,
    }

    fn setup() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("watched");
        std::fs::create_dir_all(&root).unwrap();
        let cas_dir = dir.path().join("cas");
        std::fs::create_dir_all(&cas_dir).unwrap();

        let conn = Connection::open(dir.path().join("db.sqlite")).unwrap();
        migrations::run(&conn).unwrap();
        let config = FolderConfig { debounce_ms: Some(150), ..Default::default() };
        let folder = repo::insert_folder(&conn, root.to_str().unwrap(), "test", &config).unwrap();

        let db = Arc::new(Mutex::new(conn));
        let cas = Arc::new(CasStore::new(cas_dir));
        let app = mock_builder().build(mock_context(noop_assets())).unwrap();
        app.manage(crate::AppState {
            db: Arc::clone(&db),
            cas: Arc::clone(&cas),
            data_dir: dir.path().to_path_buf(),
            activity_log_path: dir.path().join("activity.log"),
            supervisor: Mutex::new(Supervisor::new()),
            close_to_tray: Arc::new(Mutex::new(false)),
        });
        Env { _dir: dir, root, folder_id: folder.id, config, db, cas, app }
    }

    impl Env {
        fn save(&self, rel: &str, content: &str) -> Snapshot {
            let abs = self.root.join(rel);
            std::fs::write(&abs, content).unwrap();
            snapshot_file(self.folder_id, &abs, rel, &self.config, &self.db, &self.cas, self.app.handle(), true, "change")
                .unwrap()
                .expect("a new snapshot")
        }

        fn fire(&self, kind: EventKind, paths: &[&Path]) {
            let mut ev = notify::Event::new(kind);
            for p in paths { ev = ev.add_path(p.to_path_buf()); }
            let ignore = IgnoreMatcher::new(&self.root, &self.config.ignore_globs);
            handle_event(self.folder_id, &self.root, &DebouncedEvent::new(ev, Instant::now()),
                         &self.config, &self.db, &self.cas, self.app.handle(), &ignore, &AtomicBool::new(false));
        }

        fn listed(&self) -> Vec<String> {
            let conn = self.db.lock().unwrap();
            repo::list_files(&conn, self.folder_id, false).unwrap().into_iter().map(|f| f.rel_path).collect()
        }

        fn file(&self, rel: &str) -> repo::FileEntry {
            repo::get_file_by_path(&self.db.lock().unwrap(), self.folder_id, rel).unwrap().unwrap()
        }
    }


    #[test]
    fn manual_notes_are_atomic_and_survive_reopening_the_database() {
        let env = setup();
        let first = env.save("version", "initial");
        let path = env.root.join("version");
        let manual = |note: &str| {
            tauri::async_runtime::block_on(crate::commands::snapshots::trigger_manual_snapshot(
                first.file_id, Some("version".into()), Some(note.into()), env.app.handle().clone(), env.app.state(),
            ))
        };
        assert_eq!(first.note, None);
        repo::set_snapshot_note(&env.db.lock().unwrap(), first.id, Some("old note")).unwrap();
        std::fs::write(&path, "manual").unwrap();
        let saved = manual("  中文 note {0}  ").unwrap();
        assert_eq!(saved.note.as_deref(), Some("中文 note {0}"));
        assert!(manual("wrong version").is_err());
        std::fs::write(&path, "blank").unwrap();
        let blank = manual("   ").unwrap();
        assert_eq!(blank.note, None);
        let auto = env.save("version", "changed");
        std::fs::write(&path, "protect").unwrap();
        let protection = snapshot_file(env.folder_id, &path, "version", &env.config,
            &env.db, &env.cas, env.app.handle(), false, "pre-rewind").unwrap().unwrap();
        repo::set_snapshot_note(&env.db.lock().unwrap(), first.id, Some("edited")).unwrap();
        env.db.lock().unwrap().execute_batch("CREATE TRIGGER reject_note BEFORE UPDATE OF note ON snapshots
            BEGIN SELECT RAISE(ABORT,'note fault'); END;").unwrap();
        std::fs::write(&path, "failed").unwrap();
        assert!(manual("failed note").unwrap_err().contains("note fault"));
        assert_eq!(retention::gc(&env.db.lock().unwrap(), &env.cas).unwrap(), 1);
        let location = env._dir.path().join("db.sqlite");
        let _dir = env._dir;
        drop(env.app);
        drop(env.db);
        let db = Connection::open(location).unwrap();
        migrations::run(&db).unwrap();
        let get = |id| repo::get_snapshot(&db, id).unwrap().unwrap().note;
        assert_eq!(get(first.id).as_deref(), Some("edited"));
        assert_eq!(get(saved.id).as_deref(), Some("中文 note {0}"));
        assert_eq!((get(blank.id), get(auto.id), get(protection.id)), (None, None, None));
        assert_eq!(repo::count_snapshots(&db, first.file_id).unwrap(), 5);
    }

    #[test]
    fn restore_survives_windows_replace_events() {
        let env = setup();
        let v1 = env.save("notes.txt", "first version");
        env.save("notes.txt", "second version");

        let target = env.root.join("notes.txt");
        let file_id = env.file("notes.txt").id;
        write_snapshot_to_disk(&env.db, &env.cas, file_id, &target, &v1.content_hash).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "first version");

        let tmp = env.root.join(".zftm_tmp_00000000_00000000");
        env.fire(EventKind::Remove(RemoveKind::File), &[&target]);
        env.fire(EventKind::Modify(ModifyKind::Name(RenameMode::Both)), &[&tmp, &target]);
        env.fire(EventKind::Modify(ModifyKind::Any), &[&target]);

        assert_eq!(env.listed(), vec!["notes.txt"], "restored file must stay in the list");
        assert_eq!(env.file("notes.txt").current_hash.as_deref(), Some(v1.content_hash.as_str()));
    }


    #[test]
    fn previously_hidden_file_is_revived() {
        let env = setup();
        env.save("a.txt", "hello");
        let id = env.file("a.txt").id;
        repo::mark_file_deleted(&env.db.lock().unwrap(), id, now_unix()).unwrap();
        assert!(env.listed().is_empty());

        env.fire(EventKind::Modify(ModifyKind::Any), &[&env.root.join("a.txt")]);
        assert_eq!(env.listed(), vec!["a.txt"]);
    }


    #[test]
    fn real_deletion_still_hides_file() {
        let env = setup();
        env.save("gone.txt", "bye");
        let path = env.root.join("gone.txt");
        std::fs::remove_file(&path).unwrap();
        env.fire(EventKind::Remove(RemoveKind::File), &[&path]);
        assert!(env.listed().is_empty());
    }


    #[test]
    fn identical_copy_is_not_a_rename() {
        let env = setup();
        env.save("orig.txt", "same bytes");
        let orig_id = env.file("orig.txt").id;

        std::fs::copy(env.root.join("orig.txt"), env.root.join("copy.txt")).unwrap();
        env.fire(EventKind::Create(CreateKind::File), &[&env.root.join("copy.txt")]);

        assert_eq!(env.file("orig.txt").id, orig_id, "original keeps its history");
        assert_eq!(env.listed(), vec!["copy.txt", "orig.txt"]);
    }


    #[test]
    fn unmonitor_discards_stale_scans_even_after_readd() {
        let env = setup();
        let id = env.folder_id;
        let app = env.app.handle();
        let mut sup = Supervisor::new();
        let config = FolderConfig { trigger: BackupTrigger::Manual, ..Default::default() };
        let old = sup.start_folder(id, env.root.clone(), config, env.db.clone(), env.cas.clone(), app.clone());
        {
            let conn = env.db.lock().unwrap();
            repo::stop_watching(&conn, id).unwrap();
            sup.stop_folder(id);
            repo::revive_folder(&conn, id, &env.config).unwrap();
        }
        let path = env.root.join("stale.txt");
        std::fs::write(&path, "ignored by old watch").unwrap();
        initial_scan(id, &env.root, &env.config, &env.db, &env.cas, app, &old).unwrap();
        run_interval_scan(id, &env.root, &env.config, &env.db, &env.cas, app, &old);
        automatic_point(id, "change", &env.db, &env.cas, app, &old);
        let pending = snapshot_file_inner(
            id, &path, "stale.txt", &env.config, &env.db, &env.cas, app,
            true, "change", false, None, &old,
        ).unwrap();
        assert!(pending.is_none() && env.listed().is_empty());
        assert_eq!(env.db.lock().unwrap().query_row("SELECT COUNT(*) FROM folder_points", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    }

    #[test]
    fn app_data_folder_inside_watched_folder_is_never_snapshotted() {
        let env = setup();
        let data = env.root.join("com.zfiletimemachine.ZFileTimeMachine");
        std::fs::create_dir_all(data.join("cas/ab/cd")).unwrap();
        crate::watcher::ignore::protect_path(&data);
        let blob = data.join("cas/ab/cd/abcd");
        std::fs::write(&blob, "blob").unwrap();
        std::fs::write(data.join("db.sqlite-wal"), "wal").unwrap();
        std::fs::write(env.root.join("settings.plist"), "prefs").unwrap();

        env.fire(EventKind::Create(CreateKind::File), &[&blob]);
        env.fire(EventKind::Modify(ModifyKind::Any), &[&data.join("db.sqlite-wal")]);
        initial_scan(env.folder_id, &env.root, &env.config, &env.db, &env.cas, env.app.handle(), &AtomicBool::new(false)).unwrap();

        assert_eq!(env.listed(), vec!["settings.plist"]);
    }

    #[test]
    fn live_watcher_does_not_loop_on_its_own_store() {
        let env = setup();
        let data = env.root.join("zftm-data");
        std::fs::create_dir_all(&data).unwrap();
        crate::watcher::ignore::protect_path(&data);
        let store = Arc::new(CasStore::new(data.join("cas")));

        let stop = Arc::new(AtomicBool::new(false));
        let handle = {
            let (root, cfg, db, app, stop) = (
                env.root.clone(), env.config.clone(), Arc::clone(&env.db),
                env.app.handle().clone(), Arc::clone(&stop),
            );
            let (folder_id, store) = (env.folder_id, Arc::clone(&store));
            std::thread::spawn(move || run_watcher_thread(folder_id, root, cfg, db, store, app, stop, false, None, &WatchSlot::default()))
        };
        std::thread::sleep(Duration::from_millis(300));

        std::fs::write(env.root.join("prefs.plist"), "a").unwrap();
        std::thread::sleep(Duration::from_millis(800));
        std::fs::write(env.root.join("prefs.plist"), "b").unwrap();
        std::thread::sleep(Duration::from_millis(1200));

        stop.store(true, Ordering::Relaxed);
        handle.join().unwrap();

        assert_eq!(env.listed(), vec!["prefs.plist"]);
        let prefs_id = env.file("prefs.plist").id;
        let snaps = repo::list_snapshots(&env.db.lock().unwrap(), prefs_id).unwrap();
        assert_eq!(snaps.len(), 2);
    }

    #[test]
    fn readded_folder_scan_and_new_files_are_not_part_of_the_first_batch() {
        let e = setup();
        let scan = |fresh| scan_on_add(e.folder_id, &e.root, &e.config, &e.db, &e.cas, e.app.handle(), fresh, &AtomicBool::new(false)).unwrap();
        std::fs::write(e.root.join("first"), "original").unwrap();
        scan(true);
        std::fs::write(e.root.join("second"), "later").unwrap();
        scan(false);
        e.save("third", "ordinary");
        let conn = e.db.lock().unwrap();
        let data = serde_json::to_value(crate::snapshot::folder::timeline(&conn, &e.cas, e.folder_id).unwrap()).unwrap();
        assert_eq!(data["files"].as_array().unwrap().len(), 3);
        assert_eq!(data["initial"]["fileIds"], serde_json::json!([data["files"][2]["id"]]));
        assert!(data["initial"]["pointId"].is_null());
    }

    #[test]
    fn watcher_records_empty_directory_creation_and_deletion_without_file_versions() {
        let env = setup();
        let stop = Arc::new(AtomicBool::new(false));
        let (id, root, cfg, db, cas, app, s) = (
            env.folder_id,
            env.root.clone(),
            env.config.clone(),
            env.db.clone(),
            env.cas.clone(),
            env.app.handle().clone(),
            stop.clone(),
        );
        let handle = std::thread::spawn(move || run_watcher_thread(id, root, cfg, db, cas, app, s, true, None, &WatchSlot::default()));
        let wait_for = |count: i64| {
            let start = Instant::now();
            loop {
                let n: i64 = env
                    .db
                    .lock()
                    .unwrap()
                    .query_row(
                        "SELECT COUNT(*) FROM folder_points WHERE folder_id=?",
                        [id],
                        |r| r.get(0),
                    )
                    .unwrap();
                if n >= count {
                    return true;
                }
                if start.elapsed() > Duration::from_secs(5) {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        let initial = wait_for(1);
        let empty = env.root.join("empty");
        std::fs::create_dir(&empty).unwrap();
        let created = wait_for(2);
        std::fs::remove_dir(&empty).unwrap();
        let deleted = wait_for(3);
        stop.store(true, Ordering::Relaxed);
        handle.join().unwrap();
        assert!(initial && created && deleted);
        assert!(env.listed().is_empty());
        let conn = env.db.lock().unwrap();
        let data =
            serde_json::to_value(crate::snapshot::folder::timeline(&conn, &env.cas, id).unwrap())
                .unwrap();
        assert_eq!(data["points"][0]["source"], "change");
        assert_eq!(data["points"][0]["entries"][0]["kind"], "removed");
        assert_eq!(data["points"][1]["entries"][0]["path"], "empty");
        assert_eq!(data["initial"]["pointId"], data["points"][2]["id"]);
    }

    #[test]
    fn existing_app_data_entries_are_purged_and_shared_blobs_kept() {
        let env = setup();
        let real = env.save("notes.txt", "shared content");
        let data = env.root.join("app-data");
        std::fs::create_dir_all(&data).unwrap();
        env.save("app-data/copy-of-notes", "shared content");
        let junk = env.save("app-data/db.sqlite", "junk only here");

        crate::watcher::ignore::protect_path(&data);
        let removed = purge_protected_files(&env.db.lock().unwrap(), &env.cas, env.folder_id, &env.root);

        assert_eq!(removed, 2);
        assert_eq!(env.listed(), vec!["notes.txt"]);
        assert!(env.cas.exists(&real.content_hash), "blob still used by notes.txt must stay");
        assert!(!env.cas.exists(&junk.content_hash), "blob only used by app data must be removed");
    }

    #[test]
    fn directory_ignore_rule_applies_to_live_events() {
        let mut env = setup();
        env.config.ignore_globs = vec!["cache/".to_string()];
        std::fs::create_dir_all(env.root.join("app/cache")).unwrap();
        let ignored = env.root.join("app/cache/blob.bin");
        std::fs::write(&ignored, "x").unwrap();
        std::fs::write(env.root.join("app/keep.txt"), "y").unwrap();

        env.fire(EventKind::Create(CreateKind::File), &[&ignored]);
        env.fire(EventKind::Create(CreateKind::File), &[&env.root.join("app/keep.txt")]);

        assert_eq!(env.listed(), vec!["app/keep.txt"]);
    }

    #[test]
    fn new_file_in_paused_folder_stays_paused() {
        let env = setup();
        std::fs::create_dir_all(env.root.join("sub")).unwrap();
        env.save("sub/old.txt", "old");
        repo::set_path_override(&env.db.lock().unwrap(), env.folder_id, "sub", true).unwrap();

        let new_file = env.root.join("sub/new.txt");
        std::fs::write(&new_file, "new").unwrap();
        env.fire(EventKind::Create(CreateKind::File), &[&new_file]);
        std::fs::write(&new_file, "newer").unwrap();
        env.fire(EventKind::Modify(ModifyKind::Any), &[&new_file]);

        let added = env.file("sub/new.txt");
        assert!(added.no_auto_snapshot, "new file must inherit the folder's pause");
        assert!(repo::list_snapshots(&env.db.lock().unwrap(), added.id).unwrap().is_empty());
        assert!(env.file("sub/old.txt").no_auto_snapshot);

        let manual = snapshot_file(env.folder_id, &new_file, "sub/new.txt", &env.config, &env.db, &env.cas, env.app.handle(), false, "manual")
            .unwrap();
        assert!(manual.is_some(), "manual snapshot still works in a paused folder");

        repo::set_path_override(&env.db.lock().unwrap(), env.folder_id, "sub", false).unwrap();
        let later = env.root.join("sub/later.txt");
        std::fs::write(&later, "later").unwrap();
        env.fire(EventKind::Create(CreateKind::File), &[&later]);
        assert!(!env.file("sub/later.txt").no_auto_snapshot);
    }

    #[test]
    fn skipped_snapshot_does_not_leave_blob_behind() {
        let env = setup();
        env.save("p.txt", "v1");
        let id = env.file("p.txt").id;
        repo::set_file_override(&env.db.lock().unwrap(), id, true).unwrap();
        std::fs::write(env.root.join("p.txt"), "v2 not stored").unwrap();
        env.fire(EventKind::Modify(ModifyKind::Any), &[&env.root.join("p.txt")]);
        let hash = hex::encode(sha2::Sha256::digest(b"v2 not stored"));
        assert!(!env.cas.exists(&hash));
    }

    #[test]
    fn restore_with_live_watcher_keeps_file_listed() {
        let env = setup();
        let v1 = env.save("live.txt", "v1");
        env.save("live.txt", "v2");
        let file_id = env.file("live.txt").id;

        let stop = Arc::new(AtomicBool::new(false));
        let handle = {
            let (root, cfg, db, cas, app, stop) = (
                env.root.clone(), env.config.clone(), Arc::clone(&env.db), Arc::clone(&env.cas),
                env.app.handle().clone(), Arc::clone(&stop),
            );
            let folder_id = env.folder_id;
            std::thread::spawn(move || run_watcher_thread(folder_id, root, cfg, db, cas, app, stop, false, None, &WatchSlot::default()))
        };
        std::thread::sleep(Duration::from_millis(300));

        write_snapshot_to_disk(&env.db, &env.cas, file_id, &env.root.join("live.txt"), &v1.content_hash).unwrap();
        std::thread::sleep(Duration::from_millis(1200));

        stop.store(true, Ordering::Relaxed);
        handle.join().unwrap();

        assert_eq!(env.listed(), vec!["live.txt"]);
        assert_eq!(env.file("live.txt").current_hash.as_deref(), Some(v1.content_hash.as_str()));
    }
}
