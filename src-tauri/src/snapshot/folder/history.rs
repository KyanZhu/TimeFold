//! File observations never authorize a folder restore. Only a sealed manifest
//! can establish membership, including empty directories and removed paths.
use super::*;
use crate::diff::{compute, DiffResult};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FilePoint {
    pub(super) id: i64,
    file_id: i64,
    pub(super) path: String,
    size: i64,
    created_at: i64,
    source: String,
    note: Option<String>,
    pub(super) available: bool,
    pub(super) kind: &'static str,
}

pub(super) fn files(
    db: &Connection,
    cas: &CasStore,
    folder_id: i64,
) -> Result<Vec<FilePoint>, AppError> {
    // Look up the first rename after a version, not the current file name.
    // Read soft-deleted files too. Retention may have removed earlier versions.
    let mut renames: HashMap<i64, Vec<(i64, String)>> = HashMap::new();
    let mut stmt = db.prepare(
        "SELECT file_id, at, old_rel_path FROM rename_events r JOIN files f ON f.id=r.file_id
         WHERE f.folder_id=? ORDER BY at,r.id",
    )?;
    let mut rows = stmt.query([folder_id])?;
    while let Some(row) = rows.next()? {
        renames
            .entry(row.get(0)?)
            .or_default()
            .push((row.get(1)?, row.get(2)?));
    }
    let mut stmt = db.prepare(
        "SELECT s.id,s.file_id,f.rel_path,s.size_bytes,s.created_at,s.source,s.note,s.content_hash,
                LAG(s.content_hash) OVER (PARTITION BY s.file_id ORDER BY s.created_at,s.id),
                COALESCE(c.ref_count,0)>0
         FROM files f JOIN snapshots s ON s.file_id=f.id
         LEFT JOIN cas_refs c ON c.content_hash=s.content_hash
         WHERE f.folder_id=? ORDER BY s.created_at DESC,s.id DESC",
    )?;
    let mut present = HashMap::new();
    let points = stmt.query_map([folder_id], |row| {
        let file_id = row.get(1)?;
        let created_at = row.get(4)?;
        let hash: String = row.get(7)?;
        let previous: Option<String> = row.get(8)?;
        let path = match renames
            .get(&file_id)
            .and_then(|list| list.get(list.partition_point(|(at, _)| *at <= created_at)))
        {
            Some((_, old)) => old.clone(),
            None => row.get(2)?,
        };
        // Do not decompress the entire legacy library on every watcher event.
        // Verify bytes on demand before showing a diff.
        let available = row.get::<_, bool>(9)?
            && *present.entry(hash.clone()).or_insert_with(|| {
                hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) && cas.exists(&hash)
            });
        Ok(FilePoint {
            id: row.get(0)?,
            file_id,
            path,
            size: row.get(3)?,
            created_at,
            source: row.get(5)?,
            note: row.get(6)?,
            available,
            kind: match previous {
                None => "added",
                Some(old) if old == hash => "unchanged",
                _ => "modified",
            },
        })
    })?;
    Ok(points.collect::<Result<_, _>>()?)
}

// Both sides are saved bytes. The watched directory may even be offline.
// A path supplied by the UI is only a key in a verified manifest.
pub fn history_diff(
    db: &Connection,
    cas: &CasStore,
    folder_id: i64,
    scope: &str,
    id: i64,
    path: &str,
) -> Result<DiffResult, AppError> {
    folder(db, folder_id)?;
    let (old, new) = match scope {
        "file" => {
            let (file_id, at, hash, size): (i64, i64, String, i64) = db.query_row(
                "SELECT s.file_id,s.created_at,s.content_hash,s.size_bytes FROM snapshots s
                 JOIN files f ON f.id=s.file_id WHERE f.folder_id=? AND s.id=?",
                params![folder_id, id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            let prev: Option<(String,i64)> = db.query_row(
                "SELECT content_hash,size_bytes FROM snapshots WHERE file_id=? AND (created_at,id)<(?,?)
                 ORDER BY created_at DESC,id DESC LIMIT 1", params![file_id,at,id],
                |r| Ok((r.get(0)?,r.get(1)?))).optional()?;
            let bytes = |(h, len): (String, i64)| {
                let bytes = cas.get_verified(&h)?;
                if bytes.len() as i64 != len {
                    return Err(error("Invalid snapshot size"));
                }
                Ok(bytes)
            };
            (
                prev.map(bytes).transpose()?.unwrap_or_default(),
                bytes((hash, size))?,
            )
        }
        "folder" => {
            let mut verified = HashMap::new();
            let (point, current) = read_point(db, cas, folder_id, id, &mut verified)?;
            let mut stmt = db.prepare("SELECT id FROM folder_points WHERE folder_id=? AND (created_at,id)<(?,?) ORDER BY created_at DESC,id DESC")?;
            let mut previous = Tree::default();
            for candidate in
                stmt.query_map(params![folder_id, point.created_at, id], |r| r.get(0))?
            {
                if let Ok((_, tree)) = read_point(db, cas, folder_id, candidate?, &mut verified) {
                    previous = tree;
                    break;
                }
            }
            let bytes = |tree: &Tree| match tree.entries.get(path).and_then(|e| e.hash.as_ref()) {
                Some(hash) => cas.get_verified(hash),
                None => Ok(Vec::new()),
            };
            (bytes(&previous)?, bytes(&current)?)
        }
        _ => return Err(error("Unknown history scope")),
    };
    Ok(compute(&old, &new))
}
