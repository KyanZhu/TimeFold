//! Each v2 library carries its own immutable journal and activation receipt.
//! The installation stores just the last directory. Never follow a path in
//! an imported journal. Only a locally anchored library can resume a request.
use super::*;
use crate::db::repo;
use sha2::{Digest, Sha256};

pub(super) const META: &str = ".storage-v2";
pub(super) const JOURNAL: &str = "journal.json";
pub(super) const RECEIPT: &str = "activation.json";
const BIND: &str = "storage.v2.receipt";
const PLACE: &str = "storage.v2.location";
const EXCLUSIONS: &str = "storage.v2.exclusions";
const REQUEST: &str = "storage.v2.request";
const MISSING: &str = "storageRecordsMissing";
const INVALID: &str = "storageRecordsInvalid";
const LOST: &str = "storageLocationLost";
const PENDING: &str = "storageOperationPending";

#[derive(Clone, Debug)]
pub(super) struct Local {
    pub preference: PathBuf,
    stamp: String,
    pub(super) remembered: Option<PathBuf>,
}

#[derive(Serialize, Deserialize, PartialEq, Clone)]
#[serde(deny_unknown_fields)]
struct Entry {
    event: String,
    id: String,
    previous: Option<Receipt>,
}
#[derive(Serialize, Deserialize, PartialEq, Clone)]
#[serde(deny_unknown_fields)]
struct Receipt {
    version: u32,
    id: String,
    entries: usize,
    digest: String,
}

fn invalid() -> AppError {
    AppError::Other(INVALID.into())
}
fn bytes(p: &Path) -> Result<Vec<u8>> {
    paths::check_components(p)?;
    if !p.try_exists()? || !paths::plain(p)?.is_file() {
        return fail(INVALID);
    }
    Ok(fs::read(p)?)
}
fn read<T: serde::de::DeserializeOwned>(p: &Path) -> Result<T> {
    serde_json::from_slice(&bytes(p)?).map_err(|_| invalid())
}
fn preference(p: &Path) -> Result<Option<PathBuf>> {
    paths::check_components(p)?;
    if !p.try_exists()? {
        return Ok(None);
    }
    let root: PathBuf = read(p)?;
    if !root.is_absolute() || root.parent().is_none() {
        return fail(INVALID);
    }
    Ok(Some(root))
}

fn remember(local: &Local, root: &Path) -> Result<()> {
    let p = &local.preference;
    let prior = preference(p)?;
    if prior.is_some() && prior != local.remembered {
        return fail("storageSelectionChanged");
    }
    if prior.as_deref() == Some(root) {
        return Ok(());
    }
    let temp = p.with_file_name(format!(".timefold-{}.tmp", new_id()));
    write_new(&temp, &serde_json::to_vec(root)?)?;
    if preference(p)? != prior {
        return fail("storageSelectionChanged");
    }
    if prior.is_none() {
        paths::publish(&temp, p)?;
    } else {
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            use windows_sys::Win32::Storage::FileSystem::{
                MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
            };
            let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
            if unsafe {
                MoveFileExW(
                    wide(&temp).as_ptr(),
                    wide(p).as_ptr(),
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                )
            } == 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        #[cfg(not(windows))]
        fs::rename(&temp, p)?;
    }
    paths::sync_dir(p.parent().ok_or_else(invalid)?)?;
    if preference(p)?.as_deref() != Some(root) {
        return fail(LOST);
    }
    Ok(())
}

pub(super) fn present(root: &Path) -> Result<bool> {
    let p = root.join(META);
    paths::check_components(&p)?;
    Ok(p.try_exists()?)
}

