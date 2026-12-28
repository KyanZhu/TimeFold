//! A checkpoint describes one observation of the file tree. Directory
//! points and the old scan_complete log are deliberately not evidence here.
//! Use app_settings so a read-only selection still sees the released DDL.
use super::{ignore::IgnoreMatcher, supervisor};
use crate::{
    config::{BackupTrigger, FolderConfig},
    db::repo::{self, Folder},
    events::{emit_scan_progress, FolderScanProgress as Progress, ScanStatus::*},
    snapshot::{folder::plain, hasher::hash_until},
    storage::paths,
    store::cas::CasStore,
    util::fs::is_temp_file,
    AppError,
};
use rusqlite::{Connection, OptionalExtension};
use std::{
    collections::BTreeSet,
    fs,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Runtime};

pub(crate) fn key(id: i64) -> String {
    format!("file_scan.v1.{id}")
}

fn read(conn: &Connection, folder: &Folder) -> Result<Option<Progress>, AppError> {
    // A checkpoint is optional evidence for this folder. Only decode SQLite
    // TEXT with valid UTF-8. Query and column access errors must still surface.
    let checkpoint = conn
        .query_row(
            "SELECT value FROM app_settings WHERE key = ?1",
            [key(folder.id)],
            |row| {
                let value = row.get_ref(0)?;
                Ok(value
                    .as_str()
                    .ok()
                    .filter(|json| json.trim_start().starts_with('{'))
                    .and_then(|json| serde_json::from_str::<Progress>(json).ok()))
            },
        )
        .optional()?;
    Ok(checkpoint.flatten().filter(|p| {
        p.folder_id == folder.id
            && p.created_at == folder.created_at
            && p.generation > 0
            && p.generation <= i64::MAX as u64
            && p.scanned <= p.total
            && p.succeeded
                .checked_add(p.failed)
                .and_then(|v| v.checked_add(p.skipped))
                == Some(p.scanned)
            && (p.status != Complete || p.succeeded == p.total)
    }))
}

/// Read-only even for old or malformed records. This does not verify history.
pub(crate) fn is_complete(conn: &Connection, folder: &Folder) -> Result<bool, AppError> {
    Ok(!matches!(folder.config.trigger, BackupTrigger::Manual)
        && read(conn, folder)?.is_some_and(|p| p.status == Complete))
}

fn empty(folder: &Folder) -> Progress {
    Progress {
        folder_id: folder.id,
        created_at: folder.created_at,
        generation: 1,
        status: Pending,
        scanned: 0,
        total: 0,
        succeeded: 0,
        skipped: 0,
        failed: 0,
    }
}

pub(crate) fn progress(conn: &Connection, folder: &Folder) -> Result<Option<Progress>, AppError> {
    if matches!(folder.config.trigger, BackupTrigger::Manual) {
        return Ok(None);
    }
    let mut p = read(conn, folder)?.unwrap_or_else(|| empty(folder));
    if folder.paused {
        p.status = Paused;
    }
    Ok(Some(p))
}

fn save(conn: &Connection, p: &Progress) -> Result<(), AppError> {
    repo::set_setting(conn, &key(p.folder_id), &serde_json::to_string(p)?)
}

// Always called in the same transaction as the lifecycle change. A pause
// preserves the last committed checkpoint, even across a process exit.
pub(crate) fn queue(conn: &Connection, folder: &Folder) -> Result<Progress, AppError> {
    let mut p = read(conn, folder)?.unwrap_or_else(|| empty(folder));
    p.status = if folder.paused { Paused } else { Pending };
    save(conn, &p)?;
    Ok(p)
}

pub(crate) fn unavailable<R: Runtime>(
    conn: &Connection,
    id: i64,
    app: &AppHandle<R>,
) -> Result<(), AppError> {
    let folder = repo::get_folder(conn, id)?.ok_or_else(changed)?;
    if folder.active && !folder.paused {
        if let Some(mut p) = progress(conn, &folder)? {
            p.status = Failed;
            save(conn, &p)?;
            emit_scan_progress(app, p);
        }
    }
    Ok(())
}

fn changed() -> AppError {
    AppError::Other("File tree changed during scan".into())
}

#[derive(Default, PartialEq)]
struct Inventory {
    files: BTreeSet<String>,
    failed: u64,
}

