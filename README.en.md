<p align="center">
  <img src="docs/brand/timefold.png" width="96" height="96" alt="TimeFold">
</p>

<h1 align="center">TimeFold</h1>

<p align="center">Keep a local history of the folders you choose, compare text changes, and restore earlier versions offline.</p>

<p align="center"><a href="README.md">简体中文</a> · <strong>English</strong></p>

## Recover a paragraph you deleted

1. Choose **Add folder** in the sidebar, select your writing folder, and set it to **Every save**.
2. Suppose you rewrote `draft.md` today and miss yesterday’s ending. Open the file history and select yesterday’s version to see what changed line by line.
3. To bring back the whole draft, choose **Restore this version**, check **Keep the current file as a version first**, and review the changes before confirming.

You can also search by filename across watched folders, exclude cache directories, and limit how many versions to keep or how long to keep them.

> **Back up your files before restoring.** Restoring in place overwrites current files. For a batch recovery, preview the changes and export to an empty folder first. Keep an independent backup on another device in case your drive fails.

## Versions and source

- **[v0.3.2](https://github.com/KyanZhu/TimeFold/tree/v0.3.2)** is the current public source version. It supports English and Simplified Chinese. The built app still uses the name `ZFileTimeMachine`.
- **0.3.3** is in testing. This page does not offer a trial build.
- **`main`** still contains the historical 0.3.0 application code. Build from the v0.3.2 tag for the features described above.

## Build from source

Install Git, Node.js 20 or later, pnpm 10, stable Rust, and the [Tauri 2 prerequisites](https://v2.tauri.app/start/prerequisites/) for your platform. To run the app in development mode, use the following commands.

```sh
git clone --branch v0.3.2 --single-branch https://github.com/KyanZhu/TimeFold.git
cd TimeFold
pnpm install
pnpm tauri dev
```

After stopping the development server, run `pnpm tauri build` from the project root to package the app.

## Project origins and acknowledgments

TimeFold builds on [ZFileTimeMachine](https://github.com/TheHolyOneZ/ZFileTimeMachine) by [TheHolyOneZ](https://github.com/TheHolyOneZ). KyanZhu maintains TimeFold independently. Thank you to the original author and all contributors.

ZFileTimeMachine © 2026 TheHolyOneZ. You may use, modify, and redistribute this software under the [GNU GPL-3.0 or later](LICENSE). Distributed modifications must comply with the applicable GPL terms. This software comes without warranty.

<details>
<summary>Original copyright and license notice</summary>

```
ZFileTimeMachine
Copyright (C) 2026  TheHolyOneZ

This program is free software: you can redistribute it and/or modify
it under the terms of the GNU General Public License as published by
the Free Software Foundation, either version 3 of the License, or
(at your option) any later version.

This program is distributed in the hope that it will be useful,
but WITHOUT ANY WARRANTY; without even the implied warranty of
MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the
GNU General Public License for more details.

You should have received a copy of the GNU General Public License
along with this program. If not, see <https://www.gnu.org/licenses/>.
```

</details>
