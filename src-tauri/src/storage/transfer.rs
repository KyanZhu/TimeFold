use super::*;
use rusqlite::{
    backup::{Backup, StepResult},
    types::ValueRef,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Read;

// Keep the inventory open-ended for future snapshot manifests and auxiliary
// files. SQLite owns its sidecars. Control records and identity are local.
type Inventory = BTreeMap<PathBuf, Option<u64>>;

fn collect(base: &Path, rel: &Path, out: &mut Inventory) -> Result<()> {
    let dir = base.join(rel);
    for entry in fs::read_dir(&dir)
        .map_err(|e| AppError::Other(format!("Read directory / 读取目录 {}: {e}", dir.display())))?
    {
        let path = rel.join(entry?.file_name());
        if path == Path::new(whole::META)
            || path == Path::new(LOG)
            || path == Path::new(MARKER)
            || [
                "db.sqlite",
                "db.sqlite-wal",
                "db.sqlite-shm",
                "db.sqlite-journal",
            ]
            .iter()
            .any(|name| {
                let expected = Path::new(name);
                path == expected
                    || (cfg!(windows)
                        && path.as_os_str().eq_ignore_ascii_case(expected.as_os_str()))
            })
        {
            continue;
        }
        let item = base.join(&path);
        let m = paths::plain(&item)
            .map_err(|e| AppError::Other(format!("Inspect / 检查 {}: {e}", item.display())))?;
        out.insert(path.clone(), m.is_file().then_some(m.len()));
        if m.is_dir() {
            collect(base, &path, out)?;
        }
    }
    Ok(())
}

fn inventory(base: &Path) -> Result<Inventory> {
    let mut out = Inventory::new();
    collect(base, Path::new(""), &mut out)?;
    Ok(out)
}

pub(super) fn estimate(base: &Path, conn: &Connection) -> Result<u64> {
    let pages: i64 = conn.query_row(
        "SELECT page_count * page_size FROM pragma_page_count, pragma_page_size",
        [],
        |row| row.get(0),
    )?;
    // Reuse the read-only inventory at preview, queue and resume. A missing
    // shard must not leave a partial database in an otherwise empty target.
    let files = inventory(base)?;
    check_objects(conn, |path| match files.get(path) {
        Some(Some(_)) => Ok(true),
        Some(None) => fail(CHANGED),
        None => Ok(false),
    })?;
    Ok(files
        .values()
        .flatten()
        .fold(pages as u64, |total, len| total.saturating_add(*len)))
}

pub(super) fn digest(mut stream: impl Read) -> Result<Vec<u8>> {
    let mut hash = Sha256::new();
    std::io::copy(&mut stream, &mut hash)?;
    Ok(hash.finalize().to_vec())
}

fn copy(base: &Path, target: &Path, files: &Inventory) -> Result<()> {
    for (rel, size) in files {
        let from = base.join(rel);
        let to = target.join(rel);
        paths::plain(&from)?;
        paths::check_components(to.parent().unwrap())?;
        if let Some(size) = size {
            let mut input = fs::File::open(&from)?;
            let mut output = fs::File::create_new(&to)?;
            if std::io::copy(&mut input, &mut output)? != *size {
                return fail("File size changed / 文件大小已变化");
            }
            output.sync_all()?;
        } else {
            fs::create_dir(to)?;
        }
    }
    for (rel, size) in files.iter().rev() {
        let to = target.join(rel);
        if size.is_none() {
            paths::sync_dir(&to)?;
            continue;
        }
        let from = base.join(rel);
        let hash = digest(fs::File::open(&to)?)?;
        if digest(fs::File::open(&from)?)? != hash {
            return fail(format!(
                "File verification failed / 文件校验失败 {}",
                rel.display()
            ));
        }
        // Verify even unreferenced objects, including both encodings if present.
        if rel.starts_with("cas") {
            let name = rel.file_name().unwrap().to_string_lossy();
            let id = name.strip_suffix(".zst").unwrap_or(&name);
            if id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
                let content = if name.ends_with(".zst") {
                    digest(zstd::Decoder::new(fs::File::open(&to)?)?)?
                } else {
                    hash
                };
                if hex::encode(content) != id {
                    return fail(format!("CAS hash mismatch / 内容哈希不匹配 {id}"));
                }
            }
        }
    }
    if inventory(base)? != *files || inventory(target)? != *files {
        return fail("File list changed / 文件清单已变化");
    }
    Ok(())
}