fn inventory(
    root: &Path,
    ignore: &IgnoreMatcher,
    depth: Option<u32>,
    stop: &AtomicBool,
) -> Result<Inventory, AppError> {
    let mut tree = Inventory::default();
    let mut dirs = vec![(root.to_owned(), 0)];
    while let Some((dir, level)) = dirs.pop() {
        if stop.load(Ordering::Relaxed) {
            return Err(changed());
        }
        if depth.is_some_and(|max| level >= max) {
            continue;
        }
        let entries = match plain(&dir).and_then(|_| Ok(fs::read_dir(&dir)?)) {
            Ok(entries) => entries,
            Err(e) if dir == root => return Err(e),
            Err(_) => {
                tree.failed += 1;
                continue;
            }
        };
        for item in entries {
            if stop.load(Ordering::Relaxed) {
                return Err(changed());
            }
            let Ok(item) = item else {
                tree.failed += 1;
                continue;
            };
            let path = item.path();
            let Ok(meta) = plain(&path) else {
                tree.failed += 1;
                continue;
            };
            if ignore.is_ignored(&path, meta.is_dir()) || is_temp_file(&path) {
                continue;
            }
            if meta.is_dir() {
                dirs.push((path, level + 1));
            } else {
                let rel = path
                    .strip_prefix(root)
                    .ok()
                    .and_then(Path::to_str)
                    .ok_or_else(changed)?;
                if !tree
                    .files
                    .insert(rel.replace(std::path::MAIN_SEPARATOR, "/"))
                {
                    return Err(changed());
                }
            }
        }
    }
    Ok(tree)
}

// Only a missing component below a readable, still-mounted root is evidence
// of deletion. Never follow a link from an old index entry.
pub(super) fn confirmed_missing(root: &Path, rel: &str) -> Result<bool, AppError> {
    if !plain(root)?.is_dir() {
        return Err(changed());
    }
    let mut path = root.to_owned();
    for part in rel.split('/') {
        if matches!(part, "" | "." | "..") || part.contains(['\\', ':']) {
            return Err(changed());
        }
        path.push(part);
        match plain(&path) {
            Ok(meta) if meta.is_file() => return Ok(path != root.join(rel)),
            Ok(_) => {}
            Err(AppError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::read_dir(path.parent().ok_or_else(changed)?)?;
                return Ok(plain(root)?.is_dir());
            }
            Err(e) => return Err(e),
        }
    }
    Ok(true) // a directory now occupies this file path
}

