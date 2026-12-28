use super::*;
use crate::watcher::ignore;
use std::{fs, io::Write, path::PathBuf};

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    pub folder_id: i64,
    pub point_id: i64,
    // None always means the original root. A supplied destination must be
    // empty, outside every watched folder and outside the app's own data.
    pub destination: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub token: String,
    pub destination: String,
    pub changes: Vec<Change>,
    pub current_unavailable: bool,
    pub current_excluded: u64,
}

struct Plan {
    preview: Preview,
    current: Option<Tree>,
    target: Tree,
}

fn overlap(a: &Path, b: &Path) -> bool {
    let key = |p: &Path| {
        let s = p.to_string_lossy();
        if cfg!(any(windows, target_os = "macos")) {
            PathBuf::from(s.to_lowercase())
        } else {
            p.to_owned()
        }
    };
    key(a).starts_with(key(b)) || key(b).starts_with(key(a))
}

fn safe_target(db: &Connection, req: &Request, root: &Path) -> Result<PathBuf, AppError> {
    let dest = req.destination.as_deref().map(Path::new).unwrap_or(root);
    crate::storage::paths::check_components(dest)?;
    directory(dest)?;
    let canonical = ignore::strip_verbatim(dest.canonicalize()?);
    if !ignore::protected_prefixes_in(&canonical).is_empty() || canonical != dest {
        return Err(error("Unsafe folder path"));
    }
    for f in repo::list_folders(db)? {
        if req.destination.is_none() && f.id == req.folder_id {
            continue;
        }
        if overlap(&canonical, Path::new(&f.path)) {
            return Err(error("Unsafe folder path"));
        }
    }
    if req.destination.is_some() && fs::read_dir(dest)?.next().is_some() {
        return Err(error("Choose an empty directory outside watched folders"));
    }
    Ok(canonical)
}

fn plan(db: &Connection, cas: &CasStore, req: &Request) -> Result<Plan, AppError> {
    cas.check_library()?;
    let f = folder(db, req.folder_id)?;
    let root = Path::new(&f.path);
    let dest = safe_target(db, req, root)?;
    let (point, target) = read_point(db, cas, f.id, req.point_id, &mut HashMap::new())?;
    // A paused or archived path may now belong to an unrelated project.
    // Export the verified manifest without walking that local directory.
    let current = if req.destination.is_some()
        && (f.paused || !f.active || ignore::check_watch(root).is_err())
    {
        None
    } else {
        match scan(root, Some((db, &f, false))) {
            Ok(tree) => Some(tree),
            Err(_) if req.destination.is_some() => None,
            Err(e) => return Err(e),
        }
    };
    if req.destination.is_none() {
        let tree = current.as_ref().unwrap();
        if !target.complete() || !tree.complete() {
            return Err(error("Excluded entries require export"));
        }
        let matcher = ignore::IgnoreMatcher::checked(root, &f.config.ignore_globs)?;
        for (rel, entry) in &target.entries {
            if let Some(hash) = &entry.hash {
                let min_mb = f
                    .config
                    .binary_max_mb
                    .min(f.config.skip_files_larger_than_mb.unwrap_or(u64::MAX));
                if entry.size > min_mb.saturating_mul(1024 * 1024) {
                    let binary = crate::snapshot::binary::is_binary_data(&cas.get_verified(hash)?);
                    if crate::watcher::supervisor::size_skip_reason(&f.config, binary, entry.size)
                        .is_some()
                    {
                        return Err(error("Excluded entries require export"));
                    }
                }
            }
            if matcher.is_ignored(&root.join(rel), entry.hash.is_none())
                || f.config
                    .max_depth
                    .is_some_and(|d| rel.split('/').count() > d as usize)
            {
                return Err(error("Excluded entries require export"));
            }
        }
        // Never allow a known damaged backup of the current data to pass
        // preflight. The rollback directory also preserves untracked files.
        for hash in tree
            .entries
            .values()
            .filter_map(|e| e.hash.as_ref())
            .collect::<BTreeSet<_>>()
        {
            if cas.exists(hash)
                || db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM cas_refs WHERE content_hash=? AND ref_count>0)",
                    [hash],
                    |r| r.get::<_, bool>(0),
                )?
            {
                cas.get_verified(hash)?;
            }
        }
    }
    let preview = Preview {
        token: digest(&(
            req,
            &dest,
            point.created_at,
            &point.source,
            &target,
            &current,
        ))?,
        destination: dest.to_string_lossy().into_owned(),
        changes: current
            .as_ref()
            .map(|tree| changes(tree, &target, false))
            .unwrap_or_default(),
        current_unavailable: current.is_none(),
        current_excluded: current.as_ref().map_or(0, |t| t.excluded + t.oversized),
    };
    Ok(Plan {
        preview,
        current,
        target,
    })
}

