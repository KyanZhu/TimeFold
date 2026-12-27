use super::*;
use crate::{config::FolderConfig, db::migrations, snapshot::retention};
use std::{fs, path::PathBuf};

struct Fixture {
    tmp: tempfile::TempDir,
    root: PathBuf,
    db: Connection,
    cas: CasStore,
    id: i64,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("watched");
        fs::create_dir(&root).unwrap();
        let db = Connection::open(tmp.path().join("db.sqlite")).unwrap();
        migrations::run(&db).unwrap();
        let cas = CasStore::new(tmp.path().join("cas"));
        let id = repo::insert_folder(
            &db,
            root.to_str().unwrap(),
            "fixture",
            &FolderConfig::default(),
        )
        .unwrap()
        .id;
        Self {
            tmp,
            root,
            db,
            cas,
            id,
        }
    }
    fn save(&self, source: &str) -> i64 {
        capture(&self.db, &self.cas, self.id, source)
            .unwrap()
            .unwrap()
    }
    fn list(&self) -> Timeline {
        timeline(&self.db, &self.cas, self.id).unwrap()
    }
    fn reopen(&mut self) {
        self.db = Connection::open(self.tmp.path().join("db.sqlite")).unwrap();
        migrations::run(&self.db).unwrap();
        self.cas = CasStore::new(self.tmp.path().join("cas"));
    }
    fn request(&self, id: i64, out: Option<&Path>) -> Request {
        Request {
            folder_id: self.id,
            point_id: id,
            destination: out.map(|p| p.to_str().unwrap().into()),
        }
    }
    fn export(&self, id: i64, name: &str) -> PathBuf {
        let dest = self.tmp.path().join(name);
        fs::create_dir(&dest).unwrap();
        let req = self.request(id, Some(&dest));
        let p = preview(&self.db, &self.cas, &req).unwrap();
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
        restore(&self.db, &self.cas, &req, &p.token, false).unwrap();
        dest
    }
    fn blob(&self, bytes: &[u8]) -> PathBuf {
        let h = hex::encode(Sha256::digest(bytes));
        self.tmp
            .path()
            .join("cas")
            .join(&h[..2])
            .join(&h[2..4])
            .join(h)
    }
}

// Independent oracle: paths and literal bytes are specified before capture.
// None is a directory (including empty ones), Some([]) is an empty file.
type Expected = BTreeMap<&'static str, Option<&'static [u8]>>;
fn expected<const N: usize>(entries: [(&'static str, Option<&'static [u8]>); N]) -> Expected {
    entries.into()
}
fn check(root: &Path, expected: &Expected) {
    fn visit(root: &Path, dir: &Path, result: &mut BTreeMap<String, Option<Vec<u8>>>) {
        for child in fs::read_dir(dir).unwrap() {
            let p = child.unwrap().path();
            let rel = p
                .strip_prefix(root)
                .unwrap()
                .to_str()
                .unwrap()
                .replace('\\', "/");
            let value = if p.is_dir() {
                visit(root, &p, result);
                None
            } else {
                Some(fs::read(&p).unwrap())
            };
            assert!(result.insert(rel, value).is_none());
        }
    }
    let mut got = BTreeMap::new();
    visit(root, root, &mut got);
    assert_eq!(
        got,
        expected
            .iter()
            .map(|(p, b)| (p.to_string(), b.map(Vec::from)))
            .collect()
    );
}

