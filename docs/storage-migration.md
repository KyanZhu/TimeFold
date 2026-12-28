# Moving and recovering backup storage

> This document describes the older v1 storage layout. For 0.3.4 test builds, use the [current upgrade and recovery guide](../README.en.md#library-upgrades-and-recovery) or [简体中文](../README.md#备份库升级和恢复).

## Reconnect a retained library

**Settings → Storage** (**设置 → 存储空间**) has two separate actions.

- **Migrate database** (**迁移数据库**) copies the current database, settings, versions and backup files to an independent empty folder. **Move back to default** is a migration.
- **Select existing database** (**选择已有数据库**) uses a complete, closed library where it already lives. On Windows, a verified WAL requires separate confirmation to use a recovered copy as described below. For example, after a reinstall creates an empty library, select the previous custom root containing both `db.sqlite` and `cas/`. Selecting a file, an export folder or `cas/` itself will fail.

Wait for saves, scans and restores to finish. Close other instances. Check the original and selected paths, version and folder snapshot counts, notes, latest backup time and previous monitoring state. Counts include retained history that may be hidden in the UI. Preview and cancel leave both libraries untouched. Large libraries require time to verify the referenced content. Confirm to restart. Keep both disks connected and do not change either folder during verification.

Check the result and active directory before continuing. On success the selected library's settings apply. All its watches are **saved as paused**. Review each path and retention policy before resuming that folder. Automatic startup removal of stale deleted folders and protected entries stays disabled after selection, including after later migrations. Manual cleanup and retention on new saves still apply. The previous library remains separate. To roll back, select its root through the same action. Changes made to one library do not follow you to the other.

If verification fails, the current library remains selected and its existing monitoring settings apply when available. If the recorded path is offline, the startup error screen also offers selection. This requires an intact, idle control journal and matching activation receipts. Reconnect a complete library, for example after a drive letter change. A second accessible root with the same identity is a conflict. Restore damaged control records or resolve pending migrations in the original environment first.

### Two backup locations at startup

If both installations have storage records, TimeFold stops before creating a database, cleaning history or starting any watches. Expand **Show recorded locations** to see possible roots, including custom paths. Choose **Select existing database** and inspect the path, history and notes before confirming. You can cancel and inspect another library. A folder containing a control journal may have an older history than its recorded custom location.

On confirmation TimeFold writes a request under `TimeFold/.storage-choice/.storage-v1` in the local data directory. It checks both original journals and receipts and rechecks the selected library on restart. A failed check leaves monitoring off and requires another confirmation. A successful activation saves the selected watches as paused, keeps stopped folders archived, and creates a separate activation receipt under `TimeFold/.storage-choice.storage-activations`. Keep both directories with the original storage records. Later starts use this journal even if the other installation is offline. To return to the other library, use **Settings → Storage → Select existing database** with its original root. No files are merged or deleted.

### Compatibility and limits

Selection accepts local libraries tagged by TimeFold with matching database and CAS UUIDs, the current schema including folder points, pins, notes and triggers, and zero SQLite application and user versions. It compares stored schema SQL with an in-memory reference. A version label alone is insufficient. Untagged 0.3.2 libraries cannot be selected directly. Existing default-location upgrades still follow the original adoption path.

Quit other instances from the tray and close database tools before reconnecting. Hiding a window keeps the connection open. After releasing a lock, choose **Retry preview** (**重新预览**). This reads the folder again and always requires confirmation.

On Windows a closed library with `db.sqlite-wal` can be checked in a temporary directory. Allow space there for the database and logs. Review the history, the original path and the proposed sibling folder `TimeFold-recovered-<UUID>`. **Restart and recover to a copy** (**重启并恢复到副本**) authorizes a full independent copy, including the content store, with a new library ID and paused watches. Even an empty or checkpointed WAL takes this route. Keep the original folder, WAL, SHM and activation records together. If the operation is interrupted, keep partial copies separate and check the active location before starting another operation.

An unverified or incomplete WAL, SHM without WAL, or a rollback journal blocks selection. Other platforms still block all SQLite sidecars. Preserve the complete set and recover a consistent backup in the original environment before retrying. Never remove a sidecar to force selection. See the [Windows regression report](storage-wal-regression.md).

The app checks the database, object hashes, manifests, paths and library identity before writing the confirmed selection. Windows also denies database writers during preview. A single exclusive SQLite connection handles activation. The only intentional data change during activation is pausing monitoring. If interrupted after saving pauses but before publishing the local record, the selected library may stay paused. Check the active location on restart. File identities and checksums detect accidental replacement, not coordinated malicious rewriting or hardware failure. Older builds cannot interpret a selection journal. Keep the matching application and control records.

## Before moving

Open **Settings → Storage** (**设置 → 存储空间**). Wait for any scan, restore or cleanup to finish. Save or revert other settings. Choose a dedicated, existing, empty local folder, including on another drive. Keep both disks online. Use a private directory with appropriate permissions. Copied files inherit destination permissions.

Review the source, destination, estimated size and available space in decimal MB or GB. The estimate includes SQLite logical pages, the content store and auxiliary files. The check reserves another 16 MiB. Filesystem allocation, new snapshots, journals and SQLite temporary files can require more. Confirmation saves a request and restarts TimeFold. If restart fails, wait for the app to exit, then reopen the same executable manually. Check the active location on the result screen. Avoid editing watched files until monitoring resumes. Edits made while the app is closed have no live watcher.

On Windows, **Move back to default** targets `%LOCALAPPDATA%\TimeFold\data`. When the current library is its parent `%LOCALAPPDATA%\TimeFold`, first use **Migrate database** to migrate to a separate empty sibling such as `%LOCALAPPDATA%\TimeFold-tmp`. After the first restart and verification, select **Move back to default** and check the destination before confirming the second restart. Keep the parent and intermediate libraries. Do not copy a directory into itself.

If a previous default is retained, TimeFold chooses a fresh `library-<uuid>` under the default directory. An unrelated nonempty directory blocks the operation. This preserves the initial database and later changes. There is no automatic source deletion, merge or in-place rollback.

## Recovery

- **Interrupted before the copy started.** The queued operation rechecks both roots, directory identity, capacity and watched folders on the next launch.
- **Interrupted while copying.** A durable copying record still names the source. Reopen the app. The interruption message identifies both paths. A normal copy or verification failure also leaves the source active. Verify the active path in Settings, run the integrity check and inspect a known version. Keep any partial copy separate and choose a different empty target to retry.
- **Switch already committed.** Only the new library receives writes. If the last launch ended before showing a result, check the active location. To keep the latest changes, migrate the active data to a fresh location. To use the retained state instead, select the previous library. Never paste an old database or CAS over a live library.
- **Drive missing, wrong identity, damaged records or access denied.** Quit, restore the original drive letter or mount and permissions, free space if needed, then relaunch. If recovering from a backup, keep independent copies first. Restore a consistent set of the control records, activation records and matching active library while the app is closed. Include any SQLite sidecars from the same point in time. Do not edit the journal, remove identity files or start a pre-migration binary. If the current drive is permanently lost, the retained source can only contain history up to migration. Keep it separate for manual recovery and preserve newer copies.
- **Storage loss during operation.** Managed CAS writes and removals check identity. A background check stops watchers, displays an error and exits on a missing or mismatched marker. Reconnect and verify before resuming. No software check can recover writes lost to sudden device failure.

## On-disk contract

Existing installations retain their original control directory (`directories::ProjectDirs::data_local_dir()`). Fresh Windows installations use `%LOCALAPPDATA%\TimeFold\data` for the control directory and initial library. An explicit selection resolves competing journals as described above. See [platform paths](../README.md#where-your-data-lives). Its `.storage-v1` directory holds ordered, immutable JSON records. The highest contiguous record identifies the active library and any pending operation. The sibling directory named by appending `.storage-activations` to the control directory name records activated library identities and detects a stale or missing journal. It cannot authorize activation by itself. Preserve both directories. Erasing all control data together with the default library can be indistinguishable from first use.

The active root contains `db.sqlite`, `cas/`, `activity.log` when present, and future auxiliary files. The `storage_library_id` setting and `cas/.library-id` must match the record. Configured libraries open without SQLite CREATE. Existing 0.3.2 libraries at the default path are adopted in place. A fresh install can migrate immediately with zero snapshots. Old binaries do not understand storage records. Do not alternate them with this build.

## Integration notes

- Keep resolution in `src-tauri/src/storage`. Start new workers only after storage initialization. Use `AppState.data_dir`, its shared SQLite connection and managed CAS for every snapshot, cleanup, export guard and activity log. Do not cache a separate default path or open another SQLite database for directory snapshots.
- The single-instance app consumes a queued request before exposing AppState or launching watchers and cleanup. An immediate SQLite transaction excludes writers while a separate connection uses the SQLite backup API, including committed WAL pages. Files use exclusive creation on the target disk. The activation record is published locally only after verification, synchronization and reopening with the new identity. No cross-volume rename is required.
- The verifier compares SQLite integrity, foreign keys, schema and typed table contents. It checks the full auxiliary inventory, SHA-256 of copied bytes, decompressed hashes of CAS objects and the presence of referenced objects. The verifier checks folder_points, point_objects and folder_point_notes, validates each sealed manifest and its pins, and counts file versions and folder pins independently. New tables in the same database and ordinary manifest files under the active root are included. Reserve `.storage-copying`, `.storage-v1`, `cas/.library-id` and SQLite sidecar names. Register future CAS references in `cas_refs`, extend `check_references` for additional reference tables and update retention and GC together.
- Paths must be local and disjoint from protected and watched folders. Mounted network filesystems and unusual filesystem aliases may be difficult to identify on Unix. Avoid cloud-sync folders and changing directory links or contents during the move. The checks target accidental misuse on a trusted local filesystem. They do not defend against an adversary racing filesystem operations or rewriting all control metadata.
- The `Selecting` journal phase is distinct from `Queued` and `Copying`. It can authorize a return to a known path and identity. The activation log tracks repeated visits. New migration destinations carry `.storage-copying` from before tagging until the local journal commits them. Preserve this guard and the protected path registrations when integrating new storage flows.
- Regression tests use independent synthetic temporary directories and Tauri mocks. Run `cargo test --manifest-path src-tauri/Cargo.toml --lib` and `node --test tests/*.test.mjs` with an isolated temp and build environment. On Windows the test executable may require a Common Controls v6 manifest to load the dialog plugin. Apply it only to an isolated test copy.

## Independent conflict checks

Use disposable local temporary directories for the test runner and build artifacts. No desktop installation or user profile is needed. Run `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib --no-default-features storage::return_tests::conflict_` and the storage UI tests (`node --test tests/storage.test.mjs tests/i18n.test.mjs`, then `python tests/storage_ui.py` against the test frontend). The browser fixture uses synthetic IPC.

1. With two separate initialized roots, verify startup stops. Preview the TimeFold root and cancel. Compare every directory entry and file byte with the original tree.
2. Confirm, start twice, compare restored binary content, version and folder notes, paused watches and archived folders. Compare the unselected root and original journals before switching back.
3. Repeat with a legacy custom location, a disconnected source and a stale legacy journal after confirmation. Losing the new control journal while its receipts remain must stop startup.
4. Between checks, replace the marker, lock the database, add a pending migration or sidecar, change the selected history or corrupt the receipts. Verify that no activation receipt is published and no automatic retry starts monitoring.
