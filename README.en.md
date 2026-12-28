<p align="center">
  <img src="docs/brand/timefold.png" width="96" height="96" alt="TimeFold">
</p>

<h1 align="center">TimeFold</h1>

<p align="center">A timeline for your folders.</p>

<p align="center"><a href="README.md">简体中文</a> · <strong>English</strong></p>

TimeFold is an open-source, local-first file versioning and backup tool. It automatically records file changes, lets you explore your folders through time, compare revisions, and recover previous work.

No Git. No cloud services. No changes to your workflow.

## Download TimeFold 0.3.4

**Before upgrading, quit TimeFold completely and make a separate backup of the entire library and its control records.** The first launch may upgrade the library in place. Read [Library upgrades and recovery](#library-upgrades-and-recovery) first.

| System | Download | First launch |
| --- | --- | --- |
| Windows x64 | [TimeFold-v0.3.4.exe](https://github.com/KyanZhu/TimeFold/releases/download/v0.3.4/TimeFold-v0.3.4.exe) | Requires WebView2 Runtime. Run the single unsigned EXE directly. |
| macOS (Apple silicon and Intel) | [TimeFold-v0.3.4-macos-universal.zip](https://github.com/KyanZhu/TimeFold/releases/download/v0.3.4/TimeFold-v0.3.4-macos-universal.zip) | Unzip the universal build and open `TimeFold.app`. The app has only an ad hoc signature. It has no Developer ID signature or Apple notarization. |

In the sidebar, click **Add folder** (+), choose a folder to protect and confirm what to monitor.

Both release packages were built in the cloud and passed static checks. Launch on physical devices remains unverified. Your system may block the app. Keep system protections enabled. [Release notes](https://github.com/KyanZhu/TimeFold/releases/tag/v0.3.4) · [SHA-256 checksums](https://github.com/KyanZhu/TimeFold/releases/download/v0.3.4/SHA256SUMS.txt)

## ✨ Features

### 🕒 Folder Timeline

Explore how your folders change over time.

- Scroll or drag the timeline to navigate your history.
- Jump to dates and folder snapshots using color-coded markers.
- Expand or collapse daily backup records. Folder snapshot markers without notes show local time in `HH:mm`.
- Review added, modified, and removed files.
- Browse history without changing your current files.

### 📸 Folder Snapshots

Capture the state of an entire folder at an important moment.

Whether you’re submitting a paper, finalizing a design, or releasing a project, you can create a folder snapshot and add a note to make it easy to find later.

A complete folder snapshot preserves the contents of your files, the directory structure, and even empty folders.

### ⚡ Automatic Versioning

Choose the folders you want to monitor and leave the rest to TimeFold.

- Automatically detect and record file changes.
- Take a snapshot of a single file manually.
- Customize the monitoring scope, exclusion rules, and version retention policies.
- Deduplicate and compress content to save storage space.

### 🔍 Version Comparison

See at a glance what changed in a file.

- Compare text files line by line.
- Highlight additions and deletions.
- Preview earlier versions of images.
- Add and edit notes on important versions.

### ↩️ Restore from History

Choose the recovery method that fits your needs.

| Recovery method | When to use it |
| --- | --- |
| Restore a single file | Revert a file to an earlier version |
| Selective recovery | Retrieve specific files from your history |
| Export a folder snapshot | Export a past snapshot to an empty folder while keeping your current files intact |
| Restore a folder in place | Return the entire folder to the state captured in a complete snapshot |

You can preview changes before restoring. When restoring a folder in place, TimeFold saves the current contents first so you can roll back.

### 💾 Local Storage

- All backup data is stored locally.
- Choose where to store your backup database.
- Move your backup database and its history.
- Reconnect to an existing backup database.
- Keep and browse a folder’s history after you stop monitoring it.

### 🌐 Languages

Choose Simplified Chinese or English, or follow your system language.

## 🚀 Quick Start

1. **Add a folder**<br>
   Choose what to monitor. You can cancel during preview or setup. If the folder has already been added, cancellation pauses monitoring and keeps saved versions.

2. **Work as usual**<br>
   The initial scan reports progress and failures. Pausing the scan also pauses monitoring. Resume monitoring to recheck files and continue. Intermediate changes during a pause may be lost.

3. **Capture key moments**<br>
   Create a folder snapshot at an important milestone and add a note.

4. **Revisit your history**<br>
   Open the folder timeline, find the record you need, preview the changes, and restore your work.

You can use a single file’s history to restore that file. Restoring an entire folder requires a complete, verified folder snapshot.

## Library upgrades and recovery

**Back up the whole folder, including hidden files.** Quit the app, including its tray process. Keep `db.sqlite`, all companion logs, `cas/` (including `.library-id`) and `.storage-v2/` (journal and activation receipt) from the same backup together. The local `TimeFold-last-library.json` remembers only the location. If the library is missing after a move or reinstall, reconnect the drive or select the library again.

- **Older installations.** Finish pending moves or switches in the original environment. Keep the old library, its original control directory with `.storage-v1/`, matching sibling `*.storage-activations/` directories and any selection records, especially with custom storage. Upgrade requires verification. If records are missing, preserve everything and restore one consistent backup.
- **Space and rollback.** An in-place upgrade creates and verifies `.storage-v2/before-upgrade/` inside the library. Allow space on that drive for another full copy, a 16 MiB reserve and temporary files. This internal copy cannot be selected directly and stays behind during migration. Avoid alternating app versions on one library. To downgrade, restore the independent pre-upgrade backup with its matching control records. Replacing the EXE or app alone cannot roll back the library.
- **Switching and moving.** Use **Select existing database** in **Settings → Storage** or when offered at startup. Select the complete, closed library folder. For a library named `data`, you can also select its parent. Check paths, counts and notes before confirming a restart. After switching, review each paused watch before resuming it. **Migrate database** copies to a separate empty local folder. Libraries stay separate. Switching back requires selecting and verifying the retained original.
- **Partial recovery.** When a review is available, recover all available history, complete folders only or a manual selection. Verified items go into a new library. Switching requires separate confirmation. An isolated export of uncertain history can recover content only and cannot be activated. Windows can offer a separately confirmed copy for verified SQLite WAL data. macOS library selection does not support this WAL workflow. Keep the original and all logs.

## 🔒 Privacy and Data Safety

TimeFold works entirely offline and requires no account.

You control your files and backup data. For important files, we recommend keeping a separate backup on another physical device.

## 🛠️ Tech Stack

Rust · Tauri 2 · React · TypeScript · SQLite · Zstandard

## ❤️ Acknowledgments

TimeFold is based on [ZFileTimeMachine](https://github.com/TheHolyOneZ/ZFileTimeMachine) by [TheHolyOneZ](https://github.com/TheHolyOneZ) and is now maintained independently by [KyanZhu](https://github.com/KyanZhu).

Thank you to the original author and all developers who contribute to the open-source community.

## 📄 License

[GNU](https://www.gnu.org/licenses/) [GPL-3.0 or later](LICENSE)