#[test]
fn historical_namespace_survives_moves_recreation_deletion_and_restart() {
    let first = expected([
        ("empty", None),
        ("old", None),
        ("old/原件.docx", Some(b"\0first")),
        ("same", Some(b"a")),
        ("zero", Some(b"")),
        ("gone", Some(b"gone")),
    ]);
    let second = expected([
        ("new", None),
        ("new/moved", Some(b"\0first")),
        ("same", Some(b"b")),
        ("zero", Some(b"")),
        ("new/sub", None),
        ("later", Some(b"\0first")),
    ]);
    let mut f = Fixture::new();
    let r = f.root.clone();
    for (&name, &data) in &first {
        if let Some(data) = data {
            fs::write(r.join(name), data).unwrap()
        } else {
            fs::create_dir(r.join(name)).unwrap()
        }
    }
    let a = f.save("manual");
    assert!(capture(&f.db, &f.cas, f.id, "change").unwrap().is_none());
    fs::rename(r.join("old"), r.join("new")).unwrap();
    fs::rename(r.join("new/原件.docx"), r.join("new/moved")).unwrap();
    fs::remove_dir(r.join("empty")).unwrap();
    fs::remove_file(r.join("gone")).unwrap();
    fs::remove_file(r.join("same")).unwrap();
    fs::write(r.join("same"), b"b").unwrap();
    fs::create_dir(r.join("new/sub")).unwrap();
    fs::copy(r.join("new/moved"), r.join("later")).unwrap();
    check(&r, &second);
    let b = f.save("change");
    assert!(capture(&f.db, &f.cas, f.id, "manual").unwrap().is_none());
    f.reopen();
    f.db.execute_batch("PRAGMA query_only=ON").unwrap();
    let points = f.list().points;
    assert_eq!(
        points.iter().map(|p| p.source.as_str()).collect::<Vec<_>>(),
        ["change", "manual"]
    );
    assert!(points[0]
        .entries
        .iter()
        .any(|e| e.path == "gone" && e.kind == "removed"));
    assert!(points[0]
        .entries
        .iter()
        .any(|e| e.path == "same" && e.kind == "modified"));
    let req = f.request(a, None);
    let p = preview(&f.db, &f.cas, &req).unwrap();
    f.db.execute_batch("PRAGMA query_only=OFF").unwrap();
    assert!(restore(&f.db, &f.cas, &req, &p.token, false).is_err());
    check(&r, &second);
    check(&f.export(a, "first"), &first);
    check(&f.export(b, "second"), &second);
    let backup = restore(&f.db, &f.cas, &req, &p.token, true)
        .unwrap()
        .unwrap();
    check(&r, &first);
    f.reopen();
    check(Path::new(&backup), &second);
    let map = fs::read(Path::new(&backup).parent().unwrap().join("recovery.json")).unwrap();
    let journal: serde_json::Value = serde_json::from_slice(&map).unwrap();
    assert_eq!(
        journal["originals"]["entries"]["same"]["hash"],
        hex::encode(Sha256::digest(b"b"))
    );
    let listed = repo::list_files(&f.db, f.id, false).unwrap();
    assert_eq!(
        listed
            .iter()
            .map(|e| e.rel_path.as_str())
            .collect::<BTreeSet<_>>(),
        first
            .iter()
            .filter_map(|(name, data)| data.map(|_| *name))
            .collect::<BTreeSet<_>>()
    );
    check(&f.export(b, "again"), &second);
}