pub fn preview(db: &Connection, cas: &CasStore, req: &Request) -> Result<Preview, AppError> {
    Ok(plan(db, cas, req)?.preview)
}

fn verify(root: &Path, tree: &Tree) -> Result<(), AppError> {
    let actual = scan(root, None)?;
    if actual.entries != tree.entries {
        return Err(error("Folder changed during operation"));
    }
    Ok(())
}

// On Windows hold each ancestor open without delete sharing until the write
// finishes. Recheck after opening, so a junction swap cannot redirect it.
fn guard(path: &Path) -> Result<Vec<fs::File>, AppError> {
    directory(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const OPEN_REPARSE_POINT: u32 = 0x00200000;
        const BACKUP_SEMANTICS: u32 = 0x02000000;
        let mut handles = Vec::new();
        for dir in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
            let handle = fs::OpenOptions::new()
                .access_mode(0x80)
                .share_mode(3)
                .custom_flags(OPEN_REPARSE_POINT | BACKUP_SEMANTICS)
                .open(dir)?;
            if !plain(dir)?.is_dir() {
                return Err(error("Unsafe folder path"));
            }
            handles.push(handle);
        }
        Ok(handles)
    }
    #[cfg(not(windows))]
    Ok(Vec::new())
}

fn materialize(cas: &CasStore, tree: &Tree, root: &Path) -> Result<(), AppError> {
    let _root = guard(root)?;
    if fs::read_dir(root)?.next().is_some() {
        return Err(error("Folder changed during operation"));
    }
    for (rel, entry) in &tree.entries {
        let path = root.join(rel);
        let parent = path.parent().unwrap();
        if let Some(h) = &entry.hash {
            let bytes = cas.get_verified(h)?;
            let _parent = guard(parent)?;
            let mut out = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(path)?;
            out.write_all(&bytes)?;
            out.sync_all()?;
        } else {
            let _parent = guard(parent)?;
            fs::create_dir(path)?;
        }
    }
    verify(root, tree)
}

