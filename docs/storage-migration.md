# Moving and recovering backup storage

## Before moving

Open **Settings → Storage** (**设置 → 存储空间**). Wait for any scan, restore or cleanup to finish. Save or revert other settings. Choose a dedicated, existing, empty local folder, including on another drive. Keep both disks online. Use a private directory with appropriate permissions. Copied files inherit destination permissions.

Review the source, destination, estimated bytes and available space. The estimate includes SQLite logical pages, the content store and auxiliary files. The check reserves another 16 MiB. Filesystem allocation, new snapshots, journals and SQLite temporary files can require more. Confirmation saves a request and quits. Reopen the program to copy and verify the data. Avoid editing watched files until monitoring resumes. Edits made while the app is closed have no live watcher.

Use **Move back to default** to copy the latest library into a new `library-<uuid>` below the default data directory. This preserves the initial database and later changes. There is no automatic source deletion, merge or in-place rollback.

## Recovery

- **Interrupted before the copy started.** The queued operation rechecks both roots, directory identity, capacity and watched folders on the next launch.
- **Interrupted while copying.** A durable copying record still names the source. Reopen the app. The interruption message identifies both paths. A normal copy or verification failure also leaves the source active. Verify the active path in Settings, run the integrity check and inspect a known version. Keep any partial copy separate and choose a different empty target to retry.
- **Switch already committed.** Only the new library receives writes. If the last launch ended before showing a result, check the active location. To go back, migrate the active data to a fresh location. Never paste an old database or CAS over a live library.
- **Drive missing, wrong identity, damaged records or access denied.** Quit, restore the original drive letter or mount and permissions, free space if needed, then relaunch. If recovering from a backup, keep independent copies first. Restore a consistent set of the control records, activation records and matching active library while the app is closed. Include any SQLite sidecars from the same point in time. Do not edit the journal, remove identity files or start a pre-migration binary. If the current drive is permanently lost, the retained source can only contain history up to migration. Keep it separate for manual recovery and preserve newer copies.
- **Storage loss during operation.** Managed CAS writes and removals check identity. A background check stops watchers, displays an error and exits on a missing or mismatched marker. Reconnect and verify before resuming. No software check can recover writes lost to sudden device failure.

## On-disk contract

The original `directories::ProjectDirs::data_local_dir()` is the stable default. See [platform paths](../README.md#where-your-data-lives). Its `.storage-v1` directory holds ordered, immutable JSON records. The highest contiguous record identifies the active library and any pending operation. The sibling directory named by appending `.storage-activations` to the default directory name records activated library identities and detects a stale or missing journal. It cannot authorize activation by itself. Preserve both directories. Erasing all control data together with the default library can be indistinguishable from first use.

The active root contains `db.sqlite`, `cas/`, `activity.log` when present, and future auxiliary files. The `storage_library_id` setting and `cas/.library-id` must match the record. Configured libraries open without SQLite CREATE. Existing 0.3.2 libraries at the default path are adopted in place. A fresh install can migrate immediately with zero snapshots. Old binaries do not understand storage records. Do not alternate them with this build.

## Integration notes

- Keep resolution in `src-tauri/src/storage`. Start new workers only after storage initialization. Use `AppState.data_dir`, its shared SQLite connection and managed CAS for every snapshot, cleanup, export guard and activity log. Do not cache a separate default path or open another SQLite database for directory snapshots.
- The single-instance app consumes a queued request before exposing AppState or launching watchers and cleanup. An immediate SQLite transaction excludes writers while a separate connection uses the SQLite backup API, including committed WAL pages. Files use exclusive creation on the target disk. The activation record is published locally only after verification, synchronization and reopening with the new identity. No cross-volume rename is required.
- The verifier compares SQLite integrity, foreign keys, schema and typed table contents. It checks the full auxiliary inventory, SHA-256 of copied bytes, decompressed hashes of CAS objects and the presence of referenced objects. New tables in the same database and ordinary manifest files under the active root are included. Reserve `.storage-v1`, `cas/.library-id` and SQLite sidecar names. Register future CAS references in `cas_refs`, extend `check_references` for additional reference tables and update retention and GC together.
- Paths must be local and disjoint from protected and watched folders. Mounted network filesystems and unusual filesystem aliases may be difficult to identify on Unix. Avoid cloud-sync folders and changing directory links or contents during the move. The checks target accidental misuse on a trusted local filesystem. They do not defend against an adversary racing filesystem operations or rewriting all control metadata.
- Regression tests use independent synthetic temporary directories and Tauri mocks. Run `cargo test --manifest-path src-tauri/Cargo.toml --lib` and `node --test tests/*.test.mjs` with an isolated temp and build environment. On Windows the test executable may require a Common Controls v6 manifest to load the dialog plugin. Apply it only to an isolated test copy.
