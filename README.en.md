<p align="center">
  <img src="docs/brand/timefold.png" width="96" height="96" alt="TimeFold">
</p>

<h1 align="center">TimeFold</h1>

<p align="center">TimeFold tracks how a folder changes on your computer so you can recover a paragraph or a whole set of files.</p>

<p align="center"><a href="README.md">简体中文</a> · <strong>English</strong></p>

## What can TimeFold do?

Yesterday you sent off `draft.md` and its matching `illustration.png`. Today you rewrote the ending and swapped the image. To get just the old paragraph back, open the draft’s history. To recover the pair you sent, look for a folder snapshot from that time.

## Start recording

1. Choose a folder in the welcome guide or select **Add folder** in the sidebar. Pick your writing folder, check the items you want to track, and choose **Start watching**.
2. Edit and save as usual. By default, TimeFold records file changes locally and tries to take folder snapshots during the first scan and when it detects changes. It works offline.
3. Before sending your work, save both files. On the **Files** tab, choose **Folder snapshot**, add an optional note such as “Friday submission,” and select **Create snapshot**. To capture just one file, select it and click the camera button. If nothing has changed, TimeFold skips the duplicate. Use **Add note** on the existing record instead.

TimeFold opens the default backup library unless you choose another. Under **Settings** → **Storage** → **Backup storage**, use **Select existing database** to switch libraries or **Migrate database** to move the current library to a separate, empty local folder.

## Explore the folder timeline

Open **Folder timeline**. The list on the right runs from oldest at the top to newest at the bottom. Scroll up in the list to see earlier records or drag the slider to move quickly. Hollow circles take you to the latest record on a given day. Solid circles take you to folder snapshots or the first backup. Browsing leaves your files untouched.

- **Single file** shows what changed since the previous save of that file. The list of last known paths may be incomplete. You cannot restore the whole folder from this record.
- **Folder snapshot** lists the files and folders saved together. Select **Only changes** to see paths added, changed, or removed since the previous available snapshot. A first backup containing only individual file records cannot restore the whole folder either.

## Recover yesterday’s work

**Just the ending or the whole draft.** Under **Files**, open `draft.md` and select yesterday’s record to compare it with the current text line by line. If you only want the ending, copy it from the comparison and paste it into your editor. To restore the whole draft, click the restore button, check the time, leave the option to save the current file first enabled, and confirm. This leaves `illustration.png` untouched.

**The draft and illustration together.** In **Folder timeline**, find the snapshot from when you sent your work and check that it contains both files. Start with **Preview export to empty folder**. Choose an empty folder outside the backup library and all registered watch folders. Review the destination and differences, then select **Export copy**. Your working files stay in place. A **Partial folder snapshot** only supports exporting the items it contains.

**To replace the original folder contents**, close open files and choose **Preview in place**. Both the snapshot and the current folder must be free of excluded or oversized items. Once the checks pass and the preview shows differences, tick the confirmation box and choose **Replace in place**. TimeFold first moves all current contents, including newer files, to a sibling folder for rollback. Keep the path shown on screen.

> Restoring in place overwrites the current file. Keep a separate backup of important files on another device in case your drive fails.

When you finish the project, right-click the folder in the sidebar, choose **Stop watching folder**, and confirm. Your files stay where they are. You can still browse saved records and notes under **Trash** in the sidebar. Trash never empties automatically. If the original folder is available and doesn’t conflict with another watched folder, choose **Restore monitoring** to resume with the previous settings. Confirming **Delete backups permanently** erases this folder’s history and settings from the current library. This cannot be undone. Your original files stay intact.

## Project origins and acknowledgments

KyanZhu independently maintains TimeFold, based on [ZFileTimeMachine](https://github.com/TheHolyOneZ/ZFileTimeMachine) by [TheHolyOneZ](https://github.com/TheHolyOneZ), with thanks to the original author and all contributors.

ZFileTimeMachine © 2026 TheHolyOneZ · [GNU GPL-3.0 or later](LICENSE) · [GNU licensing](https://www.gnu.org/licenses/)
