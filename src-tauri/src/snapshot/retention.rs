use rusqlite::Connection;
use crate::config::RetentionRule;
use crate::db::repo;
use crate::error::AppError;
use crate::store::cas::CasStore;


pub fn enforce(
    conn: &Connection,
    _cas: &CasStore,
    file_id: i64,
    rule: &RetentionRule,
) -> Result<(), AppError> {
    if let RetentionRule::TimeBased { days } | RetentionRule::Hybrid { days, .. } = rule {
        repo::delete_snapshots_older_than(conn, file_id, now_unix() - i64::from(*days) * 86_400_000)?;
    }
    if let RetentionRule::KeepLast { count } | RetentionRule::Hybrid { count, .. } = rule {
        repo::delete_oldest_snapshots_over_limit(conn, file_id, *count)?;
    }
    Ok(())
}


pub fn gc(conn: &Connection, cas: &CasStore) -> Result<usize, AppError> {
    let orphans = repo::list_orphaned_cas(conn)?;
    // If a damaged point lost its pin, do not delete the only remaining
    // copy of a file still named by the sealed manifest.
    if !orphans.is_empty() {
        crate::snapshot::folder::verify_all(conn, cas)?;
    }
    let count = orphans.len();
    for hash in &orphans {
        cas.remove(hash)?;
        repo::delete_cas_ref(conn, hash)?;
    }
    Ok(count)
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