fn entries(lib: &Library) -> Result<(Vec<Entry>, Receipt, String)> {
    let m = lib.path.join(META);
    for file in [JOURNAL, RECEIPT] {
        let p = m.join(file);
        paths::check_components(&p)?;
        if !p.try_exists()? {
            return fail(MISSING);
        }
    }
    let list = bytes(&m.join(JOURNAL))?;
    let events: Vec<Entry> = serde_json::from_slice(&list).map_err(|_| invalid())?;
    let raw = bytes(&m.join(RECEIPT))?;
    let receipt: Receipt = serde_json::from_slice(&raw).map_err(|_| invalid())?;
    if receipt.version != 2
        || receipt.id != lib.id
        || receipt.entries != events.len()
        || events.last().map(|e| &e.id) != Some(&lib.id)
        || events.iter().enumerate().any(|(i, e)| {
            Uuid::parse_str(&e.id).is_err()
                || !(matches!(e.event.as_str(), "wal-copy" | "migration")
                    || i == 0 && matches!(e.event.as_str(), "created" | "upgrade" | "recovery"))
        })
        || receipt.digest != hex::encode(Sha256::digest(&list))
    {
        return fail(INVALID);
    }
    for (i, event) in events.iter().enumerate() {
        match &event.previous {
            None if i == 0 => (),
            Some(prior)
                if i != 0
                    && prior.id == events[i - 1].id
                    && prior.version == 2
                    && prior.entries == i
                    && prior.digest
                        == hex::encode(Sha256::digest(serde_json::to_vec(&events[..i])?)) =>
            {
                ()
            }
            _ => return fail(INVALID),
        }
    }
    Ok((events, receipt, hex::encode(Sha256::digest(&raw))))
}

pub(super) fn stamp(lib: &Library) -> Result<String> {
    Ok(entries(lib)?.2)
}

fn anchor(lib: &Library) -> Result<String> {
    let mut ids = Vec::new();
    for p in [
        lib.path.clone(),
        lib.path.join("db.sqlite"),
        lib.path.join("cas"),
        lib.path.join(MARKER),
        lib.path.join(META),
        lib.path.join(META).join(JOURNAL),
        lib.path.join(META).join(RECEIPT),
    ] {
        paths::check_components(&p)?;
        ids.push(paths::identity(&p)?);
    }
    Ok(serde_json::to_string(&(&lib.path, ids))?)
}

pub(super) fn verify(db: &Connection, lib: &Library, local: bool) -> Result<()> {
    if repo::get_setting(db, KEY)?.as_ref() != Some(&lib.id)
        || repo::get_setting(db, BIND)?.as_ref() != Some(&stamp(lib)?)
    {
        return fail(INVALID);
    }
    let location = repo::get_setting(db, PLACE)?.ok_or_else(invalid)?;
    let (path, ids): (PathBuf, Vec<String>) =
        serde_json::from_str(&location).map_err(|_| invalid())?;
    if !path.is_absolute() || ids.len() != 7 || ids.iter().any(String::is_empty) {
        return fail(INVALID);
    }
    if local && location != anchor(lib)? {
        return fail(LOST);
    }
    if !local && repo::get_setting(db, REQUEST)?.is_some() {
        return fail(PENDING);
    }
    Ok(())
}

pub(super) fn bind(db: &Connection, lib: &Library) -> Result<()> {
    repo::set_setting(db, PLACE, &anchor(lib)?)?;
    verify(db, lib, true)
}

