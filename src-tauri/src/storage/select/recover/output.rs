use super::*;
use rusqlite::{params, params_from_iter, types::ToSqlOutput};
use std::io::{self, Read};

use crate::storage::paths::pin;

impl Review {
    fn objects(&self, ids: &BTreeSet<i64>) -> BTreeSet<&String> {
        self.report
            .folders
            .iter()
            .filter(|f| ids.contains(&f.id))
            .flat_map(|f| &f.objects)
            .collect()
    }

    pub(super) fn estimate(&self, ids: &BTreeSet<i64>) -> Result<u64> {
        let pages: u64 = self.view.conn.query_row(
            "SELECT page_count * page_size FROM pragma_page_count, pragma_page_size",
            [],
            |r| r.get(0),
        )?;
        Ok(self
            .objects(ids)
            .into_iter()
            .fold(pages.saturating_mul(2), |size, h| {
                size.saturating_add(self.blobs[h].size).saturating_add(8192)
            }))
    }

    pub(super) fn write(
        self,
        s: &Storage,
        active: Option<&Connection>,
        plan: &Destination,
    ) -> Result<Option<Selection>> {
        let root = &plan.library.path;
        let parent = root.parent().ok_or_else(changed)?;
        let _parent = pin(parent)?;
        if paths::identity(parent)? != plan.parent || self.estimate(&plan.ids)? != plan.bytes {
            return Err(changed());
        }
        capacity(plan.bytes, paths::free(parent)?)?;
        fs::create_dir(root)?;
        let _root = pin(root)?;
        let root_identity = paths::identity(root)?;
        let pending = root.join(COPYING);
        write_new(&pending, plan.library.id.as_bytes())?;
        paths::sync_dir(root)?;
        paths::sync_dir(parent)?;

        let evidence = self.report.isolation.is_some();
        let base = root.join(if evidence { "objects" } else { "cas" });
        fs::create_dir(&base)?;
        let _base = pin(&base)?;
        let mut dirs = BTreeMap::new();
        let mut files = BTreeSet::from([pending.clone()]);
        for hash in self.objects(&plan.ids) {
            let blob = &self.blobs[hash];
            let mut dir = base.clone();
            if !evidence {
                for part in [&hash[..2], &hash[2..4]] {
                    dir.push(part);
                    if !dirs.contains_key(&dir) {
                        fs::create_dir(&dir)?;
                        dirs.insert(dir.clone(), pin(&dir)?);
                    }
                }
            }
            let path = dir.join(hash);
            paths::check_components(&path)?;
            let mut out = fs::File::create_new(&path)?;
            if io::copy(
                &mut blob.stream()?.take(blob.size.saturating_add(1)),
                &mut out,
            )? != blob.size
            {
                return Err(changed());
            }
            out.sync_all()?;
            drop(out);
            if hex::encode(transfer::digest(fs::File::open(&path)?)?) != *hash {
                return Err(changed());
            }
            files.insert(path);
        }
        let mut verified = None;
        let mut expected_stamp = None;
        let index = if evidence {
            let index = root.join("history-unknown.json");
            let bytes = self.evidence(plan)?;
            write_new(&index, &bytes)?;
            if fs::read(&index)? != bytes {
                return Err(changed());
            }
            index
        } else {
            let index = root.join("db.sqlite");
            let db = self.rebuild(plan)?;
            let bytes = db.serialize(rusqlite::DatabaseName::Main)?;
            write_new(&index, &bytes)?;
            if transfer::digest(fs::File::open(&index)?)? != Sha256::digest(&*bytes).as_slice() {
                return Err(changed());
            }
            // Only a verified, closed database gets a marker. COPYING
            // continues to prohibit selection until all rechecks pass.
            write_new(&root.join(MARKER), plan.library.id.as_bytes())?;
            files.insert(root.join(MARKER));
            let closed = snapshot::open(s, root)?;
            if !closed.fingerprints.is_empty()
                || transfer::database_hash(&db)? != transfer::database_hash(&closed.conn)?
            {
                return Err(changed());
            }
            let closed = if s.whole.is_some() {
                closed.finish(Ok(()))?;
                let dest = existing(root)?;
                dest.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE; COMMIT;")?;
                if transfer::database_hash(&db)? != transfer::database_hash(&dest)? {
                    return Err(changed());
                }
                whole::create(&dest, &plan.library, "recovery", None)?;
                drop(dest);
                let records = root.join(whole::META);
                files.insert(records.join(whole::JOURNAL));
                files.insert(records.join(whole::RECEIPT));
                dirs.insert(records.clone(), pin(&records)?);
                let check = snapshot::open(s, root)?;
                whole::verify(&check.conn, &plan.library, true)?;
                expected_stamp = Some(whole::stamp(&plan.library)?);
                check
            } else {
                closed
            };
            verified = Some(s.inspect(&closed.conn, plan.library.clone(), active.is_none())?);
            index
        };
        files.insert(index.clone());
        let index_digest = transfer::digest(fs::File::open(&index)?)?;
        let report = self.report;
        self.view.finish(Ok(()))?;
        let final_review = s.review(active, &report.source, report.token.clone())?;
        if final_review.report != report
            || paths::identity(parent)? != plan.parent
            || paths::identity(root)? != root_identity
        {
            return Err(changed());
        }
        dirs.insert(base.clone(), _base);
        for dir in dirs
            .keys()
            .rev()
            .map(PathBuf::as_path)
            .chain([root.as_path()])
        {
            paths::check_components(dir)?;
            for item in fs::read_dir(dir)? {
                let item = item?.path();
                let meta = paths::plain(&item)?;
                if !(meta.is_dir() && dirs.contains_key(&item)
                    || meta.is_file() && files.remove(&item))
                {
                    return Err(changed());
                }
            }
            paths::sync_dir(dir)?;
        }
        let _index = snapshot::guard(&index)?;
        if !files.is_empty() || transfer::digest(fs::File::open(&index)?)? != index_digest {
            return Err(changed());
        }
        if let Some(expected) = &verified {
            plan.library.check()?;
            if identity(root)? != expected.identity {
                return Err(changed());
            }
        }
        for hash in final_review.objects(&plan.ids) {
            let path = if evidence {
                base.join(hash)
            } else {
                base.join(&hash[..2]).join(&hash[2..4]).join(hash)
            };
            if hex::encode(transfer::digest(snapshot::guard(&path)?)?) != *hash {
                return Err(changed());
            }
        }
        let (_, _source_guards) = final_review.view.release(Ok(()))?;
        if let Some(expected) = expected_stamp {
            if whole::stamp(&plan.library)? != expected {
                return Err(changed());
            }
        }
        whole::finish(&plan.library)?;
        paths::sync_dir(parent)?;
        Ok(verified)
    }