#[test]
fn file_only_history_never_becomes_a_directory_point_and_gc_respects_pins() {
    let mut f = Fixture::new();
    let legacy = f.cas.put(b"shared").unwrap();
    repo::increment_cas_ref(&f.db, &legacy, 6).unwrap();
    let file = repo::upsert_file(&f.db, f.id, "report", false, Some(&legacy), 0).unwrap();
    repo::insert_snapshot(&f.db, file.id, &legacy, 6, 6, "").unwrap();
    f.db.execute_batch("DROP TABLE point_objects; DROP TABLE folder_points;")
        .unwrap();
    f.reopen();
    assert!(f.list().points.is_empty());
    assert_eq!(f.list().files.len(), 1);
    assert_eq!(f.list().files[0].path, "report");
    assert_eq!(repo::list_snapshots(&f.db, file.id).unwrap()[0].source, "");
    fs::write(f.root.join("report"), b"shared").unwrap();
    fs::write(f.root.join("copy"), b"shared").unwrap();
    let id = f.save("initial");
    retention::enforce(
        &f.db,
        &f.cas,
        file.id,
        &RetentionRule::KeepLast { count: 0 },
    )
    .unwrap();
    retention::gc(&f.db, &f.cas).unwrap();
    check(
        &f.export(id, "verified"),
        &expected([("report", Some(b"shared")), ("copy", Some(b"shared"))]),
    );
    repo::update_folder_config(
        &f.db,
        f.id,
        &FolderConfig {
            retention: RetentionRule::KeepLast { count: 1 },
            ..Default::default()
        },
    )
    .unwrap();
    fs::remove_file(f.root.join("report")).unwrap();
    fs::remove_file(f.root.join("copy")).unwrap();
    let empty = f.save("interval");
    retention::gc(&f.db, &f.cas).unwrap();
    assert!(!f.cas.exists(&legacy));
    assert_eq!(f.list().points.len(), 1);
    check(&f.export(empty, "empty"), &Expected::new());
    fs::write(f.root.join("last"), b"last").unwrap();
    f.save("change");
    repo::hard_delete_folder(&f.db, f.id).unwrap();
    assert_eq!(retention::gc(&f.db, &f.cas).unwrap(), 1);
}

#[test]
fn incomplete_and_corrupt_points_are_hidden_and_cannot_replace_live_files() {
    let mut f = Fixture::new();
    fs::write(f.root.join("a"), b"old").unwrap();
    let id = f.save("manual");
    fs::write(f.root.join("a"), b"current").unwrap();
    let req = f.request(id, None);
    let p = preview(&f.db, &f.cas, &req).unwrap();
    fs::write(f.blob(b"old"), b"bad").unwrap();
    assert!(restore(&f.db, &f.cas, &req, &p.token, true).is_err());
    assert_eq!(f.list().unavailable, 1);
    fs::remove_file(f.blob(b"old")).unwrap();
    assert!(preview(&f.db, &f.cas, &req).is_err());
    f.cas.put(b"old").unwrap();
    f.cas.put(b"current").unwrap();
    fs::write(f.blob(b"current"), b"corrupt").unwrap();
    assert!(restore(&f.db, &f.cas, &req, &p.token, true).is_err());
    fs::remove_file(f.blob(b"current")).unwrap();
    f.db.execute("DELETE FROM point_objects WHERE point_id=?", [id])
        .unwrap();
    assert!(f.list().points.is_empty());
    let other = f.save("change");
    f.db.execute("UPDATE folder_points SET manifest='{}' WHERE id=?", [other])
        .unwrap();
    f.reopen();
    assert_eq!(f.list().unavailable, 2);
    assert!(preview(&f.db, &f.cas, &f.request(other, None)).is_err());
    check(&f.root, &expected([("a", Some(b"current"))]));
}

#[test]
fn filters_limits_pauses_and_compression_are_preserved() {
    let f = Fixture::new();
    let cfg = FolderConfig {
        binary_max_mb: 0,
        compression_enabled: Some(true),
        max_depth: Some(1),
        ..Default::default()
    };
    repo::update_folder_config(&f.db, f.id, &cfg).unwrap();
    fs::write(f.root.join("text"), b"kept").unwrap();
    fs::write(f.root.join("big"), b"\0aaa").unwrap();
    fs::write(f.root.join("skip.log"), b"log").unwrap();
    fs::create_dir(f.root.join("sub")).unwrap();
    fs::write(f.root.join("sub/deep"), b"deep").unwrap();
    let id = f.save("manual");
    let list = f.list();
    assert_eq!((list.points[0].excluded, list.points[0].oversized), (2, 1));
    check(
        &f.export(id, "scope"),
        &expected([("sub", None), ("text", Some(b"kept"))]),
    );
    assert!(preview(&f.db, &f.cas, &f.request(id, None)).is_err());
    let file = repo::upsert_file(&f.db, f.id, "text", false, None, 0).unwrap();
    repo::set_file_override(&f.db, file.id, true).unwrap();
    fs::write(f.root.join("text"), b"private").unwrap();
    let auto = f.save("change");
    assert!(!f.cas.exists(&hex::encode(Sha256::digest(b"private"))));
    check(&f.export(auto, "auto"), &expected([("sub", None)]));
    repo::toggle_folder_pause(&f.db, f.id, true).unwrap();
    assert!(capture(&f.db, &f.cas, f.id, "change").unwrap().is_none());
    f.save("manual");
    assert!(f
        .cas
        .is_compressed_blob(&hex::encode(Sha256::digest(b"private"))));
}