pub(super) fn create(
    db: &Connection,
    lib: &Library,
    event: &str,
    source: Option<&Library>,
) -> Result<()> {
    if event == "upgrade" {
        capacity(transfer::estimate(&lib.path, db)?, paths::free(&lib.path)?)?;
    }
    let dir = lib.path.join(META);
    paths::check_components(&dir)?;
    let _root = paths::pin(&lib.path)?;
    fs::create_dir(&dir)?;
    let _records = paths::pin(&dir)?;
    if event == "upgrade" {
        // A complete, independently verified pre-upgrade snapshot. It has
        // no live activation and is never carried into a new migration.
        let backup = dir.join("before-upgrade");
        fs::create_dir(&backup)?;
        let _backup = paths::pin(&backup)?;
        let (copy, _) = transfer::copy_verified(&lib.path, &backup, db)?;
        transfer::verify_existing(&copy, &backup)?;
        drop(copy);
        write_new(&backup.join(MARKER), lib.id.as_bytes())?;
        paths::sync_dir(&backup)?;
    }
    // Carry the entire verified chain, including prior activation receipts.
    // Never import a v1 installation's unrelated library decisions.
    let (mut list, previous) = match source {
        Some(source) => {
            let (list, receipt, _) = entries(source)?;
            (list, Some(receipt))
        }
        None => (vec![], None),
    };
    list.push(Entry {
        event: event.into(),
        id: lib.id.clone(),
        previous,
    });
    let journal = serde_json::to_vec(&list)?;
    let receipt = Receipt {
        version: 2,
        id: lib.id.clone(),
        entries: list.len(),
        digest: hex::encode(Sha256::digest(&journal)),
    };
    write_new(&dir.join(JOURNAL), &journal)?;
    let raw = serde_json::to_vec(&receipt)?;
    write_new(&dir.join(RECEIPT), &raw)?;
    paths::sync_dir(&dir)?;
    paths::sync_dir(&lib.path)?;
    let tx = db.unchecked_transaction()?;
    repo::set_setting(&tx, BIND, &hex::encode(Sha256::digest(&raw)))?;
    bind(&tx, lib)?;
    tx.commit()?;
    Ok(())
}

pub(super) fn no_binding(db: &Connection) -> Result<()> {
    for key in [BIND, PLACE, REQUEST, EXCLUSIONS] {
        if repo::get_setting(db, key)?.is_some() {
            return fail(INVALID);
        }
    }
    Ok(())
}

fn context(
    preferred: &Path,
    preference: PathBuf,
    remembered: Option<PathBuf>,
    lib: Library,
    stamp: String,
) -> Storage {
    Storage {
        whole: Some(Local {
            preference,
            remembered,
            stamp,
        }),
        default: lib.path.clone(),
        preferred: preferred.to_owned(),
        legacy: None,
        seq: 1,
        history: vec![lib.clone()],
        controller: None,
        origins: None,
        incomplete: vec![],
        record: Record {
            active: lib,
            phase: Phase::Ready,
            preserve_history: true,
        },
    }
}

fn load(
    preferred: &Path,
    pref: PathBuf,
    path: &Path,
    remembered: Option<PathBuf>,
) -> Result<Storage> {
    if paths::directory(path)? != path || paths::overlaps(path, &pref) {
        return fail(LOST);
    }
    let id = String::from_utf8(bytes(&path.join(MARKER))?).map_err(|_| invalid())?;
    let default = path == preferred
        || (path.parent() == preferred.parent()
            && path.file_name().unwrap() == std::ffi::OsStr::new(&format!("library-{id}")));
    let lib = Library {
        path: path.to_owned(),
        id,
        default,
    };
    lib.check()?;
    let pending = path.join(COPYING);
    paths::check_components(&pending)?;
    if pending.try_exists()? {
        return fail(PENDING);
    }
    let seal = stamp(&lib)?;
    Ok(context(preferred, pref, remembered, lib, seal))
}

fn legacy_context(legacy: &Path, local: &Path) -> Result<Storage> {
    let (control, _) = Storage::locations(local)?;
    for dir in [control.join(LOG), receipts(&control)] {
        paths::check_components(&dir)?;
        if !dir.try_exists()? {
            return fail(MISSING);
        }
    }
    Storage::diagnosis_context(legacy, local).map_err(|e| match &e {
        AppError::Io(err) if err.kind() == std::io::ErrorKind::NotFound => {
            AppError::Other(MISSING.into())
        }
        AppError::Other(s) if s.starts_with("storage") => e,
        AppError::Io(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            AppError::Other("storageAccessDenied".into())
        }
        _ => invalid(),
    })
}

