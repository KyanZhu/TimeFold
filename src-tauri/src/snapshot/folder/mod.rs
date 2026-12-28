//! Folder points own a sealed namespace independently of mutable file identities.
mod history;
pub use history::history_diff;
mod restore;
mod scan;
#[cfg(test)]
mod tests;

use crate::{
    config::{BackupTrigger, RetentionRule},
    db::repo,
    store::cas::CasStore,
    AppError,
};
pub use restore::{preview, restore, Preview, Request};
use rusqlite::{params, Connection, OptionalExtension};
pub(crate) use scan::plain;
pub(crate) fn safe_relative(path: &str) -> bool {
    path.split('/').all(scan::safe_name)
}

pub(crate) fn recovery_manifest(
    db: &Connection,
    folder: i64,
    point: i64,
) -> Result<(bool, Vec<(String, u64)>), AppError> {
    let (_, _, tree) = manifest(db, folder, point, true)?;
    let complete = tree.complete();
    let objects = tree
        .entries
        .into_values()
        .filter_map(|e| e.hash.map(|h| (h, e.size)))
        .collect();
    Ok((complete, objects))
}
use scan::{directory, scan};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
};

fn error(msg: &str) -> AppError {
    AppError::Other(msg.into())
}
fn digest(data: &impl Serialize) -> Result<String, AppError> {
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(data)?)))
}

#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Tree {
    entries: BTreeMap<String, Entry>,
    excluded: u64,
    oversized: u64,
}
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Entry {
    hash: Option<String>,
    size: u64,
}

