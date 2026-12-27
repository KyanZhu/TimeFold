use super::*;

// Model interruption between SQLite's two header writes on a closed synthetic
// library. Both nonzero headers come from the writer, never handcrafted.
pub(super) fn split(root: &Path, empty_first: bool) {
    let path = root.join("db.sqlite-shm");
    let mut bytes = fs::read(&path).unwrap();
    let previous = fs::read(root.parent().unwrap().join("previous")).unwrap();
    assert_eq!(bytes[..48], bytes[48..96]);
    assert_ne!(bytes[..48], previous);
    if empty_first {
        bytes[..48].fill(0);
    } else {
        bytes[..48].copy_from_slice(&previous);
    }
    fs::write(path, bytes).unwrap();
}

#[test]
fn headers_with_identical_sizes_need_distinct_diagnostics() {
    let (_tmp, local, old, new) = dual();
    assert!(writer(&new, "reuse-split").status().unwrap().success());
    let index = new.join("db.sqlite-shm");
    let pristine = fs::read(&index).unwrap();
    let previous = fs::read(new.parent().unwrap().join("previous")).unwrap();
    let s = conflict(&local, &old);
    let expected = reference_files(&new, false);
    assert_eq!(expected.1, 26);
    for mode in [
        "IndexResidual",
        "IndexEndian",
        "IndexVersion",
        "IndexUninitialized",
        "IndexHeader",
        "IndexSplit",
        "IndexCommit",
        "TailUnproven",
        "first-checksum",
        "second-checksum",
    ] {
        let mut bytes = pristine.clone();
        match mode {
            "IndexResidual" => bytes[..96].fill(0),
            "IndexSplit" => bytes[48..96].copy_from_slice(&previous),
            "TailUnproven" => bytes.fill(0),
            "first-checksum" => bytes[40] ^= 1,
            "second-checksum" => bytes[88] ^= 1,
            _ => {
                for header in bytes[..96].chunks_exact_mut(48) {
                    match mode {
                        "IndexEndian" => header[..4].reverse(),
                        "IndexVersion" => header[0] ^= 1,
                        "IndexUninitialized" => header[12] = 0,
                        "IndexHeader" => header[40] ^= 1,
                        "IndexCommit" => header.copy_from_slice(&previous),
                        _ => unreachable!(),
                    }
                }
            }
        }
        fs::write(&index, bytes).unwrap();
        let before = contents(&local);
        let result = s.preview_selection(&new, None);
        if mode.ends_with("-checksum") {
            let plan = result.unwrap();
            assert_ne!(plan.activation().path, new);
            assert_eq!(serde_json::to_value(plan).unwrap()["digest"], expected.0);
        } else {
            let err = select::conflict_error(result.unwrap_err());
            println!("{mode}: {err}");
            let indexed = if mode == "IndexCommit" { 25 } else { -1 };
            assert_eq!(
                err,
                format!("storageWal{mode}|TFW1 w=4169472 s=32768 p=4096 i={indexed} f=26 c=26 b=0")
            );
        }
        assert_eq!(before, contents(&local));
    }
}