fn previous_authority(prior: &Storage) -> Result<()> {
    prior.ready_for_review()?;
    prior.check_external_controller()?;
    let lib = &prior.record.active;
    if let Some(seq) = prior.original_generation(&lib.path).filter(|n| *n > 0) {
        let saved = Storage::read(&lib.path)?.ok_or_else(invalid)?;
        saved.receipts_match(false)?;
        if saved.record.phase != Phase::Ready
            || saved.seq != seq
            || saved.history.first() != Some(lib)
        {
            return fail(INVALID);
        }
    } else if lib.path != prior.default && prior.controller.is_none() {
        for p in [lib.path.join(LOG), receipts(&lib.path)] {
            paths::check_components(&p)?;
            if p.try_exists()? {
                return fail(INVALID);
            }
        }
    }
    let pending = lib.path.join(COPYING);
    paths::check_components(&pending)?;
    if pending.try_exists()? {
        return fail(PENDING);
    }
    Ok(())
}

fn located(path: &Path) -> Result<bool> {
    if !paths::watch_drive_available(path).unwrap_or(false)
        || !path.try_exists()?
        || !present(path)?
    {
        return Ok(false);
    }
    let db = path.join("db.sqlite");
    paths::check_components(&db)?;
    Ok(db.try_exists()?)
}

pub(super) fn finish(lib: &Library) -> Result<()> {
    if bytes(&lib.path.join(COPYING))? != lib.id.as_bytes() {
        return fail(PENDING);
    }
    transfer::finish_copy(lib)
}

impl Storage {
    pub(super) fn local_records(&self) -> Result<()> {
        let local = self.whole.as_ref().ok_or_else(invalid)?;
        if let Some(path) = preference(&local.preference)? {
            if local.remembered.as_ref() != Some(&path) {
                return fail("storageSelectionChanged");
            }
        }
        if !self.record.active.id.is_empty() {
            if local.stamp.is_empty() {
                let old =
                    Self::read_log(&self.default, self.origins.is_some())?.ok_or_else(invalid)?;
                if old.record != self.record
                    || old.seq != self.seq
                    || old.history != self.history
                    || old.controller != self.controller
                    || old.origins != self.origins
                {
                    return fail(INVALID);
                }
                old.receipts_match(false)?;
                old.check_external_controller()?;
            } else if local.stamp != stamp(&self.record.active)? {
                return fail(INVALID);
            }
        }
        Ok(())
    }

    pub(super) fn local_ready(&self, db: &Connection) -> Result<()> {
        self.local_records()?;
        verify(db, &self.record.active, true)?;
        if repo::get_setting(db, REQUEST)?.is_some() || self.record.phase != Phase::Ready {
            return fail(PENDING);
        }
        Ok(())
    }

    pub(super) fn request(&mut self, db: &Connection, phase: Phase) -> Result<()> {
        self.local_ready(db)?;
        db.execute(
            "INSERT INTO app_settings(key,value) VALUES(?1,?2)",
            rusqlite::params![REQUEST, serde_json::to_string(&phase)?],
        )?;
        self.record.phase = phase;
        Ok(())
    }

    // Retained roots are lexical exclusions only. They are never opened on
    // startup, and a copied database cannot supply this machine's exclusions.
    fn keep_exclusions(&mut self, db: &Connection, from: &Self) -> Result<()> {
        let mut retained = vec![];
        for old in from.libraries() {
            if old.path != self.record.active.path && !retained.contains(old) {
                retained.push(old.clone());
            }
        }
        repo::set_setting(db, EXCLUSIONS, &serde_json::to_string(&retained)?)?;
        self.history.extend(retained);
        Ok(())
    }

    pub(super) fn publish_local(&self, lib: &Library, conn: &Connection) -> Result<Self> {
        let local = self.whole.as_ref().ok_or_else(invalid)?;
        lib.check()?;
        verify(conn, lib, true)?;
        let _root = paths::pin(&lib.path)?;
        let mut next = load(
            &self.preferred,
            local.preference.clone(),
            &lib.path,
            Some(lib.path.clone()),
        )?;
        next.keep_exclusions(conn, self)?;
        self.local_records()?;
        verify(conn, lib, true)?;
        remember(local, &lib.path)?;
        Ok(next)
    }