#[test]
fn races_and_failed_transactions_do_not_publish_or_overwrite() {
    let f = Fixture::new();
    let p = f.root.join("file");
    fs::write(&p, b"first").unwrap();
    let id = f.save("manual");
    fs::write(&p, b"second").unwrap();
    let req = f.request(id, None);
    let token = preview(&f.db, &f.cas, &req).unwrap().token;
    assert!(
        capture_checked(&f.db, &f.cas, f.id, "change", None, || fs::write(
            &p, b"third!"
        )
        .unwrap())
        .is_err()
    );
    assert!(restore(&f.db, &f.cas, &req, &token, true).is_err());
    f.db.execute_batch("CREATE TRIGGER reject_pin BEFORE INSERT ON point_objects BEGIN SELECT RAISE(ABORT,'fault'); END;").unwrap();
    assert!(capture(&f.db, &f.cas, f.id, "manual").is_err());
    assert_eq!(f.list().points.len(), 1);
    retention::gc(&f.db, &f.cas).unwrap();
    assert!(f.blob(b"first").exists());
    assert!(!f.blob(b"third!").exists());
    assert_eq!(fs::read(p).unwrap(), b"third!");
}

#[test]
fn directory_notes_follow_exact_points_and_roll_back_on_failure() {
    let mut f = Fixture::new();
    fs::write(f.root.join("first"), b"one").unwrap();
    let a = capture_manual(&f.db, &f.cas, f.id, Some("  里程碑  "))
        .unwrap()
        .unwrap();
    assert!(capture_manual(&f.db, &f.cas, f.id, Some("wrong"))
        .unwrap()
        .is_none());
    fs::write(f.root.join("second"), b"two").unwrap();
    let b = capture_manual(&f.db, &f.cas, f.id, Some("  "))
        .unwrap()
        .unwrap();
    fs::write(f.root.join("third"), b"three").unwrap();
    let c = f.save("change");
    f.reopen();
    let points = f.list().points;
    assert_eq!(
        points
            .iter()
            .map(|p| (p.id, p.note.as_deref()))
            .collect::<Vec<_>>(),
        [(c, None), (b, None), (a, Some("里程碑"))]
    );
    set_note(&f.db, f.id, a, Some("edited")).unwrap();
    assert!(set_note(&f.db, f.id + 1, a, Some("wrong")).is_err());
    f.db.execute_batch(
        "CREATE TRIGGER reject_note BEFORE INSERT ON folder_point_notes
        BEGIN SELECT RAISE(ABORT,'note fault'); END;",
    )
    .unwrap();
    fs::write(f.root.join("failed"), b"four").unwrap();
    assert!(capture_manual(&f.db, &f.cas, f.id, Some("failed")).is_err());
    f.reopen();
    assert_eq!(f.list().points.len(), 3);
    assert_eq!(f.list().points[2].note.as_deref(), Some("edited"));
    check(&f.export(a, "old"), &expected([("first", Some(b"one"))]));
    set_note(&f.db, f.id, a, None).unwrap();
    assert_eq!(f.list().points[2].note, None);
}

