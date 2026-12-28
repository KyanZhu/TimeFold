//! Never open a source with sidecars through SQLite, even in read-only mode.
//! On Windows hold deny-write/delete handles until the private view is dropped.
use super::*;
#[cfg(windows)]
mod wal;

pub(super) struct Snapshot {
    pub conn: Connection,
    pub fingerprints: Vec<(String, String, String)>,
    #[cfg(windows)]
    _scratch: Option<tempfile::TempDir>,
    _guards: Vec<fs::File>,
}

pub(super) fn guard(path: &Path) -> Result<fs::File> {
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

fn sidecars(root: &Path) -> Result<(bool, bool)> {
    if present(root, "db.sqlite-journal")? {
        return fail(ROLLBACK);
    }
    let wal = present(root, "db.sqlite-wal")?;
    let shm = present(root, "db.sqlite-shm")?;
    if shm && !wal {
        return fail(ORPHAN);
    }
    Ok((wal, shm))
}

// For an existing library, before the first SQLite open. Callers must
// serialize startup and pin the library identity across preflight and open.
// The guards end here. This does not authorize activation or check the CAS.
#[cfg(windows)]
pub(in crate::storage) fn check_closed_wal(root: &Path) -> Result<()> {
    let root = paths::directory(root)?;
    let path = root.join("db.sqlite");
    if !paths::plain(&path)?.is_file() {
        return fail(ROOT);
    }
    let db = guard(&path)?;
    let (wal, shm) = sidecars(&root)?;
    if wal {
        let view = isolated(None, &root, db, shm)?;
        view.conn.execute_batch("PRAGMA query_only=ON")?;
        transfer::database_hash(&view.conn)?;
    }
    Ok(())
}

pub(super) fn open(_storage: &Storage, root: &Path) -> Result<Snapshot> {
    reader(_storage, root, false)
}

pub(super) fn reader(_storage: &Storage, root: &Path, diagnosis: bool) -> Result<Snapshot> {
    let db = guard(&root.join("db.sqlite"))?;
    let (wal, shm) = sidecars(root)?;
    if wal {
        #[cfg(windows)]
        return isolated(Some(_storage), root, db, shm);
        // Other platforms lack the Windows deny-write/delete guarantee.
        #[cfg(not(windows))]
        return fail(JOURNAL);
    }
    if !diagnosis && db.metadata()?.permissions().readonly() {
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
fn copy_input(input: &mut fs::File, path: &Path) -> Result<Vec<u8>> {
    use std::io::Seek;
    input.rewind()?;
    let mut output = fs::File::create_new(path)?;
    if std::io::copy(input, &mut output)? != input.metadata()?.len() {
        return fail(REPLACED);
    }
    drop(output);
    input.rewind()?;
    let hash = transfer::digest(input)?;
    if transfer::digest(fs::File::open(path)?)? != hash {
        return fail(REPLACED);
    }
    Ok(hash)
}

#[cfg(windows)]
fn isolated(storage: Option<&Storage>, root: &Path, db: fs::File, shm: bool) -> Result<Snapshot> {
    let (conn, scratch, mut inputs, fingerprints) = private_copy(storage, root, db, true, shm)?;
    let (pair, index) = inputs.split_at_mut(2);
    wal::check(
        &conn,
        scratch.path(),
        pair,
        index.first_mut().map(|(_, f)| f),
    )?;
    Ok(Snapshot {
        conn,
        fingerprints,
        _scratch: Some(scratch),
        _guards: inputs.into_iter().map(|(_, f)| f).collect(),
    })
}

// Only the evidence exporter can use this second, independent scratch copy.
// No selection or startup path can receive an unproven snapshot.
#[cfg(windows)]
pub(super) fn evidence(storage: &Storage, root: &Path) -> Result<Snapshot> {
    let db = guard(&root.join("db.sqlite"))?;
    let (wal, shm) = match sidecars(root) {
        Err(AppError::Other(e)) if e == ORPHAN => (false, true),
        Ok((false, _)) => return fail(REPLACED),
        result => result?,
    };
    let (conn, scratch, inputs, fingerprints) = private_copy(Some(storage), root, db, wal, shm)?;
    conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA locking_mode=EXCLUSIVE;")?;
    if wal {
        let (busy, frames, copied): (i64, i64, i64) =
            conn.query_row("PRAGMA wal_checkpoint(FULL)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
        if busy != 0 || frames < 0 || frames != copied {
            return fail(JOURNAL);
        }
    }
    Ok(Snapshot {
        conn,
        fingerprints,
        _scratch: Some(scratch),
        _guards: inputs.into_iter().map(|(_, f)| f).collect(),
    })
}

#[cfg(windows)]
type Scratch = (
    Connection,
    tempfile::TempDir,
    Vec<(&'static str, fs::File)>,
    Vec<(String, String, String)>,
);

#[cfg(windows)]
fn private_copy(
    storage: Option<&Storage>,
    root: &Path,
    db: fs::File,
    wal: bool,
    shm: bool,
) -> Result<Scratch> {
    let mut inputs = vec![("db.sqlite", db)];
    if wal {
        inputs.push(("db.sqlite-wal", guard(&root.join("db.sqlite-wal"))?));
    }
    if shm {
        inputs.push(("db.sqlite-shm", guard(&root.join("db.sqlite-shm"))?));
    }
    let scratch_root = paths::directory(&std::env::temp_dir())?;
    if scratch_root.starts_with(root)
        || storage.is_some_and(|s| {
            s.libraries().any(|lib| scratch_root.starts_with(&lib.path))
                || s.protected_controls()
                    .iter()
                    .any(|p| scratch_root.starts_with(p))
        })
    {
        return fail(CONFLICT);
    }
    let scratch = tempfile::tempdir_in(scratch_root)?;
    let dir = scratch.path();
    let mut fingerprints = vec![];
    for (name, input) in &mut inputs {
        // SHM is evidence for the commit boundary and consent. Never let
        // SQLite read a pre-existing index in either scratch directory.
        let hash = if *name == "db.sqlite-shm" {
            transfer::digest(input)?
        } else {
            copy_input(input, &dir.join(*name))?
        };
        fingerprints.push((
            name.to_string(),
            paths::identity(&root.join(*name))?,
            hex::encode(hash),
        ));
    }
    Ok((existing(dir)?, scratch, inputs, fingerprints))
}