impl Tree {
    fn validate(&self) -> Result<(), AppError> {
        self.validate_until(&|| false)
    }
    fn validate_until(&self, cancelled: &impl Fn() -> bool) -> Result<(), AppError> {
        let mut keys = BTreeSet::new();
        for (path, item) in &self.entries {
            super::hasher::checkpoint(cancelled)?;
            if path.split('/').any(|p| !scan::safe_name(p))
                || !keys.insert(path.to_lowercase())
                || path.rsplit_once('/').is_some_and(|(parent, _)| {
                    !self.entries.get(parent).is_some_and(|e| e.hash.is_none())
                })
                || match &item.hash {
                    None => item.size != 0,
                    Some(h) => h.len() != 64 || !h.bytes().all(|b| b.is_ascii_hexdigit()),
                }
            {
                return Err(error("Invalid folder manifest"));
            }
        }
        Ok(())
    }
    fn complete(&self) -> bool {
        self.excluded == 0 && self.oversized == 0
    }
    fn ensure(&self, other: &Self) -> Result<(), AppError> {
        if self == other {
            Ok(())
        } else {
            Err(error("Folder changed during operation"))
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    path: String,
    directory: bool,
    kind: &'static str,
    size: u64,
}

fn changes(before: &Tree, after: &Tree, all: bool) -> Vec<Change> {
    let mut result = Vec::new();
    for path in before
        .entries
        .keys()
        .chain(after.entries.keys())
        .collect::<BTreeSet<_>>()
    {
        let old = before.entries.get(path);
        let new = after.entries.get(path);
        let kind = match (old, new) {
            (None, _) => "added",
            (_, None) => "removed",
            (a, b) if a != b => "modified",
            _ if all => "unchanged",
            _ => continue,
        };
        let entry = new.or(old).unwrap();
        result.push(Change {
            path: path.clone(),
            directory: entry.hash.is_none(),
            kind,
            size: entry.size,
        });
    }
    result
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Point {
    id: i64,
    created_at: i64,
    source: String,
    note: Option<String>,
    excluded: u64,
    oversized: u64,
    entries: Vec<Change>,
}
#[derive(Debug, Serialize, Default)]
pub struct Timeline {
    points: Vec<Point>,
    files: Vec<history::FilePoint>,
    initial: history::Initial,
    unavailable: usize,
}

fn folder(db: &Connection, id: i64) -> Result<repo::Folder, AppError> {
    let mut folder = repo::get_folder(db, id)?
        .filter(|f| f.deleted_at.is_none())
        .ok_or_else(|| error("Folder not found"))?;
    // The legacy row mapper defaults unreadable settings. Scans and restores
    // must not silently lose exclusions when a config is damaged.
    let json: String = db.query_row("SELECT config_json FROM folders WHERE id=?", [id], |row| {
        row.get(0)
    })?;
    folder.config = serde_json::from_str(&json)?;
    Ok(folder)
}

// Before unlinking any object, establish that every manifest is accounted
// for by the pin index. This does not read or decompress unrelated blobs.
pub(crate) fn verify_manifest_pins(db: &Connection, only: Option<i64>) -> Result<(), AppError> {
    let mut stmt =
        db.prepare("SELECT folder_id,id FROM folder_points WHERE ?1 IS NULL OR folder_id=?1")?;
    let mut rows = stmt.query([only])?;
    while let Some(row) = rows.next()? {
        manifest(db, row.get(0)?, row.get(1)?, false)?;
    }
    Ok(())
}

fn manifest(
    db: &Connection,
    folder_id: i64,
    id: i64,
    require_count: bool,
) -> Result<(i64, String, Tree), AppError> {
    let (at, source, json, checksum): (i64, String, String, String) = db.query_row(
        "SELECT created_at,source,manifest,checksum FROM folder_points WHERE folder_id=? AND id=?",
        params![folder_id, id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    if digest(&(folder_id, id, at, &source, &json))? != checksum {
        return Err(error("Invalid folder manifest"));
    }
    let tree: Tree = serde_json::from_str(&json)?;
    tree.validate()?;
    let mut stmt = db.prepare(
        "SELECT content_hash FROM point_objects JOIN cas_refs USING(content_hash)
                             WHERE point_id=? AND (NOT ? OR ref_count>0)",
    )?;
    let pins = stmt
        .query_map(params![id, require_count], |r| r.get::<_, String>(0))?
        .collect::<Result<BTreeSet<_>, _>>()?;
    let expected = tree
        .entries
        .values()
        .filter_map(|e| e.hash.as_ref())
        .collect::<BTreeSet<_>>();
    if pins.iter().ne(expected) {
        return Err(error("Invalid folder manifest"));
    }
    Ok((at, source, tree))
}

fn read_point(
    db: &Connection,
    cas: &CasStore,
    folder_id: i64,
    id: i64,
    verified: &mut HashMap<String, u64>,
) -> Result<(Point, Tree), AppError> {
    let (at, source, tree) = manifest(db, folder_id, id, true)?;
    for entry in tree.entries.values() {
        if let Some(h) = &entry.hash {
            if !verified.contains_key(h) {
                verified.insert(h.clone(), cas.get_verified(h)?.len() as u64);
            }
            if verified[h] != entry.size {
                return Err(error("Invalid folder manifest"));
            }
        }
    }
    Ok((
        Point {
            id,
            created_at: at,
            source,
            note: db
                .query_row(
                    "SELECT note FROM folder_point_notes WHERE point_id=?",
                    [id],
                    |r| r.get(0),
                )
                .optional()?,
            excluded: tree.excluded,
            oversized: tree.oversized,
            entries: Vec::new(),
        },
        tree,
    ))
}

// Migration must preserve every point, including inactive folders.
pub(crate) fn verify_all(db: &Connection, cas: &CasStore) -> Result<(), AppError> {
    let mut stmt = db.prepare("SELECT folder_id,id FROM folder_points")?;
    let mut rows = stmt.query([])?;
    let mut verified = HashMap::new();
    while let Some(row) = rows.next()? {
        read_point(db, cas, row.get(0)?, row.get(1)?, &mut verified)?;
    }
    Ok(())
}

pub fn timeline(db: &Connection, cas: &CasStore, folder_id: i64) -> Result<Timeline, AppError> {
    let created = folder(db, folder_id)?.created_at;
    let mut stmt =
        db.prepare("SELECT id FROM folder_points WHERE folder_id=? ORDER BY created_at,id")?;
    let mut result = Timeline {
        files: history::files(db, cas, folder_id)?,
        ..Timeline::default()
    };
    let mut previous = Tree::default();
    let mut verified = HashMap::new();
    let mut legacy = None;
    for id in stmt.query_map([folder_id], |r| r.get(0))? {
        match read_point(db, cas, folder_id, id?, &mut verified) {
            Ok((mut point, tree)) => {
                if point.source == "initial" && result.points.is_empty() && result.unavailable == 0
                {
                    legacy = Some(history::initial(
                        db,
                        folder_id,
                        created,
                        &result.files,
                        Some((&point, &tree)),
                    )?);
                }
                point.entries = changes(&previous, &tree, true);
                result.points.push(point);
                previous = tree;
            }
            Err(_) => result.unavailable += 1,
        }
    }
    result.initial = match legacy {
        Some(batch) => batch,
        None => history::initial(db, folder_id, created, &result.files, None)?,
    };
    if let Some(point) = result.points.iter().find(|p| p.source == "first-scan") {
        result.initial.point_id = Some(point.id);
    }
    result.points.reverse();
    Ok(result)
}

fn prune(db: &Connection, id: i64, rule: &RetentionRule, now: i64) -> Result<(), AppError> {
    match *rule {
        RetentionRule::TimeBased { days } | RetentionRule::Hybrid { days, .. } => {
            db.execute(
                "DELETE FROM folder_points WHERE folder_id=? AND created_at<?",
                params![id, now - i64::from(days) * 86_400_000],
            )?;
        }
        _ => {}
    }
    if let RetentionRule::KeepLast { count } | RetentionRule::Hybrid { count, .. } = *rule {
        db.execute(
            "DELETE FROM folder_points WHERE id IN (
            SELECT id FROM folder_points WHERE folder_id=? ORDER BY id DESC LIMIT -1 OFFSET ?
        )",
            params![id, count],
        )?;
    }
    Ok(())
}

// The caller holds the shared DB mutex throughout, including CAS operations,
// so GC, watcher batches and other restores cannot race publication.
pub fn capture(
    db: &Connection,
    cas: &CasStore,
    folder_id: i64,
    source: &str,
) -> Result<Option<i64>, AppError> {
    capture_checked(db, cas, folder_id, source, None, || {})
}

pub fn capture_manual(
    db: &Connection,
    cas: &CasStore,
    folder_id: i64,
    note: Option<&str>,
) -> Result<Option<i64>, AppError> {
    capture_checked(db, cas, folder_id, "manual", note, || {})
}

pub fn set_note(
    db: &Connection,
    folder_id: i64,
    id: i64,
    note: Option<&str>,
) -> Result<(), AppError> {
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM folder_points WHERE id=? AND folder_id=?)",
        params![id, folder_id],
        |r| r.get(0),
    )?;
    if !exists {
        return Err(error("Invalid folder manifest"));
    }
    if let Some(value) = note.map(str::trim).filter(|s| !s.is_empty()) {
        db.execute(
            "INSERT INTO folder_point_notes(point_id,note) VALUES(?,?)
            ON CONFLICT(point_id) DO UPDATE SET note=excluded.note",
            params![id, value],
        )?;
    } else {
        db.execute("DELETE FROM folder_point_notes WHERE point_id=?", [id])?;
    }
    Ok(())
}

fn capture_checked(
    db: &Connection,
    cas: &CasStore,
    folder_id: i64,
    source: &str,
    note: Option<&str>,
    before_recheck: impl FnOnce(),
) -> Result<Option<i64>, AppError> {
    capture_until(
        CaptureDb::Held(db),
        cas,
        folder_id,
        source,
        note,
        before_recheck,
        || false,
    )
}

// Manual captures/restore already own the connection. Automatic captures
// release it for both tree walks. Never publish across a changed policy,
// a competing point or GC invalidating a verified unpinned object.
pub(crate) enum CaptureDb<'a> {
    Held(&'a Connection),
    Shared(&'a std::sync::Mutex<Connection>),
}

impl CaptureDb<'_> {
    fn with<T>(&self, f: impl FnOnce(&Connection) -> Result<T, AppError>) -> Result<T, AppError> {
        match self {
            Self::Held(db) => f(db),
            Self::Shared(db) => {
                let guard = db.lock().map_err(|_| error("db lock poisoned"))?;
                f(&guard)
            }
        }
    }
}

fn last_id(db: &Connection, id: i64) -> Result<Option<i64>, AppError> {
    Ok(db.query_row(
        "SELECT MAX(id) FROM folder_points WHERE folder_id=?",
        [id],
        |row| row.get(0),
    )?)
}

pub(crate) fn capture_until(
    access: CaptureDb<'_>,
    cas: &CasStore,
    folder_id: i64,
    source: &str,
    note: Option<&str>,
    before_recheck: impl FnOnce(),
    cancelled: impl Fn() -> bool,
) -> Result<Option<i64>, AppError> {
    cas.check_library()?;
    let auto = source != "manual";
    let overrides = |db: &Connection| {
        auto.then(|| scan::Overrides::read(db, folder_id))
            .transpose()
    };
    let (f, policy, previous, epoch) = access.with(|db| {
        super::hasher::checkpoint(&cancelled)?;
        Ok((
            folder(db, folder_id)?,
            overrides(db)?,
            last_id(db, folder_id)?,
            cas.removals(),
        ))
    })?;
    if !f.active {
        return Err(error("Folder not found"));
    }
    if auto && (f.paused || matches!(f.config.trigger, BackupTrigger::Manual)) {
        return Ok(None);
    }
    if matches!(
        f.config.retention,
        RetentionRule::KeepLast { count: 0 } | RetentionRule::Hybrid { count: 0, .. }
    ) {
        return Err(error("Folder retention is zero"));
    }
    let root = Path::new(&f.path);
    let walk = || scan::scan_until(root, Some(&f), policy.as_ref(), &cancelled);
    let tree = walk()?;
    let mut verified = HashMap::new();
    for (path, entry) in &tree.entries {
        if cancelled() {
            return Ok(None);
        }
        let Some(h) = &entry.hash else { continue };
        if let Some(size) = verified.get(h) {
            if *size != entry.size {
                return Err(error("Invalid folder manifest"));
            }
            continue;
        }
        if !cas.exists(h) {
            let file = root.join(path);
            directory(file.parent().unwrap())?;
            plain(&file)?;
            let (bytes, hash) = super::hasher::read_until(&file, &cancelled)?;
            if hash != *h {
                return Err(error("Folder changed during operation"));
            }
            let compress = f.config.compression_enabled.unwrap_or(false);
            if let Some(staged) = cas.stage(h, &bytes, compress, &cancelled)? {
                access.with(|db| {
                    super::hasher::checkpoint(&cancelled)?;
                    db.execute("INSERT OR IGNORE INTO cas_refs(content_hash,size_bytes,ref_count) VALUES (?,?,0)",
                        params![h, entry.size])?;
                    cas.publish(staged)
                })?;
            }
        }
        cas.verify_until(h, entry.size, &cancelled)?;
        verified.insert(h.clone(), entry.size);
    }
    before_recheck();
    tree.ensure(&walk()?)?;
    access.with(|db| {
        if cancelled() { return Ok(None); }
        let current = folder(db, folder_id)?;
        if !current.active || (auto && current.paused) || current.path != f.path
            || serde_json::to_string(&current.config)? != serde_json::to_string(&f.config)?
            || policy != overrides(db)? || previous != last_id(db, folder_id)? || epoch != cas.removals() {
            return Err(error("Folder changed during operation"));
        }
        let now = repo::now_unix();
        cas.check_library()?;
        let tx = db.unchecked_transaction()?;
        prune(&tx, folder_id, &f.config.retention, now)?;
        let latest: Option<i64> = tx
            .query_row(
                "SELECT id FROM folder_points WHERE folder_id=? ORDER BY id DESC LIMIT 1",
                [folder_id],
                |r| r.get(0),
            )
            .optional()?;
        let unchanged = latest
            .and_then(|id| manifest(&tx, folder_id, id, true).ok())
            .is_some_and(|(_, _, last)| last.entries == tree.entries);
        let saved = if unchanged {
            None
        } else {
            let json = serde_json::to_string(&tree)?;
            tx.execute("INSERT INTO folder_points(folder_id,created_at,source,manifest,checksum) VALUES(?,?,?,?,'')",
                params![folder_id,now,source,json])?;
            let id = tx.last_insert_rowid();
            let seal = digest(&(folder_id, id, now, source, json))?;
            tx.execute(
                "UPDATE folder_points SET checksum=? WHERE id=?",
                params![seal, id],
            )?;
            let mut pin = tx.prepare("INSERT INTO point_objects VALUES(?,?)")?;
            for (h, size) in &verified {
                if cancelled() { return Ok(None); }
                tx.execute("INSERT OR IGNORE INTO cas_refs(content_hash,size_bytes,ref_count) VALUES (?,?,0)", params![h, size])?;
                pin.execute(params![id, h])?;
            }
            if note.is_some() {
                set_note(&tx, folder_id, id, note)?;
            }
            Some(id)
        };
        prune(&tx, folder_id, &f.config.retention, now)?;
        if cancelled() { return Ok(None); }
        tx.commit()?;
        Ok(saved)
    })
}