pub(super) fn verify_existing(conn: &Connection, dir: &Path) -> Result<()> {
    check_references(conn, dir, true)
}

fn check_references(conn: &Connection, dir: &Path, verify_bytes: bool) -> Result<()> {
    // A pin belongs to each distinct object in a point, independently of
    // file history. Reject undercounts before activating the destination.
    if conn
        .prepare(
            "WITH refs AS (SELECT content_hash FROM snapshots UNION ALL
                           SELECT content_hash FROM point_objects)
             SELECT 1 FROM refs LEFT JOIN cas_refs USING(content_hash)
             GROUP BY refs.content_hash HAVING COUNT(*) > COALESCE(ref_count, 0)",
        )?
        .exists([])?
    {
        return fail("Missing CAS references / 备份内容引用不完整");
    }
    check_objects(conn, |path| {
        let path = dir.join(path);
        paths::check_components(&path)?;
        if !path.try_exists()? {
            return Ok(false);
        }
        if !paths::plain(&path)?.is_file() {
            return fail(CHANGED);
        }
        if verify_bytes {
            let hash = path
                .file_stem()
                .and_then(|v| v.to_str())
                .unwrap_or_default();
            let input = fs::File::open(&path)?;
            let bytes = if path.extension().is_some_and(|ext| ext == "zst") {
                digest(zstd::Decoder::new(input)?)?
            } else {
                digest(input)?
            };
            if hex::encode(bytes) != hash {
                return fail(format!("CAS hash mismatch / 内容哈希不匹配 {hash}"));
            }
        }
        Ok(true)
    })?;
    crate::snapshot::folder::verify_all(conn, &crate::store::cas::CasStore::new(dir.join("cas")))
}

fn check_objects(conn: &Connection, present: impl Fn(&Path) -> Result<bool>) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT content_hash FROM snapshots
         UNION SELECT content_hash FROM point_objects
         UNION SELECT content_hash FROM cas_refs WHERE ref_count > 0",
    )?;
    for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
        let hash = row?;
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return fail(format!("Invalid hash / 哈希格式错误 {hash}"));
        }
        let shard = Path::new("cas").join(&hash[..2]).join(&hash[2..4]);
        let blob = shard.join(&hash);
        let raw = present(&blob)?;
        let compressed = present(&blob.with_extension("zst"))?;
        if !raw && !compressed {
            return fail(format!(
                "Missing snapshot. Reconnect or restore the original storage before retrying / 缺少历史内容，请重新连接或恢复原存储后重试 {} (.zst)",
                blob.display()
            ));
        }
    }
    Ok(())
}

// The SQLite backup API preserves b-tree layout, even for WITHOUT ROWID
// tables. Compare typed rows in physical table order, including future tables.
pub(super) fn database_hash(conn: &Connection) -> Result<Vec<u8>> {
    let integrity: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    if integrity != "ok" || conn.prepare("PRAGMA foreign_key_check")?.exists([])? {
        return fail(format!(
            "SQLite integrity / 数据库完整性检查失败 {integrity}"
        ));
    }
    let mut hash = Sha256::new();
    let mut tables = vec!["sqlite_schema".to_string()];
    for name in conn
        .prepare("SELECT name FROM sqlite_schema WHERE type='table' ORDER BY name")?
        .query_map([], |r| r.get(0))?
    {
        tables.push(name?);
    }
    for name in tables {
        hash.update([0xfd]);
        let mut stmt = conn.prepare(&format!(
            "SELECT * FROM \"{}\" NOT INDEXED",
            name.replace('"', "\"\"")
        ))?;
        hash_rows(&mut hash, &mut stmt, [])?;
    }
    Ok(hash.finalize().to_vec())
}

pub(super) fn finish_copy(active: &Library) -> Result<()> {
    let path = active.path.join(COPYING);
    paths::check_components(&path)?;
    if path.try_exists()? {
        if !paths::plain(&path)?.is_file() || fs::read_to_string(&path)? != active.id {
            return fail(CHANGED);
        }
        fs::remove_file(path)?;
        paths::sync_dir(&active.path)?;
    }
    Ok(())
}