#[test]
fn failed_file_index_commit_restores_originals_even_after_publication() {
    let mut f = Fixture::new();
    fs::create_dir(f.root.join("empty")).unwrap();
    fs::write(f.root.join("snapshot"), b"old").unwrap();
    let point = f.save("manual");
    fs::remove_dir(f.root.join("empty")).unwrap();
    fs::remove_file(f.root.join("snapshot")).unwrap();
    fs::write(f.root.join("keep"), b"safe").unwrap();
    let req = f.request(point, None);
    let plan = preview(&f.db, &f.cas, &req).unwrap();
    f.db.execute_batch("CREATE TRIGGER reject_update BEFORE INSERT ON files BEGIN SELECT RAISE(ABORT,'index fault'); END;").unwrap();
    let err = restore(&f.db, &f.cas, &req, &plan.token, true).unwrap_err();
    assert!(err.to_string().contains("index fault"));
    f.reopen();
    check(&f.root, &expected([("keep", Some(b"safe"))]));
    check(
        &f.export(point, "after-fault"),
        &expected([("empty", None), ("snapshot", Some(b"old"))]),
    );
}

#[test]
fn manual_only_storage_protection_and_offline_source() {
    let f = Fixture::new();
    repo::update_folder_config(
        &f.db,
        f.id,
        &FolderConfig {
            trigger: BackupTrigger::Manual,
            ..Default::default()
        },
    )
    .unwrap();
    fs::write(f.root.join("kept"), b"ok").unwrap();
    assert!(capture(&f.db, &f.cas, f.id, "initial").unwrap().is_none());
    assert!(capture(&f.db, &f.cas, f.id, "interval").unwrap().is_none());
    let point = f.save("manual");
    let protected = f.tmp.path().join("protected");
    fs::create_dir(&protected).unwrap();
    crate::watcher::ignore::protect_path(&protected);
    assert!(preview(&f.db, &f.cas, &f.request(point, Some(&protected))).is_err());
    let other = f.tmp.path().join("other");
    fs::create_dir(&other).unwrap();
    let second =
        repo::insert_folder(&f.db, other.to_str().unwrap(), "other", &Default::default()).unwrap();
    assert!(preview(&f.db, &f.cas, &f.request(point, Some(&other))).is_err());
    let mut bad = f.request(point, None);
    bad.folder_id = second.id;
    assert!(preview(&f.db, &f.cas, &bad).is_err());
    fs::rename(&f.root, f.tmp.path().join("offline")).unwrap();
    assert!(preview(&f.db, &f.cas, &f.request(point, None)).is_err());
    check(
        &f.export(point, "available"),
        &expected([("kept", Some(b"ok"))]),
    );
}

#[test]
fn expired_points_do_not_suppress_new_backups_or_keep_orphans() {
    let f = Fixture::new();
    let cfg = FolderConfig {
        retention: RetentionRule::Hybrid { count: 3, days: 1 },
        ..Default::default()
    };
    repo::update_folder_config(&f.db, f.id, &cfg).unwrap();
    fs::write(f.root.join("a"), b"data").unwrap();
    let first = f.save("manual");
    prune(&f.db, f.id, &cfg.retention, repo::now_unix() + 86_400_001).unwrap();
    assert!(f.list().points.is_empty());
    assert_ne!(f.save("change"), first);
    assert_eq!(retention::gc(&f.db, &f.cas).unwrap(), 0);
    assert_eq!(f.list().points.len(), 1);
}