    // Consume on the anchored source only, before beginning any transfer.
    // The target never inherits a runnable command. A crash leaves the old
    // location selected until all target verification has succeeded.
    fn open_whole(mut self) -> Result<(Self, Connection, Option<Notice>)> {
        self.local_records()?;
        let lib = &self.record.active;
        self.check_binding()?;
        let mut db = existing(&lib.path)?;
        db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON;")?;
        select::compatible(&db)?;
        verify(&db, lib, true)?;
        if let Some(value) = repo::get_setting(&db, EXCLUSIONS)? {
            let retained: Vec<Library> = serde_json::from_str(&value).map_err(|_| invalid())?;
            if retained.iter().any(|l| {
                !l.path.is_absolute()
                    || l.path.parent().is_none()
                    || l.path == lib.path
                    || Uuid::parse_str(&l.id).is_err()
            }) {
                return fail(INVALID);
            }
            self.history.extend(retained);
        }
        paths::check_watches(&db, &lib.path, paths::LibraryUse::Reopen)?;
        let Some(request) = repo::get_setting(&db, REQUEST)? else {
            drop(db);
            let db = lib.open()?;
            self.local_ready(&db)?;
            return Ok((self, db, None));
        };
        let phase: Phase = serde_json::from_str(&request).map_err(|_| invalid())?;
        let mut notice = match &phase {
            Phase::Selecting(plan) if plan.source == *lib && !plan.recovery => {
                Notice::selection(plan)
            }
            Phase::Queued(plan) if plan.source_id == lib.id && plan.source == lib.path => {
                Notice::new(plan.clone(), None)
            }
            _ => return fail(PENDING),
        };
        if db.execute(
            "DELETE FROM app_settings WHERE key=?1 AND value=?2",
            [REQUEST, &request],
        )? != 1
        {
            return fail(PENDING);
        }
        self.local_ready(&db)?;
        let _source = paths::pin(&lib.path)?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let result: Result<_> = (|| {
            let (target, dest) = match phase {
                Phase::Selecting(plan) => {
                    let dest = self.activate(&plan, Some(&tx))?;
                    let target = plan.activation().clone();
                    if plan.activation() != &plan.target {
                        finish(&target)?;
                    }
                    (target, dest)
                }
                Phase::Queued(plan) => {
                    plan.check(&self, &tx)?;
                    self.local_ready(&tx)?;
                    let dest = transfer::transfer(lib, &plan)?;
                    let target = plan.library();
                    create(&dest, &target, "migration", Some(lib))?;
                    transfer::verify_existing(&dest, &target.path)?;
                    finish(&target)?;
                    (target, dest)
                }
                _ => unreachable!(),
            };
            self.local_ready(&tx)?;
            let next = self.publish_local(&target, &dest)?;
            Ok((next, dest))
        })();
        drop(tx);
        match result {
            Ok((s, dest)) => Ok((s, dest, Some(notice))),
            Err(error) => {
                drop(db);
                let db = lib.open()?;
                self.local_ready(&db)?;
                notice.error = Some(error.to_string());
                Ok((self, db, Some(notice)))
            }
        }
    }

