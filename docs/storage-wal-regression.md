# Windows selection regression, Test4

## Finding

Base commit `0b9f59bd198eda46dfad043aa59b9e7741840c42`. The two recorded paths and the red message in the supplied screenshot establish a conflict and a failed selection attempt. They cannot identify the chosen root, the state of its files, or another running process.

On this base, `storage/select.rs::closed` converted every database guard open error, any WAL, SHM or rollback journal, and every sidecar metadata error except a missing file into the same busy diagnostic. `activate` also converted every exclusive transaction start failure. `commands::selection_storage` mapped preview and queue failures in conflict mode through `conflict_error`. `choice::start_choice` used that same mapping on restart. The UI rendered `selectionError` with `storageLocked` in all these cases. Settings and disconnected-library selection used the bilingual diagnostic.

Independent child processes opened synthetic tagged libraries with the pinned rusqlite 0.31.0 and bundled SQLite 3.45.0 on Windows. The parent waited for each child to exit before calling the real conflict preview. The following sizes are observed bytes in this fixture.

| Child action | WAL | SHM | Base preview | Fixed behavior |
| --- | ---: | ---: | --- | --- |
| Drop the last connection | absent | absent | Accepted | Reconnect in place |
| Open a WAL transaction, commit without changes, exit without dropping | 0 | 32768 | Busy | Verified copy offered |
| Commit a setting, FULL checkpoint, exit without dropping | 8272 | 32768 | Busy | Verified copy offered |
| Commit a setting, exit without checkpoint | 8272 | 32768 | Busy | Verified copy includes setting |
| Exclusive SQLite writer, commit and exit without dropping | 8272 | absent | Same guard by inspection | Verified copy includes setting |

SQLite reopened the first four baseline fixtures with their expected settings. Equal file sizes cannot distinguish a checkpointed database from WAL-only commits.

## Exit and locking

- Closing to the tray hides the window and leaves monitoring and the database live. A hidden mock window with the real shared database produced Windows sharing violation 32. A separate SQLite process holding BEGIN IMMEDIATE blocked preview. Releasing it normally allowed retry and activation.
- Tray Quit, the startup Quit action and Windows migration restart request app exit. Normal last-window close also reaches the Tauri exit event when hiding is disabled. The Windows handoff waits for the parent process, which releases handles but cannot guarantee SQLite destructors ran. The conflict screen has no active database or monitoring state. Repeated preview and cancellation released their guards.
- In independent Tauri 2.11.2 mock-runtime processes, exiting directly at the exit event left WAL and SHM. The Windows exit callback now signals watchers and drops the idle shared connection before process exit. Neither sidecar remained and the committed setting survived. The callback avoids blocking the event loop or interrupting an active transaction. Busy shutdown, another client and abrupt process exit can still leave sidecars. No delivery executable, native tray automation or real profile was used.

## Recovery boundary

On Windows the reader checks local plain files and denies write and delete opens. Without sidecars it uses the existing immutable reader. With a WAL, it copies the guarded database, WAL and any SHM to a private temporary directory, compares SHA-256 hashes, and runs SQLite recovery only there. SQLite rebuilds its index under exclusive locking. A full checkpoint must account for the entire WAL by committed frame count and page size. Both supplied SQLite wal-index headers must agree, including the frame count and the WAL generation for nonempty logs. The standard schema, library ID, integrity, foreign key, typed row, path, CAS, manifest and pin checks still apply.

Preview, confirmation and restart check the same source identities and hashes and the proposed destination. Confirmation authorizes a new sibling with its own ID. Startup uses the SQLite backup API and the verified migration file copier, repeats the logical comparison before tagging and pausing, and publishes only a successful copy. Both originals remain intact. A failed or interrupted copy can consume space in a separate directory. Do not select partial output. Keep all original files. The check is conservative about stale tails, spilled uncommitted frames and mismatched indices. No result can certify history already missing from the supplied file set.

## Regression results

- All 125 Rust library tests passed. Coverage includes migration handoff, competing launches, clean selection, both conflict roots, custom migration and selection from Settings. For each WAL-only history fixture the main database remained byte-identical to its empty starting state. Three opens of the recovered copy preserved one file version, one folder point, three notes, paused monitoring and two archives. Snapshot bytes and exported bytes matched, including NUL and 0xff. Two more opens after switching back kept the other library active. Original trees were compared by path and bytes.
- An uncommitted in-memory overwrite did not replace the committed setting. A spilled transaction, a damaged last frame, a truncated WAL with a nonempty index, mismatched salts, orphan SHM and a rollback journal all blocked selection. A read-only Windows file attribute, invalid database and missing CAS object produced separate access, SQLite and content verification failures. ACL changes were not required.
- A WAL-only commit, an index-only byte change or a substituted destination invalidated consent. A change after queueing left no activation receipt and did not auto-retry. The tests compare original file bytes on cancellation and rejection.
- TypeScript checking passed. Six Node storage and localization tests passed. The English and Chinese Chromium fixtures passed with synthetic IPC, covering busy feedback, retry without a new picker, copy path and size, cancel and explicit recovery confirmation.

## Reproduction

Set TEMP, TMP and CARGO_TARGET_DIR to isolated test directories. Build with `cargo test --manifest-path src-tauri/Cargo.toml --offline --locked --no-default-features --lib --no-run`. On this host the isolated test executable copy needed the Windows SDK Common Controls v6 manifest described in [storage migration](storage-migration.md). Run that copy with `--test-threads=4`, or filter by `journal_tests`, `exit_event_closes` and `storage::restart_tests`. Child processes use the same test binary and disposable fixture roots.

In an isolated frontend copy with offline locked dependencies, run `tsc --noEmit`, `node --test --test-concurrency=1 tests/storage.test.mjs tests/i18n.test.mjs`, build the test frontend with Vite and run `python tests/storage_ui.py`. The fixture intercepts requests locally and uses a disposable browser context.