#[test]
fn unsafe_targets_and_path_aliases_fail_closed() {
    let f = Fixture::new();
    let id = f.save("manual");
    let child = f.root.join("nested");
    fs::create_dir(&child).unwrap();
    let outside = f.tmp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let req = f.request(id, Some(&outside));
    let p = preview(&f.db, &f.cas, &req).unwrap();
    fs::write(outside.join("keep"), b"safe").unwrap();
    assert!(restore(&f.db, &f.cas, &req, &p.token, false).is_err());
    check(&outside, &expected([("keep", Some(b"safe"))]));
    for path in [
        &f.root,
        &child,
        &outside,
        &outside.join("../watched"),
        Path::new("relative"),
    ] {
        assert!(preview(&f.db, &f.cas, &f.request(id, Some(path))).is_err());
    }
    for path in [
        "../escape",
        "a/b",
        "a\\b",
        "/absolute",
        "CON.txt",
        "nul",
        "x:stream",
        "trailing.",
        "trailing ",
        "C:\\a",
    ] {
        let mut tree = Tree::default();
        tree.entries.insert(
            path.into(),
            Entry {
                hash: None,
                size: 0,
            },
        );
        assert!(tree.validate().is_err(), "{path}");
    }
}

#[cfg(windows)]
#[test]
fn directory_junction_cannot_redirect_reads_or_writes() {
    let f = Fixture::new();
    fs::write(f.root.join("file"), b"data").unwrap();
    let point = f.save("manual");
    let outside = f.tmp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let link = f.root.join("junction");
    let result=std::process::Command::new("powershell.exe")
        .args(["-NoProfile","-NonInteractive","-Command",
            "New-Item -ItemType Junction -Path $env:ZFTM_TEST_LINK -Target $env:ZFTM_TEST_TARGET -ErrorAction Stop | Out-Null"])
        .env("ZFTM_TEST_LINK",&link).env("ZFTM_TEST_TARGET",&outside).output().unwrap();
    assert!(result.status.success());
    assert!(capture(&f.db, &f.cas, f.id, "change").is_err());
    assert!(preview(&f.db, &f.cas, &f.request(point, None)).is_err());
    let alias = f.tmp.path().join("alias");
    fs::rename(&link, &alias).unwrap();
    assert!(preview(&f.db, &f.cas, &f.request(point, Some(&alias))).is_err());
    check(&outside, &Expected::new());
    fs::remove_dir(alias).unwrap();
}

#[cfg(windows)]
#[test]
fn locked_original_rolls_back_earlier_moves() {
    use std::os::windows::fs::OpenOptionsExt;
    let f = Fixture::new();
    fs::write(f.root.join("old"), b"old").unwrap();
    let id = f.save("manual");
    fs::remove_file(f.root.join("old")).unwrap();
    fs::write(f.root.join("a"), b"first").unwrap();
    fs::write(f.root.join("z"), b"locked").unwrap();
    let req = f.request(id, None);
    let p = preview(&f.db, &f.cas, &req).unwrap();
    let _locked = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(f.root.join("z"))
        .unwrap();
    let err = restore(&f.db, &f.cas, &req, &p.token, true).unwrap_err();
    assert!(err.to_string().contains("TimeFold-rollback"));
    check(
        &f.root,
        &expected([("a", Some(b"first")), ("z", Some(b"locked"))]),
    );
}

#[test]
fn legacy_initial_scan_is_bounded_and_never_promotes_damaged_manifests() {
    let f = Fixture::new();
    let save = |path: &str, source: &str| {
        let file = repo::upsert_file(&f.db, f.id, path, false, None, 0).unwrap();
        let hash = f.cas.put(b"one").unwrap();
        repo::increment_cas_ref(&f.db, &hash, 3).unwrap();
        repo::insert_snapshot(&f.db, file.id, &hash, 3, 0, source)
            .unwrap()
            .id
    };
    let first = save("a", "initial");
    let at = repo::now_unix();
    repo::log_activity(&f.db, f.id, at, "scan_complete", None, None, None).unwrap();
    save("b", "manual");
    save("c", "change");
    let later = save("d", "initial");
    f.db.execute(
        "UPDATE snapshots SET created_at=? WHERE id=?",
        params![at + 1, later],
    )
    .unwrap();
    fs::write(f.root.join("a"), b"one").unwrap();
    let id = f.save("initial");
    fs::write(f.root.join("b"), b"two").unwrap();
    f.save("initial");
    let list = f.list();
    assert_eq!(list.files.len(), 4);
    assert_eq!(list.initial.file_ids, [first]);
    assert_eq!(list.initial.point_id, Some(id));
    f.db.execute("UPDATE folder_points SET checksum='' WHERE id=?", [id])
        .unwrap();
    let list = f.list();
    assert_eq!(list.unavailable, 1);
    assert_eq!(list.initial.point_id, None);
    assert_eq!(list.initial.file_ids, [first]);
    assert!(preview(&f.db, &f.cas, &f.request(id, None)).is_err());
    f.db.execute("DELETE FROM folder_points WHERE id=?", [id])
        .unwrap();
    // The restart point contains an extra file. A shared hash is insufficient
    // even if the old manifest and completion log are both gone.
    f.db.execute("DELETE FROM activity_log", []).unwrap();
    let list = f.list();
    assert_eq!(list.points.len(), 1);
    assert!(list.initial.file_ids.is_empty());
    assert_eq!(list.initial.point_id, None);
}

