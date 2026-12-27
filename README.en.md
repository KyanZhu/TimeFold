<p align="center">
  <img src="docs/brand/timefold.png" width="96" height="96" alt="TimeFold">
</p>

<h1 align="center">TimeFold</h1>

<p align="center">A timeline for your folders.</p>

<p align="center"><a href="README.md">简体中文</a> · <strong>English</strong></p>

TimeFold is an open-source, local-first file versioning and backup tool. It automatically records file changes, lets you explore your folders through time, compare revisions, and recover previous work.

No Git. No cloud services. No changes to your workflow.

## ✨ Features

### 🕒 Folder Timeline

Explore how your folders change over time.

- Scroll or drag the timeline to navigate your history.
- Jump to dates and folder snapshots using color-coded markers.
- Expand or collapse daily backup records.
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
   Select the folder you want to protect and choose what to monitor.

2. **Work as usual**<br>
   Edit and save files as you normally would. TimeFold records changes in the background.

3. **Capture key moments**<br>
   Create a folder snapshot at an important milestone and add a note.

4. **Revisit your history**<br>
   Open the folder timeline, find the record you need, preview the changes, and restore your work.

You can use a single file’s history to restore that file. Restoring an entire folder requires a complete, verified folder snapshot.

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
