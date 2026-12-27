<p align="center">
  <img src="docs/brand/timefold.png" width="96" height="96" alt="TimeFold">
</p>

<h1 align="center">TimeFold</h1>

<p align="center">为选定的文件夹自动保存本地版本，离线对比文本改动，找回被覆盖的文件。</p>

<p align="center"><strong>简体中文</strong> · <a href="README.en.md">English</a></p>

## 找回昨天写的结尾

1. 在侧边栏选择「添加文件夹」，选中存放稿件的目录，设置为「每次保存时」记录版本。
2. 假设你今天改写了 `草稿.md`，想找回昨天的结尾。打开文件的历史记录，选中昨天保存的版本，逐行对比差异。
3. 如果想恢复整篇稿件，选择「恢复此版本」，勾选「先将当前文件保存为一个版本」，核对后确认。

你也可以按文件名搜索所有受监控的文件夹，排除缓存目录，或按天数和版本数限制保留的历史记录。

> **恢复前请先备份。** 原位恢复会覆盖当前文件。批量恢复时，建议先预览，再导出到空文件夹核对。本地历史无法防止硬盘损坏，请在另一台设备上保留独立备份。

## 版本与源码

- **[v0.3.2](https://github.com/KyanZhu/TimeFold/tree/v0.3.2)** 是当前公开的源码版本，支持简体中文和英文。构建出的应用仍显示为 `ZFileTimeMachine`。
- **0.3.3** 正在试用中，本页不提供试用包。
- **`main`** 的应用代码仍是 0.3.0 历史基线。要使用上述功能，请从 v0.3.2 标签构建。

## 从源码构建

先安装 Git、Node.js 20 或更高版本、pnpm 10、稳定版 Rust 和所在平台的 [Tauri 2 系统依赖](https://v2.tauri.app/start/prerequisites/)。以下命令会启动开发模式。

```sh
git clone --branch v0.3.2 --single-branch https://github.com/KyanZhu/TimeFold.git
cd TimeFold
pnpm install
pnpm tauri dev
```

退出开发模式后，在项目根目录运行 `pnpm tauri build` 即可打包。

## 项目来源与致谢

TimeFold 基于 [TheHolyOneZ](https://github.com/TheHolyOneZ) 的 [ZFileTimeMachine](https://github.com/TheHolyOneZ/ZFileTimeMachine) 二次开发，由 KyanZhu 独立维护。感谢原作者及所有贡献者。

ZFileTimeMachine © 2026 TheHolyOneZ。你可以依照 [GNU GPL-3.0 或后续版本](LICENSE) 使用、修改和再分发本软件。分发修改版时须遵守相应的 GPL 条款。本软件不提供任何担保。

<details>
<summary>原始版权与许可声明</summary>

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