pub(super) fn transfer(source: &Library, plan: &Plan) -> Result<Connection> {
    let base = &source.path;
    let target = &plan.target;
    if paths::overlaps(base, target) {
        return fail(CHANGED);
    }
    let empty = plan.directory_id.strip_prefix("empty:");
    if plan.default && empty.is_none() {
        let parent = target
            .parent()
            .ok_or_else(|| AppError::Other(CHANGED.into()))?;
        paths::check_components(parent)?;
        if !parent.try_exists()? {
            fs::create_dir(parent)?;
        }
        paths::check_components(parent)?;
        fs::create_dir(target)?;
    }
    let _root = paths::pin(target)?;
    if (!plan.default || empty.is_some())
        && paths::identity(target)? != empty.unwrap_or(&plan.directory_id)
    {
        return fail(CHANGED);
    }
    if fs::read_dir(target)?.next().is_some() {
        return fail(NONEMPTY);
    }
    // Never use SQLite CREATE for a destination or copy live WAL/SHM files.
    // The caller holds BEGIN IMMEDIATE on a separate connection until publish.
    let reader = existing(base)?;
    let (dest, files) = copy_verified(base, target, &reader)?;
    // A standalone copy must not look selectable before the controller
    // publishes it, even if a reinstall later loses the old journal.
    write_new(&target.join(COPYING), plan.id.as_bytes())?;
    paths::sync_dir(target)?;
    tag(&dest, target, &plan.id)?;
    let busy: i64 = dest.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
    if busy != 0 {
        return fail("Destination database is busy / 目标数据库正忙");
    }
    drop(dest);
    fs::OpenOptions::new()
        .write(true)
        .open(target.join("db.sqlite"))?
        .sync_all()?;
    paths::sync_dir(target)?;
    paths::sync_dir(target.parent().unwrap())?;
    source.check()?;
    paths::check_components(target)?;
    let mut final_inventory = inventory(target)?;
    if final_inventory.remove(Path::new(COPYING)) != Some(Some(plan.id.len() as u64))
        || target.join(LOG).try_exists()?
        || final_inventory != files
    {
        return fail(CHANGED);
    }
    if (!plan.default || empty.is_some())
        && paths::identity(target)? != empty.unwrap_or(&plan.directory_id)
    {
        return fail(CHANGED);
    }
    plan.library().open()
}

// The reader is either pinned by the migration transaction or a private
// SQLite snapshot of a guarded, closed library. No source sidecars are moved.
pub(super) fn copy_verified(
    base: &Path,
    target: &Path,
    reader: &Connection,
) -> Result<(Connection, Inventory)> {
    let files = inventory(base)?;
    fs::File::create_new(target.join("db.sqlite"))?;
    let mut writer = existing(target)?;
    {
        let backup = Backup::new(reader, &mut writer)?;
        if !matches!(backup.step(-1)?, StepResult::Done) {
            return fail("SQLite busy / 数据库正忙");
        }
    }
    drop(writer);
    copy(base, target, &files)?;
    let dest = existing(target)?;
    if database_hash(reader)? != database_hash(&dest)? {
        return fail("SQLite copies differ / 数据库副本不一致");
    }
    check_references(&dest, target, false)?;
    dest.execute_batch("PRAGMA synchronous=FULL;")?;
    Ok((dest, files))
}

pub(super) fn hash_rows(
    hash: &mut Sha256,
    stmt: &mut rusqlite::Statement,
    params: impl rusqlite::Params,
) -> Result<u64> {
    let mut count = 0;
    let columns = stmt.column_count();
    let mut rows = stmt.query(params)?;
    while let Some(row) = rows.next()? {
        count += 1;
        hash.update([0xfe]);
        for i in 0..columns {
            let value = row.get_ref(i)?;
            match value {
                ValueRef::Null => hash.update([0]),
                ValueRef::Integer(n) => {
                    hash.update([1]);
                    hash.update(n.to_le_bytes());
                }
                ValueRef::Real(n) => {
                    hash.update([2]);
                    hash.update(n.to_le_bytes());
                }
                ValueRef::Text(s) | ValueRef::Blob(s) => {
                    hash.update([if matches!(value, ValueRef::Text(_)) {
                        3
                    } else {
                        4
                    }]);
                    hash.update((s.len() as u64).to_le_bytes());
                    hash.update(s);
                }
            }
        }
    }
    Ok(count)
}