// Unlike std::fs::rename, these primitives fail if a concurrent writer
// created the destination. Never fall back to a replacing rename.
#[cfg(windows)]
fn move_new(src: &Path, dest: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn MoveFileW(existing: *const u16, new: *const u16) -> i32;
    }
    let wide = |p: &Path| {
        p.as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>()
    };
    let (a, b) = (wide(src), wide(dest));
    // SAFETY: both owned, NUL-terminated buffers live through this call.
    if unsafe { MoveFileW(a.as_ptr(), b.as_ptr()) } == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn move_new(src: &Path, dest: &Path) -> std::io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let a = CString::new(src.as_os_str().as_bytes())?;
    let b = CString::new(dest.as_os_str().as_bytes())?;
    // SAFETY: both C strings outlive the non-replacing rename operation.
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    #[cfg(target_os = "macos")]
    let result = unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_EXCL) };
    if result != 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn move_new(_src: &Path, _dest: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

fn move_item(src: &Path, dest: &Path, name: &str) -> Result<(), AppError> {
    let _src = guard(src)?;
    let _dest = guard(dest)?;
    plain(&src.join(name))?;
    move_new(&src.join(name), &dest.join(name))?;
    Ok(())
}

// Directory moves may generate only one notification, and paused folders
// have no watcher. Reconcile membership without rewriting file histories.
fn reconcile(db: &Connection, folder_id: i64, root: &Path, target: &Tree) -> Result<(), AppError> {
    let tx = db.unchecked_transaction()?;
    tx.execute(
        "UPDATE files SET deleted_at=? WHERE folder_id=? AND deleted_at IS NULL",
        params![repo::now_unix(), folder_id],
    )?;
    for (rel, entry) in &target.entries {
        if let Some(hash) = &entry.hash {
            let path = root.join(rel);
            let existing = repo::get_file_by_path(&tx, folder_id, rel)?;
            let file = repo::upsert_file(
                &tx,
                folder_id,
                rel,
                crate::snapshot::binary::is_binary_file(&path)?,
                Some(hash),
                crate::util::fs::mtime_millis(&path),
            )?;
            if existing.is_none() && repo::path_paused(&tx, folder_id, rel, false)? {
                repo::set_file_override(&tx, file.id, true)?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

// Keep the watched root itself in place (the OS watcher owns a handle).
// Move top-level entries only. Never recursively delete or merge anything.
fn replace(
    root: &Path,
    current: &Tree,
    target: &Tree,
    stage: &Path,
    backup: &Path,
    commit: impl FnOnce() -> Result<(), AppError>,
) -> Result<(), AppError> {
    let mut protected = Vec::new();
    let mut published = Vec::new();
    let result = (|| {
        verify(stage, target)?;
        verify(root, current)?;
        for name in current.entries.keys().filter(|n| !n.contains('/')) {
            move_item(root, backup, name)?;
            protected.push(name);
        }
        verify(backup, current)?;
        verify(root, &Tree::default())?;
        for name in target.entries.keys().filter(|n| !n.contains('/')) {
            move_item(stage, root, name)?;
            published.push(name);
        }
        verify(root, target)?;
        verify(backup, current)?;
        commit()
    })();
    if result.is_err() {
        // If a conflict also prevents rollback, leave all sides intact and
        // return the explicit recovery location, never overwrite a new file.
        for name in published.into_iter().rev() {
            let _ = move_item(root, stage, name);
        }
        for name in protected.into_iter().rev() {
            let _ = move_item(backup, root, name);
        }
    }
    result
}

pub fn restore(
    db: &Connection,
    cas: &CasStore,
    req: &Request,
    token: &str,
    confirm_in_place: bool,
) -> Result<Option<String>, AppError> {
    let Plan {
        preview,
        current,
        target,
    } = plan(db, cas, req)?;
    if preview.token != token {
        return Err(error("Folder changed during operation"));
    }
    let dest = Path::new(&preview.destination);
    if req.destination.is_some() {
        materialize(cas, &target, dest)?;
        return Ok(None);
    }
    if !confirm_in_place {
        return Err(error("Confirm in-place restore"));
    }
    if preview.changes.is_empty() {
        return Ok(None);
    }
    let current = current.unwrap();
    let parent = dest.parent().unwrap();
    let work = parent.join(format!(
        "TimeFold-rollback-{}-{}",
        repo::now_unix(),
        req.point_id
    ));
    if ignore::is_protected(&work)
        || !ignore::protected_prefixes_in(&work).is_empty()
        || repo::list_folders(db)?
            .iter()
            .any(|f| overlap(&work, Path::new(&f.path)))
    {
        return Err(error("Unsafe folder path"));
    }
    let _dest = guard(dest)?;
    fs::create_dir(&work)?;
    let stage = work.join("staging");
    let backup = work.join("originals");
    let run = || -> Result<(), AppError> {
        let _work = guard(&work)?;
        fs::create_dir(&stage)?;
        fs::create_dir(&backup)?;
        let _stage = guard(&stage)?;
        let _backup = guard(&backup)?;
        materialize(cas, &target, &stage)?;
        // Keep a durable map even if the process exits between two moves.
        // The originals themselves have no dependency on CAS or retention.
        let map = work.join("recovery.json");
        let contents = serde_json::to_vec_pretty(&serde_json::json!({
            "folder":dest, "point":req.point_id, "originals":current, "staging":target
        }))?;
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&map)?;
        file.write_all(&contents)?;
        file.sync_all()?;
        if fs::read(&map)? != contents {
            return Err(error("Invalid folder manifest"));
        }
        if plan(db, cas, req)?.preview.token != token {
            return Err(error("Folder changed during operation"));
        }
        replace(dest, &current, &target, &stage, &backup, || {
            reconcile(db, req.folder_id, dest, &target)
        })
    };
    run().map_err(|e| {
        AppError::Other(format!(
            "Inspect recovery directory {} — {e}",
            work.display()
        ))
    })?;
    let _ = fs::remove_dir(stage); // empty staging directory only
    Ok(Some(backup.to_string_lossy().into_owned()))
}
