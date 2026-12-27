//! Never open a source with sidecars through SQLite, even in read-only mode.
//! On Windows hold deny-write/delete handles until the private view is dropped.
use super::*;

pub(super) struct Snapshot {
    pub conn: Connection,
    pub fingerprints: Vec<(String, String, String)>,
    #[cfg(windows)]
    _scratch: Option<tempfile::TempDir>,
    _guards: Vec<fs::File>,
}

fn guard(path: &Path) -> Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Reject even an existing read-only SQLite user. Allow our own
        // subsequent identity checks and immutable reader, but no writers.
        drop(options.share_mode(0).open(path)?);
        options.share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ);
    }
    Ok(options.open(path)?)
}

fn present(root: &Path, name: &str) -> Result<bool> {
    let path = root.join(name);
    paths::check_components(&path)?;
    if !path.try_exists()? {
        return Ok(false);
    }
    if !paths::plain(&path)?.is_file() {
        return fail(JOURNAL);
    }
    Ok(true)
}

pub(super) fn open(_storage: &Storage, root: &Path) -> Result<Snapshot> {
    let db = guard(&root.join("db.sqlite"))?;
    if present(root, "db.sqlite-journal")? {
        return fail(ROLLBACK);
    }
    let wal = present(root, "db.sqlite-wal")?;
    let shm = present(root, "db.sqlite-shm")?;
    if shm && !wal {
        return fail(ORPHAN);
    }
    if wal {
        #[cfg(windows)]
        return isolated(_storage, root, db, shm);
        // Other platforms lack the Windows deny-write/delete guarantee.
        #[cfg(not(windows))]
        return fail(JOURNAL);
    }
    if db.metadata()?.permissions().readonly() {
        return fail(ACCESS);
    }
    let mut uri = tauri::Url::from_file_path(root.join("db.sqlite"))
        .map_err(|_| AppError::Other(ROOT.into()))?;
    uri.set_query(Some("immutable=1&mode=ro"));
    let conn = Connection::open_with_flags(
        uri.as_str(),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )?;
    Ok(Snapshot {
        conn,
        fingerprints: vec![],
        #[cfg(windows)]
        _scratch: None,
        _guards: vec![db],
    })
}

#[cfg(windows)]
fn isolated(storage: &Storage, root: &Path, db: fs::File, shm: bool) -> Result<Snapshot> {
    use std::io::{Read, Seek};
    let mut inputs = vec![
        ("db.sqlite", db),
        ("db.sqlite-wal", guard(&root.join("db.sqlite-wal"))?),
    ];
    if shm {
        inputs.push(("db.sqlite-shm", guard(&root.join("db.sqlite-shm"))?));
    }
    let wal_len = inputs[1].1.metadata()?.len();
    let scratch_root = paths::directory(&std::env::temp_dir())?;
    if scratch_root.starts_with(root)
        || storage
            .libraries()
            .any(|lib| scratch_root.starts_with(&lib.path))
        || storage
            .protected_controls()
            .iter()
            .any(|p| scratch_root.starts_with(p))
    {
        return fail(CONFLICT);
    }
    let scratch = tempfile::tempdir_in(scratch_root)?;
    let dir = scratch.path();
    let mut fingerprints = vec![];
    for (name, input) in &mut inputs {
        let path = dir.join(*name);
        let mut output = fs::File::create_new(&path)?;
        if std::io::copy(input, &mut output)? != input.metadata()?.len() {
            return fail(REPLACED);
        }
        drop(output);
        input.rewind()?;
        let hash = transfer::digest(input)?;
        if transfer::digest(fs::File::open(path)?)? != hash {
            return fail(REPLACED);
        }
        fingerprints.push((
            name.to_string(),
            paths::identity(&root.join(*name))?,
            hex::encode(hash),
        ));
    }
    // Both 48-byte SQLite WalIndexHdr copies must agree on the committed
    // frame and WAL generation. Never use SHM as a source of database pages.
    let mut indexed = None;
    if shm {
        let mut headers = [0u8; 96];
        fs::File::open(dir.join("db.sqlite-shm"))?
            .read_exact(&mut headers)
            .map_err(|_| AppError::Other(JOURNAL.into()))?;
        if headers[..48] != headers[48..] {
            return fail(JOURNAL);
        }
        let frames = u32::from_ne_bytes(headers[16..20].try_into().unwrap());
        indexed = Some(i64::from(frames));
        if frames > 0 {
            let mut wal = [0u8; 32];
            fs::File::open(dir.join("db.sqlite-wal"))?
                .read_exact(&mut wal)
                .map_err(|_| AppError::Other(JOURNAL.into()))?;
            if headers[32..40] != wal[16..24] {
                return fail(JOURNAL);
            }
        }
    }
    let conn = existing(dir)?;
    conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA locking_mode=EXCLUSIVE;")?;
    // SQLite itself rebuilds the WAL index and validates the checksums in
    // private memory. A successful integrity_check alone is insufficient:
    // SQLite silently ignores invalid frames and uncommitted tails.
    let page: u64 = conn.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    let (busy, frames, copied): (i64, i64, i64) =
        conn.query_row("PRAGMA wal_checkpoint(FULL)", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    if busy != 0
        || frames < 0
        || indexed.is_some_and(|n| n != frames)
        || frames != copied
        || wal_len
            != if frames == 0 {
                0
            } else {
                32 + frames as u64 * (24 + page)
            }
    {
        return fail(JOURNAL);
    }
    Ok(Snapshot {
        conn,
        fingerprints,
        _scratch: Some(scratch),
        _guards: inputs.into_iter().map(|(_, f)| f).collect(),
    })
}