    // Only selected entries go into the evidence index. Names are metadata,
    // never output paths. There is no SQLite DB, library tag or activation.
    fn evidence(&self, plan: &Destination) -> Result<Vec<u8>> {
        let db = &self.view.conn;
        let mut projects = vec![];
        for f in self
            .report
            .folders
            .iter()
            .filter(|f| plan.ids.contains(&f.id))
        {
            let mut versions = vec![];
            let mut points = vec![];
            for id in &f.versions {
                let (path, hash, created, note): (String,String,i64,Option<String>) = db.query_row(
                    "SELECT f.rel_path,s.content_hash,s.created_at,s.note FROM snapshots s JOIN files f ON s.file_id=f.id WHERE s.id=?",
                    [id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
                versions.push(serde_json::json!({"id":id,"path":path,"hash":hash,"created":created,"note":note}));
            }
            for id in &f.points {
                let (json, at): (String, i64) = db.query_row(
                    "SELECT manifest,created_at FROM folder_points WHERE id=?",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                points.push(serde_json::json!({"id":id,"created":at,"manifest":serde_json::from_str::<serde_json::Value>(&json)?}));
            }
            projects.push(serde_json::json!({"folder":f, "versions":versions, "points":points}));
        }
        Ok(serde_json::to_vec_pretty(&serde_json::json!({
            "historyIntegrity":"unknown", "reason":self.report.isolation, "projects":projects,
        }))?)
    }

    // Start from this release's DDL. Deleting rows from a physical source
    // backup would also copy free pages containing unselected history.
    fn rebuild(&self, plan: &Destination) -> Result<Connection> {
        let src = &self.view.conn;
        compatible(src)?;
        let mut dst = Connection::open_in_memory()?;
        db::migrations::run(&dst)?;
        let tx = dst.transaction()?;
        repo::set_setting(&tx, KEY, &plan.library.id)?;
        for key in ["global_settings", "language"] {
            if let Some(value) = repo::get_setting(src, key)? {
                repo::set_setting(&tx, key, &value)?;
            }
        }
        for hash in self.objects(&plan.ids) {
            tx.execute(
                "INSERT INTO cas_refs VALUES (?,?,0)",
                params![hash, self.blobs[hash].size],
            )?;
        }
        for f in self
            .report
            .folders
            .iter()
            .filter(|f| plan.ids.contains(&f.id))
        {
            copy_rows(src, &tx, "folders", "id=?", f.id)?;
            tx.execute(
                "UPDATE folders SET active=?1,paused=?1,deleted_at=NULL WHERE id=?2",
                params![!f.archived, f.id],
            )?;
            copy_rows(src, &tx, "path_overrides", "folder_id=?", f.id)?;
            let mut files = BTreeSet::new();
            for id in &f.versions {
                let file =
                    src.query_row("SELECT file_id FROM snapshots WHERE id=?", [id], |r| {
                        r.get::<_, i64>(0)
                    })?;
                if files.insert(file) {
                    copy_rows(src, &tx, "files", "id=?", file)?;
                    copy_rows(src, &tx, "rename_events", "file_id=?", file)?;
                }
                copy_rows(src, &tx, "snapshots", "id=?", *id)?;
            }
            // Only keep activity that refers to a retained version owned by
            // this folder. Never import scan completion or old cleanup jobs.
            if !f.versions.is_empty() {
                let mut activity = src.prepare(
                    "SELECT id,snapshot_id FROM activity_log WHERE folder_id=? AND snapshot_id IS NOT NULL AND action<>'scan_complete'")?;
                let versions: BTreeSet<_> = f.versions.iter().copied().collect();
                for row in activity.query_map([f.id], |r| Ok((r.get(0)?, r.get::<_, i64>(1)?)))? {
                    let (id, version) = row?;
                    if versions.contains(&version) {
                        copy_rows(src, &tx, "activity_log", "id=?", id)?;
                    }
                }
            }
            for id in &f.points {
                copy_rows(src, &tx, "folder_points", "id=?", *id)?;
                copy_rows(src, &tx, "point_objects", "point_id=?", *id)?;
                copy_rows(src, &tx, "folder_point_notes", "point_id=?", *id)?;
            }
        }
        // point_objects already pinned their distinct hashes via pin_point.
        tx.execute_batch("UPDATE cas_refs SET ref_count=ref_count+
          (SELECT count(*) FROM snapshots s WHERE s.content_hash=cas_refs.content_hash);
          UPDATE files SET current_hash=NULL WHERE NOT EXISTS
          (SELECT 1 FROM snapshots s WHERE s.file_id=files.id AND s.content_hash=files.current_hash);")?;
        tx.commit()?;
        Ok(dst)
    }
}

// Both schemas have already been matched byte for byte. Table names and
// filters are constants. Bind the typed values without evaluating source SQL.
fn copy_rows(src: &Connection, dst: &Connection, table: &str, filter: &str, id: i64) -> Result<()> {
    let mut read = src.prepare_cached(&format!("SELECT * FROM {table} WHERE {filter}"))?;
    let count = read.column_count();
    let marks = vec!["?"; count].join(",");
    let mut insert = dst.prepare_cached(&format!("INSERT INTO {table} VALUES ({marks})"))?;
    let mut rows = read.query([id])?;
    while let Some(row) = rows.next()? {
        let values = (0..count)
            .map(|i| row.get_ref(i).map(ToSqlOutput::Borrowed))
            .collect::<rusqlite::Result<Vec<_>>>()?;
        insert.execute(params_from_iter(values))?;
    }
    Ok(())
}