#[test]
fn a_rebuilt_index_cannot_hide_lost_or_pending_frames() {
    for case in [
        "partial",
        "whole",
        "corrupt",
        "spill",
        "stale",
        "short-with-old-header",
        "short-with-both-old-headers",
        "changed-map",
        "read-mark",
        "consent",
    ] {
        let (_tmp, local, old, new) = dual();
        let mut s = conflict(&local, &old);
        let mode = if case == "spill" {
            "reuse-spill"
        } else {
            "reuse-split"
        };
        assert!(writer(&new, mode).status().unwrap().success());
        let index = new.join("db.sqlite-shm");
        let wal = new.join("db.sqlite-wal");
        let mut bytes = fs::read(&index).unwrap();
        bytes[..48].fill(0);
        fs::write(&index, &bytes).unwrap();
        let mut data = fs::read(&wal).unwrap();
        let key = match case {
            "partial" => {
                data.pop();
                "FrameSize"
            }
            "whole" => {
                data.truncate(32 + 25 * 4120);
                "IndexCommit"
            }
            "corrupt" => {
                data[32 + 25 * 4120 + 24] ^= 1;
                "IndexCommit"
            }
            "spill" => "CurrentTail",
            "changed-map" => {
                bytes[136] ^= 1;
                fs::write(&index, &bytes).unwrap();
                "IndexMap"
            }
            "read-mark" => {
                bytes[104..108].copy_from_slice(&27u32.to_ne_bytes());
                fs::write(&index, &bytes).unwrap();
                "IndexMap"
            }
            "stale" | "short-with-old-header" | "short-with-both-old-headers" => {
                let previous = fs::read(new.parent().unwrap().join("previous")).unwrap();
                if case == "short-with-both-old-headers" {
                    bytes[..48].copy_from_slice(&previous);
                }
                bytes[48..96].copy_from_slice(&previous);
                fs::write(&index, &bytes).unwrap();
                if case == "stale" {
                    "IndexCommit"
                } else {
                    // This pair can pass a checkpoint and integrity check
                    // while omitting the most recent version note.
                    data.truncate(32 + 25 * 4120);
                    fs::write(&wal, &data).unwrap();
                    let (_, frames) = reference_files(&new, false);
                    assert_eq!(frames, 25);
                    let scratch = tempfile::tempdir().unwrap();
                    for name in ["db.sqlite", "db.sqlite-wal"] {
                        fs::copy(new.join(name), scratch.path().join(name)).unwrap();
                    }
                    let db = existing(scratch.path()).unwrap();
                    let note: Option<String> = db
                        .query_row("SELECT note FROM snapshots", [], |r| r.get(0))
                        .unwrap();
                    assert_eq!(note, None);
                    "IndexMap"
                }
            }
            "consent" => {
                let plan = s.preview_selection(&new, None).unwrap();
                let dest = plan.activation().path.clone();
                assert!(!dest.exists());
                s.queue_selection(plan, None).unwrap();
                bytes[88] ^= 1;
                fs::write(&index, &bytes).unwrap();
                let before = (contents(&old), contents(&new));
                let err = Storage::discover(&old, &local).err().unwrap().to_string();
                assert!(
                    err.starts_with("storageConflict:storageWalIndexSplit|TFW1 "),
                    "{err}"
                );
                assert!(Storage::discover(&old, &local).is_err());
                assert_eq!(before, (contents(&old), contents(&new)));
                assert!(!dest.exists() && !receipts(&choice_dir(&new)).exists());
                continue;
            }
            _ => unreachable!(),
        };
        fs::write(wal, data).unwrap();
        let before = contents(&local);
        let err = select::conflict_error(s.preview_selection(&new, None).unwrap_err());
        println!("{case}: {err}");
        assert!(err.starts_with(&format!("storageWal{key}|TFW1 ")), "{err}");
        assert_eq!(before, contents(&local));
    }
}

#[test]
fn rebuilt_map_crosses_index_block_boundary() {
    let (_tmp, local, old, new) = dual();
    assert!(writer(&new, "large-index").status().unwrap().success());
    let index = new.join("db.sqlite-shm");
    let mut bytes = fs::read(&index).unwrap();
    assert_eq!(bytes.len(), 65536);
    bytes[..48].fill(0);
    fs::write(index, bytes).unwrap();
    let before = contents(&local);
    let (digest, frames) = reference_files(&new, false);
    assert!(frames > 4062);
    let plan = conflict(&local, &old)
        .preview_selection(&new, None)
        .unwrap();
    assert_eq!(serde_json::to_value(plan).unwrap()["digest"], digest);
    assert_eq!(before, contents(&local));
}

#[test]
fn normal_close_with_deferred_checkpoint_preserves_history() {
    let (_tmp, local, old, new) = dual();
    assert!(writer(&new, "deferred-close").status().unwrap().success());
    let before = contents(&local);
    let expected = reference_files(&new, false);
    let plan = conflict(&local, &old)
        .preview_selection(&new, None)
        .unwrap();
    assert_ne!(plan.activation().path, new);
    assert_eq!(serde_json::to_value(plan).unwrap()["digest"], expected.0);
    assert_eq!(before, contents(&local));
}