    pub(crate) fn launch_library(
        legacy: &Path,
        local: &Path,
    ) -> Result<(Self, Connection, Option<Notice>)> {
        let pref = local.join("TimeFold-last-library.json");
        let preferred = local.join("TimeFold/data");
        if let Some(path) = preference(&pref)? {
            if !located(&path)? {
                return fail(LOST);
            }
            return load(&preferred, pref, &path, Some(path.clone()))?.open_whole();
        }
        let (control, preferred) = Self::locations(local)?;
        if control == preferred && present(&preferred)? {
            // The hint may have been lost while a different library was
            // active. Do not silently fall back to a retained default.
            return fail(LOST);
        }
        paths::check_components(&receipts(&control))?;
        let fresh = control == preferred
            && !receipts(&control).try_exists()?
            && (!control.try_exists()? || fs::read_dir(&control)?.next().is_none());
        let mut original = None;
        let (lib, db, notice) = if fresh {
            fs::create_dir_all(&control)?;
            paths::directory(&control)?;
            fs::create_dir(control.join("cas"))?;
            fs::File::create_new(control.join("db.sqlite"))?;
            let db = existing(&control)?;
            db::migrations::run(&db)?;
            let lib = Library {
                path: control.clone(),
                id: new_id(),
                default: true,
            };
            tag(&db, &control, &lib.id)?;
            create(&db, &lib, "created", None)?;
            (lib, db, None)
        } else {
            // A missing v1 receipt must never be recreated to authorize an upgrade.
            let prior = legacy_context(legacy, local)?;
            if prior.resolving() {
                return fail("storageOperationPending");
            }
            let lib = prior.record.active.clone();
            if !paths::watch_drive_available(&lib.path)? || !lib.path.try_exists()? {
                return fail(LOST);
            }
            previous_authority(&prior)?;
            if present(&lib.path)? {
                return fail(LOST);
            }
            lib.check_source()?;
            #[cfg(windows)]
            Self::check_before_open(&lib.path)?;
            let db = existing(&lib.path)?;
            db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON; PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE; COMMIT;")?;
            select::compatible(&db)?;
            no_binding(&db)?;
            transfer::database_hash(&db)?;
            transfer::verify_existing(&db, &lib.path)?;
            paths::check_watches(&db, &lib.path, paths::LibraryUse::Reopen)?;
            if repo::get_setting(&db, KEY)?.as_ref() != Some(&lib.id) {
                return fail(INVALID);
            }
            previous_authority(&prior)?;
            create(&db, &lib, "upgrade", None)?;
            original = Some(prior);
            drop(db);
            (lib.clone(), lib.open()?, None)
        };
        let mut s = load(&preferred, pref, &lib.path, None)?;
        s.local_ready(&db)?;
        if let Some(original) = original {
            previous_authority(&original)?;
            s.keep_exclusions(&db, &original)?;
        }
        remember(s.whole.as_ref().unwrap(), &lib.path)?;
        s.whole.as_mut().unwrap().remembered = Some(lib.path);
        Ok((s, db, notice))
    }

    pub(crate) fn library_context(legacy: &Path, local: &Path) -> Result<Self> {
        let pref = local.join("TimeFold-last-library.json");
        let preferred = local.join("TimeFold/data");
        let remembered = preference(&pref)?;
        let path = remembered.as_ref().unwrap_or(&preferred);
        if remembered.is_none() && !present(path)? {
            let mut s = legacy_context(legacy, local)?;
            // A failed legacy startup can diagnose or select another
            // verified library, but must never queue work in the old journal.
            if !located(&s.record.active.path)? {
                s.whole = Some(Local {
                    preference: pref,
                    remembered: None,
                    stamp: String::new(),
                });
                s.legacy = None;
                return Ok(s);
            }
            previous_authority(&s)?;
        }
        if remembered.is_some() && located(path)? {
            let s = load(&preferred, pref.clone(), path, remembered.clone())?;
            // A complete directory copied over the remembered path requires
            // explicit reselection and paused watches, never implicit adoption.
            if !matches!(s.check_binding(),Err(AppError::Other(e)) if e==LOST) {
                return Ok(s);
            }
        }
        // No usable local pointer. A placeholder is not a library and is
        // never opened. Only explicit confirmation may replace the hint.
        let empty = Library {
            path: pref.clone(),
            id: String::new(),
            default: false,
        };
        let mut s = context(&preferred, pref, remembered, empty, String::new());
        s.history.clear();
        Ok(s)
    }
}