#[test]
fn dense_file_events_renames_missing_bytes_and_manifest_diffs_are_independent() {
    let f = Fixture::new();
    let file = repo::upsert_file(&f.db, f.id, "renamed", false, None, 0).unwrap();
    let other = repo::upsert_file(&f.db, f.id, "nested/b", false, None, 0).unwrap();
    let mut ids = Vec::new();
    for (id, content, source) in [
        (file.id, "before", "manual"),
        (other.id, "other", "change"),
        (file.id, "after", "change"),
    ] {
        let hash = f.cas.put(content.as_bytes()).unwrap();
        let size = content.len() as i64;
        repo::increment_cas_ref(&f.db, &hash, size).unwrap();
        ids.push(
            repo::insert_snapshot(&f.db, id, &hash, size, 0, source)
                .unwrap()
                .id,
        );
    }
    f.db.execute_batch("UPDATE snapshots SET created_at=100;UPDATE files SET deleted_at=200;")
        .unwrap();
    f.db.execute("INSERT INTO rename_events(file_id,old_rel_path,new_rel_path,at) VALUES(?,'original','renamed',110)",[file.id]).unwrap();
    let events = f.list().files;
    assert_eq!(
        events.iter().map(|p| p.id).collect::<Vec<_>>(),
        [ids[2], ids[1], ids[0]]
    );
    assert_eq!(events[0].path, "original");
    assert_eq!(events[0].kind, "modified");
    assert_eq!(events[1].path, "nested/b");
    assert!(events.iter().all(|p| p.available));
    let before = history_diff(&f.db, &f.cas, f.id, "file", ids[2], "").unwrap();
    assert_eq!(before.lines[0].content, "before");
    assert_eq!(before.lines[1].content, "after");
    assert!(history_diff(&f.db, &f.cas, f.id + 1, "file", ids[2], "").is_err());
    assert!(history_diff(&f.db, &f.cas, f.id, "folder", ids[0], "").is_err());
    fs::write(f.root.join("a"), b"one").unwrap();
    let first = f.save("initial");
    assert_eq!(first, ids[0]);
    fs::write(f.root.join("a"), b"two").unwrap();
    let second = f.save("manual");
    fs::remove_file(f.root.join("a")).unwrap();
    let diff = history_diff(&f.db, &f.cas, f.id, "folder", second, "a").unwrap();
    assert_eq!(diff.lines[0].content, "one");
    assert_eq!(diff.lines[1].content, "two");
    let hash = repo::get_snapshot(&f.db, ids[2])
        .unwrap()
        .unwrap()
        .content_hash;
    f.cas.remove(&hash).unwrap();
    let list = f.list();
    assert_eq!(list.files.len(), 3);
    assert!(!list.files[0].available);
    assert_eq!(list.points.len(), 2);
    assert!(history_diff(&f.db, &f.cas, f.id, "file", ids[2], "").is_err());
}