fn reconcile_missing(
    conn: &Connection,
    id: i64,
    root: &Path,
    tree: &Inventory,
    ignore: &IgnoreMatcher,
    depth: Option<u32>,
    stop: &AtomicBool,
) -> Result<(), AppError> {
    let mut query =
        conn.prepare("SELECT id,rel_path FROM files WHERE folder_id=? AND deleted_at IS NULL")?;
    let rows = query.query_map([id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
    let mut missing = vec![];
    for row in rows {
        if stop.load(Ordering::Relaxed) {
            return Err(changed());
        }
        let (file, rel) = row?;
        if tree.files.contains(&rel) || depth.is_some_and(|d| rel.split('/').count() > d as usize) {
            continue;
        }
        let path = root.join(&rel);
        if !path.starts_with(root) || ignore.is_ignored(&path, false) || is_temp_file(&path) {
            continue;
        }
        if !confirmed_missing(root, &rel)? {
            // Case-only renames also resolve by their old spelling on Windows.
            if !cfg!(windows) || !tree.files.iter().any(|p| p.eq_ignore_ascii_case(&rel)) {
                return Err(changed());
            }
        }
        missing.push((file, rel));
    }
    for (file, rel) in missing {
        if stop.load(Ordering::Relaxed) { return Err(changed()); }
        let now = repo::now_unix();
        repo::mark_file_deleted(conn, file, now)?;
        repo::log_activity(
            conn,
            id,
            now,
            "file_deleted",
            Some(&rel),
            Some("scan"),
            None,
        )?;
    }
    Ok(())
}

pub(super) fn run<R: Runtime>(
    id: i64,
    root: &Path,
    config: &FolderConfig,
    db: &Arc<Mutex<Connection>>,
    cas: &Arc<CasStore>,
    app: &AppHandle<R>,
    first_add: bool,
    stop: &AtomicBool,
    explicit: bool,
) -> Result<(), AppError> {
    let lock = || {
        db.lock()
            .map_err(|_| AppError::Other("db lock poisoned".into()))
    };
    let mut p = {
        let conn = lock()?;
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let folder = repo::get_folder(&conn, id)?.ok_or_else(changed)?;
        if !folder.active
            || folder.paused
            || folder.deleted_at.is_some()
            || (!explicit
                && (matches!(folder.config.trigger, BackupTrigger::Manual)
                    || is_complete(&conn, &folder)?))
        {
            return Ok(());
        }
        let mut p = empty(&folder);
        if let Some(old) = read(&conn, &folder)? {
            if old.generation == i64::MAX as u64 {
                return Err(AppError::Other("Invalid file scan generation".into()));
            }
            p.generation = old.generation + 1;
        }
        p.status = Running;
        save(&conn, &p)?;
        p
    };
    emit_scan_progress(app, p.clone());
    let generation = p.generation;
    let current = |conn: &Connection| -> Result<bool, AppError> {
        if stop.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let folder = repo::get_folder(conn, id)?.ok_or_else(changed)?;
        Ok(folder.active
            && !folder.paused
            && folder.deleted_at.is_none()
            && read(conn, &folder)?
                .is_some_and(|v| v.generation == generation && v.status == Running))
    };

    let attempt = (|| -> Result<(), AppError> {
        let identity = paths::identity(root)?;
        let ignore = IgnoreMatcher::checked(root, &config.ignore_globs)?;
        let tree = inventory(root, &ignore, config.max_depth, stop)?;
        p.failed = tree.failed;
        p.scanned = tree.failed;
        p.total = tree.files.len() as u64 + p.scanned;
        let mut last = Instant::now();
        let mut verified = Vec::new();
        for rel in &tree.files {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            let path = root.join(rel);
            let capture = || {
                if confirmed_missing(root, rel)? {
                    return Err(changed());
                }
                supervisor::snapshot_file_inner(
                    id,
                    &path,
                    rel,
                    config,
                    db,
                    cas,
                    app,
                    false,
                    supervisor::scan_source(first_add),
                    true,
                    None,
                    stop,
                )
            };
            match capture() {
                Ok(Some(snapshot)) => {
                    verified.push((path, snapshot.content_hash));
                    p.succeeded += 1;
                }
                Ok(None) => p.skipped += 1,
                Err(e) => {
                    p.failed += 1;
                    tracing::warn!("File scan failed for folder {id}: {e}");
                }
            }
            p.scanned += 1;
            if p.scanned == p.total
                || p.scanned % 64 == 0
                || last.elapsed() >= Duration::from_millis(200)
            {
                {
                    let conn = lock()?;
                    if !current(&conn)? {
                        return Ok(());
                    }
                    save(&conn, &p)?;
                }
                emit_scan_progress(app, p.clone());
                last = Instant::now();
            }
        }

        // Do not publish a complete observation if the tree changed while we
        // were working. Notifications remain queued on the registered watch.
        for (path, hash) in verified {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            let rel = path
                .strip_prefix(root)
                .ok()
                .and_then(Path::to_str)
                .ok_or_else(changed)?;
            if confirmed_missing(root, &rel.replace(std::path::MAIN_SEPARATOR, "/"))?
                || hash_until(&path, &|| stop.load(Ordering::Relaxed))? != hash
            {
                return Err(changed());
            }
        }
        if inventory(root, &ignore, config.max_depth, stop)? != tree {
            return Err(changed());
        }

        let conn = lock()?;
        if !current(&conn)? {
            return Ok(());
        }
        cas.check_library()?;
        let tx = conn.unchecked_transaction()?;
        if tree.failed == 0 {
            reconcile_missing(&tx, id, root, &tree, &ignore, config.max_depth, stop)?;
        }
        if paths::identity(root)? != identity {
            return Err(changed());
        }
        p.status = if p.failed == 0 && p.skipped == 0 {
            Complete
        } else {
            Partial
        };
        save(&tx, &p)?;
        if p.status == Complete {
            repo::log_activity(
                &tx,
                id,
                repo::now_unix(),
                "scan_complete",
                None,
                Some(&format!("total={} succeeded={}", p.total, p.succeeded)),
                None,
            )?;
        }
        if stop.load(Ordering::Relaxed) { return Ok(()); }
        tx.commit()?;
        Ok(())
    })();

    if stop.load(Ordering::Relaxed) {
        return Ok(());
    }
    if attempt.is_err() {
        let conn = lock()?;
        if !current(&conn)? {
            return Ok(());
        }
        p.status = Failed;
        save(&conn, &p)?;
    }
    if p.status == Complete {
        supervisor::append_activity_log(
            app,
            "scan_complete",
            None,
            Some(&format!("total={}", p.total)),
        );
    }
    emit_scan_progress(app, p);
    let _ = app.emit("folder:point", id);
    attempt
}
