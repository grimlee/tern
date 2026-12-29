# Tern (DuckDB Portable Fork)

[English](#english) | [中文](#中文)

---

## English

Based on [`stencil-hq/tern`](https://github.com/stencil-hq/tern) (`feat/duckdb-portable` branch), this fork adds a **dual-engine DuckDB + SQLite database backend** and targets **portable, no-install Windows usage** while preserving Tern's native terminal and workspace features.

### Goals & Key Changes (Route B Dual-Engine)

1. **Automatic DuckDB + SQLite Routing**
   - **DuckDB engine**: Handles new in-memory databases, `.duckdb` / `.ddb` files, `.db` (or any extension) files carrying the DuckDB file header magic (`DUCK` at byte offset `8..12`), and analytical data files (`.parquet`, `.csv`, `.tsv`, `.jsonl`, `.ndjson`).
   - **SQLite engine**: Preserves native `rusqlite` for `.sqlite`, `.sqlite3`, SQLite `.db` files, and DB4S projects.
   - `.duckdb` and `.ddb` are registered in the database file-type table so they work directly in **Open Database**, **Attach Database**, and File Tree double-click.

2. **Read-Only Default for Existing DuckDB Files**
   - Opening an existing DuckDB file via **Open Database**, File Tree, or UI **Attach** defaults to `READ_ONLY` mode to prevent exclusive write-lock conflicts with external DuckDB processes.
   - **New Memory Database**, **New Database**, and explicit `ATTACH` statements run in **Execute** remain writable.

3. **Browse & Execute Compatibility for DuckDB**
   - Browse uses qualified catalog, schema and table names, even after `USE`. Only generated Browse filters use type casts and regular-expression translation.
   - Execute runs a statement once. Paging and exporting use its local binary snapshot. Each connection holds up to 32 snapshots totaling at most 2 GiB. The per-result limit is 512 MiB. A truncated result cannot be exported. Use DuckDB `COPY (SELECT ...) TO 'result.parquet'` for larger exports.
   - Captured JSON exports retain booleans and decimal literals. Duplicate column names get unique suffixes. Maps become arrays of key/value pairs. In Execute snapshots, zoned timestamps are labeled UTC; JSON distinguishes non-finite floating-point values ("NaN", "Infinity", "-Infinity") from null.
   - SQL writes commit immediately unless you start a transaction. Use Write Changes to commit or Revert Changes to roll back an explicit transaction. Grid editing and SQLite undo remain disabled.

4. **Portable (No-Install) Windows Build**
   - Ships as a self-contained portable package, using `TERN_CONFIG_DIR` to keep configuration and session state inside the portable directory.

### Import and save

- Import CSV uses the original catalog's `main` schema. Each file commits independently. Finish any explicit transaction first, and disable local number conventions. Turn off type detection for identifiers with leading zeros.
- Save Database As switches to a new `.duckdb` or `.ddb` copy. Detach other catalogs and persist temporary objects first. Choose an unused filename on a filesystem supporting hard links. Use Export for a data-file view.
- The default engine for a new `.db` file is SQLite. Choose `.duckdb` for a writable DuckDB database. Existing DuckDB files require the environment switch below for write access.

### Environment Variables

| Variable | Description |
| :--- | :--- |
| `TERN_DUCKDB_READ_WRITE=1` | Open existing DuckDB files in read-write mode (automatically falls back to read-only with a warning if locked) |
| `TERN_DB_ENGINE=sqlite` | Force all databases to use the native SQLite engine |
| `TERN_CONFIG_DIR=<dir>` | Relocate Tern's config and session state into a portable directory |

### Modified Files

- `lib/db/Cargo.toml`: adds the `duckdb` dependency (`download-lib`).
- `lib/db/src/sqlite/duckdb.rs`: DuckDB backend, magic-byte & extension routing, read-only default, Browse SQL rewrites, and temporal formatting.
- `lib/db/src/sqlite/mod.rs`, `lib/db/src/sqlite/worker.rs`: dual-engine worker dispatch.
- `lib/filetype/src/table.rs`: registers `.duckdb` and `.ddb` database extensions.

---

## 中文

基于 [`stencil-hq/tern`](https://github.com/stencil-hq/tern)（`feat/duckdb-portable` 分支），在保留 Tern 原生终端与工作区能力的同时，引入 **DuckDB + SQLite 双引擎数据库后端**，并提供**免安装 Windows 便携版**。

### 目标与核心改动（Route B 双引擎）

1. **DuckDB + SQLite 自动分流**
   - **DuckDB 引擎**：默认接管新建内存库、`.duckdb` / `.ddb` 文件、带有 DuckDB 文件头魔数（偏移 `8..12` 字节为 `DUCK`）的 `.db` 或任意后缀文件，以及 `.parquet` / `.csv` / `.tsv` / `.jsonl` / `.ndjson` 分析数据文件。
   - **SQLite 引擎**：完整保留原生 `rusqlite`，继续处理 `.sqlite` / `.sqlite3` / SQLite `.db` 等文件与 DB4S 项目。
   - `.duckdb` 与 `.ddb` 已加入数据库文件类型表，支持 **Open Database**、**Attach Database** 与文件树双击直接打开。

2. **已有 DuckDB 文件默认只读（防锁冲突）**
   - 通过 **Open Database**、文件树双击或界面 **Attach** 打开已有 DuckDB 文件时，默认以 `READ_ONLY` 模式挂载，避免抢占写锁导致外部 DuckDB 读写进程冲突。
   - **New Memory Database**、**New Database** 以及 **Execute** 标签页中手写的 `ATTACH` 语句仍保持可写。

3. **Browse & Execute DuckDB 兼容**
   - 浏览时保留完整的库名、Schema 和表名。切换数据库后，同名表仍指向原来的对象。筛选条件的类型转换和正则处理仅用于自动生成的浏览语句。
   - Execute 每条语句只执行一次，翻页和导出读取本地二进制快照。每个连接最多保留 32 份、合计 2 GiB，单份上限为 512 MiB。截断的结果无法导出，大结果可直接使用 `COPY (SELECT ...) TO 'result.parquet'`。
   - 快照导出 JSON 会给重名列分配唯一后缀，保留布尔类型和十进制数字，Map 保存为键值对数组。Execute 快照中的带时区时间戳标明 UTC；JSON 用字符串 "NaN"、"Infinity"、"-Infinity" 表示非有限浮点值，不会与 null 混淆。
   - SQL 写入默认自动提交。显式开启事务后，可通过 Write Changes 提交或 Revert Changes 回滚。表格编辑和 SQLite 撤销功能保持禁用。

4. **Windows 免安装便携版**
   - 提供独立便携包，通过 `TERN_CONFIG_DIR` 将配置与会话数据隔离在便携目录内。

### 导入与保存

- CSV 导入写入最初打开的数据库的 `main`，每个文件单独提交。导入前请先结束显式事务，并关闭本地数字格式选项。含前导零的编号建议关闭类型推断。
- 另存为会切换到新的 `.duckdb` 或 `.ddb` 副本。请先卸载附加数据库并保存临时对象，在支持硬链接的文件系统中选择未占用的文件名。直接打开的数据文件请使用导出功能。
- 新建 `.db` 默认使用 SQLite。新建可写 DuckDB 库请选择 `.duckdb`，写入已有文件需要启用下方环境变量。

### 环境变量开关

| 环境变量 | 说明 |
| :--- | :--- |
| `TERN_DUCKDB_READ_WRITE=1` | 以读写模式打开已有 DuckDB 文件（若文件被其他进程锁住，会自动降级为只读并提示） |
| `TERN_DB_ENGINE=sqlite` | 强制所有数据库走回原生 SQLite 引擎 |
| `TERN_CONFIG_DIR=<dir>` | 将 Tern 的配置与会话状态重定向到指定目录（用于便携隔离） |

### 主要改动范围

- `lib/db/Cargo.toml`：引入 `duckdb` 依赖（`download-lib`）。
- `lib/db/src/sqlite/duckdb.rs`：DuckDB 引擎实现、文件头魔数/后缀路由、默认只读控制、Browse SQL 改写与类型格式化。
- `lib/db/src/sqlite/mod.rs`、`lib/db/src/sqlite/worker.rs`：双引擎分发接线。
- `lib/filetype/src/table.rs`：注册 `.duckdb`、`.ddb` 数据库后缀。

---

<!-- Upstream stencil-hq/tern README below -->

<p align="center">
  <img src="https://stencil.so/og/tern.jpg" alt="Tern: a neoterminal for the Electron-weary. A Tern window shows omp drawing a Mermaid diagram, a diff, typeset math and a web page.">
</p>

<p align="center">
  <strong>A Rust native workspace that will go anywhere you do.</strong>
  <strong><a href="https://stencil.so/tern">stencil.so/tern</a></strong>
</p>

<p align="center">
  <a href="https://build.stencil.so/tern"><img src="https://img.shields.io/badge/download-build.stencil.so-34E4C9?style=flat&colorA=222222" alt="Download"></a>
  <a href="https://docs.stencil.so/tern/"><img src="https://img.shields.io/badge/docs-docs.stencil.so-8F9BFF?style=flat&colorA=222222" alt="Docs"></a>
  <a href="app/tern/CHANGELOG.md"><img src="https://img.shields.io/badge/changelog-keep-E05735?style=flat&colorA=222222" alt="Changelog"></a>
  <a href="https://github.com/stencil-hq/tern/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/stencil-hq/tern/ci.yml?branch=main&style=flat&colorA=222222" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/stencil-hq/tern?style=flat&colorA=222222&colorB=58A6FF" alt="License"></a>
  <a href="https://www.rust-lang.org"><img src="https://img.shields.io/badge/Rust-DEA584?style=flat&colorA=222222&logo=rust&logoColor=white" alt="Rust"></a>
  <a href="https://discord.gg/xKRYqhyHZ4"><img src="https://img.shields.io/badge/Discord-5865F2?style=flat&colorA=222222&logo=discord&logoColor=white" alt="Discord"></a>
</p>

<p align="center">
  Built by <a href="https://stencil.so">Stencil Labs</a>, the team behind <a href="https://omp.sh">omp</a>
</p>

A neoterminal for the Electron-weary. Tern is a multiplexing terminal on Stencil's own native UI stack — a retained DOM, a CSS engine, text shaping and a GPU renderer, all in Rust — with no web view or bundled Chromium behind the interface. Sessions outlive the window, follow you to every screen, and keep the apps you ⌘-Tab to beside your shell.

**7** platforms · **13** built-in blocks · **73** command lenses · **5** GPU backends · **4** SDKs · **43** languages.

## Install

**macOS · Linux**

```sh
curl -fsSL https://stencil.so/tern.sh | sh
```

**Windows** (PowerShell)

```powershell
irm https://stencil.so/tern.ps1 | iex
```

The installers ([`install.sh`](install.sh), [`install.ps1`](install.ps1)) check each download against the release's signed manifest, and Tern then keeps itself up to date. Installers and archives for every platform, phones included, are on [build.stencil.so/tern](https://build.stencil.so/tern); [Getting Started](https://docs.stencil.so/tern/guide/getting-started.html) covers installing and the first launch.

| Platform | Builds |
| --- | --- |
| macOS | Apple silicon and Intel |
| Windows | x86-64 and ARM64 |
| Linux | x86-64 and ARM64; Wayland and X11 |
| iPhone, iPad, Android | Apps that drive your computer's sessions |
| Browser | WebAssembly and WebGPU, served by `tern web serve` |

## Your shell, with the _workspace wired in_.

### 01 · Quit it. Reboot it. _You never lose work._

Panes run in a per-user session daemon, not in the window. Close the window, quit Tern or reboot, and every pane comes back in its directory over its saved screen and scrollback, with omp picking up mid-conversation. On macOS and Linux the daemon upgrades in place without ending a shell. `tern remote serve` does the same for a server, over QUIC.

### 02 · Desktop, phone, browser tab. _One session, exactly the same._

macOS, Windows and Linux windows, the iPhone, iPad and Android apps and a browser tab attach to the same session: type on one, the others follow. `tern remote setup user@host` installs Tern on a server over your own ssh, never with `sudo`. Connections run over QUIC, through Stencil's relay until a direct path answers, and hosts prove themselves with post-quantum keys.

### 03 · Diagrams, math, web pages. _Faster than a TUI draws text._

Mermaid, TeX math, diffs and live pages, without the web stack's baggage: programs describe their UI over the Tern Surface Protocol, locally or over ssh, and Tern lays it out, themes it and draws it natively. Outside Tern the same program prints plain text. With shell integration, 73 command lenses turn the output of `git`, `cargo`, `docker`, `kubectl`, `terraform plan` and the rest into tables, trees and badges, with the raw output one click away. Underneath is a kitty-compatible core: `TERM=xterm-kitty`, the kitty keyboard and graphics protocols, and tmux control mode.

### 04 · Open anything. _Never leave the terminal._

Markdown edits like a document, with Mermaid, math, callouts and wikilinks. Code opens in an editor with language servers, Vim mode and git changes in the gutter. Images, PDFs, 3D models, media and archives preview beside the shell, and the Files pane follows the focused block on local and remote hosts alike.

### 05 · Every app you ⌘-Tab to, _a block beside your shell._

A git client, a browser, Jupyter notebooks, a SQLite and data-file browser, a kanban board over your `TODO.md`, an infinite canvas, a task manager and screen sharing. Agent chats too: omp drawn natively, and Claude Code, Codex, Copilot, Antigravity or any ACP agent in Tern's own chat. Each block is native, a ⌘K away, and splits, tabs, floats and parks like any pane.

### 06 · If you can click it, _you can script it._

`tern split`, `tern run` and `tern capture` drive the daemon, and every window follows live. Luau plugins add blocks, lenses, commands, key binds, styles and themes in a sandboxed VM, and the [SDK](#plugin-sdk) lets any program in a pane draw native UI from Rust, Python, Go or TypeScript.

### 07 · Terminal and UI benchmarks

In the [terminal engine benchmark](tools/tern/vt-bench.ts), with no window open, Tern had higher throughput than Ghostty on six of eight input streams and used less peak memory on all eight. Ghostty used less total CPU time on six.

![Terminal engine benchmark: Tern and Ghostty throughput, total CPU time, and peak memory across eight input streams](https://cdn.stencil.so/tern/benchmarks/terminal-engine-2026-12-20.png)

In the [UI benchmark](bench/perf/README.md#results), StencilKit used the least CPU time per frame in all five workloads on both Linux and macOS, with vsync off.

![CPU time per frame for StencilKit, Electron, GPUI, and Rune across five workloads on Linux and macOS](https://cdn.stencil.so/tern/benchmarks/cpu-per-frame-2026-12-19.png)

### 08 · Five layouts, every omp theme. _Your prompt, drawn natively._

Rail, Float, Tiles, Studio or Dock: pick the layout that fits how you work. Tern wears your omp theme, imports Ghostty, Alacritty and terminalcolors.com schemes, and draws your powerlevel10k prompt as a native bar that never wraps on resize. The interface speaks 43 languages, switched without a restart.

Every feature, with a pointer to its code, is in [FEATURES.md](FEATURES.md); release notes are in the [changelog](app/tern/CHANGELOG.md).

## Plugin SDK

[`sdk/`](sdk) holds Tern's SDK: libraries that let a program in a pane draw native UI over the Tern Surface Protocol, for Rust (`tern-sdk` on crates.io), Python (`tern-sdk` on PyPI), Go (`github.com/stencil-hq/tern/sdk/go/tern`) and TypeScript, plus example Luau plugins in [`sdk/plugins/examples`](sdk/plugins/examples), which type-check against the plugin API's types (`app/tern-plugins/types/tern.d.luau`). Plugins install straight from this repository:

```sh
tern plugin install github.com/stencil-hq/tern/sdk/plugins/examples/jsonx
```

## Documentation

The user guide and the plugin SDK book are published at [docs.stencil.so/tern](https://docs.stencil.so/tern/) and built into Tern itself. The source is [`docs/src`](docs/src). To read it locally with live reload (needs [mdBook](https://rust-lang.github.io/mdBook/)):

```sh
just tern-sdk-docs
```

`just tern-sdk-site` builds the published site into `target/tern-sdk-site`.

## Building from source

You need [rustup](https://rustup.rs) and [just](https://github.com/casey/just). The pinned nightly toolchain in `rust-toolchain.toml` installs itself on the first build.

```sh
just tern     # build and run Tern (release) with one tab in the current directory
```

Test fixtures, reference images and the docs' figures aren't stored in Git: `just assets` (Python 3.11 or later) fetches them from cdn.stencil.so, and the recipes that need them (tests, clippy, scenario shots, the docs) run it first. `just` alone lists every recipe. Some you will want:

```sh
just tern ~/src            # open Tern with one tab in ~/src
just tern-install          # macOS: build, sign and install /Applications/Tern.app
just check                 # typecheck the workspace
just test                  # every Rust test (cargo-nextest) and doctest
just lint                  # rustfmt check and clippy
just tern-shots            # render Tern's headless scenarios to target/shots/tern/
```

Mobile builds: `just tern-ios`, `just tern-android`; the browser client: `just tern-web`. Linux builds need the Vulkan, Wayland and xkbcommon libraries; `tools/linux/Dockerfile` lists a full environment and `just linux-verify` builds and checks Tern in it.

## Repository layout

```
lib/       the native stack Tern runs on: reusable crates that never depend on app/
app/       Tern's own crates: the app, its CLI, web and tray clients, plugins, agents
sdk/       the Tern SDK: Surface Protocol libraries and example plugins
docs/      Tern's user guide and plugin SDK book (mdBook)
bench/     benchmarks: perf (StencilKit vs Electron, GPUI, Rune), friend (agent tokens); a Cargo workspace of their own
tools/     build, packaging, release and test-oracle scripts
vendor/    patched third-party crates
```

Main crates:

| Crate | Path | What it is |
| --- | --- | --- |
| `tern` | `app/tern` | Tern: windows, the session daemon, blocks, settings, the `tern` CLI |
| `stencil-term` | `lib/term` | The terminal core: PTY, VT parsing into a kitty-compatible screen model |
| `stencil-termview` | `lib/termview` | Terminal grids drawn as retained UI |
| `tern-surface` | `app/tern-surface` | The Tern Surface Protocol, rendered natively |
| `tern-plugins` | `app/tern-plugins` | Luau plugins: packages, VMs and the `tern` API |
| `stencil-ui` | `lib/ui` | Retained UI toolkit: document tree, CSS cascade, layout, paint, events, animation |
| `stencil-layout`, `stencil-css`, `stencil-text` | `lib/layout`, `lib/css`, `lib/text` | Box layout (block, flex, grid); CSS; font matching, shaping and line breaking |
| `stencil-gfx` | `lib/gfx` | GPU renderer and compositor on Metal, Direct3D 11, Vulkan, OpenGL and WebGPU |
| `stencil-window`, `stencil-platform` | `lib/window`, `lib/platform` | App runtime and window hosts for every platform |
| `stencil-harness` | `lib/harness` | Headless sessions, scenario scripts and the control protocol behind `tern shot` / `serve` / `ctl` |
| `stencil-kit`, `stencil-theme-geist` | `lib/kit`, `lib/theme-geist` | Widgets and motion; the Geist Glass theme |
| `stencil-git`, `stencil-vcs` | `lib/git`, `lib/vcs` | The git client behind git blocks; in-process gitoxide reads |
| `stencil-textbuf`, `stencil-code`, `stencil-editor` | `lib/textbuf`, `lib/code`, `lib/editor` | Rope text buffer; the code view; file views |

## Contributing

- Read [AGENTS.md](AGENTS.md): conventions (hard tabs, `thiserror`, `parking_lot`, `flume`, `jiff`, threads through `stencil-thread`, logging through `tracing`), the test and scenario workflow, and how to inspect the running app.
- Before sending a change, run `just ci` (formatting, clippy for macOS and Windows, tests); for UI changes, render the affected scenarios with `just tern-shots`.
- User-visible changes get an entry under `## Unreleased` in [`app/tern/CHANGELOG.md`](app/tern/CHANGELOG.md), written for people using Tern.
- Report bugs and send pull requests at [github.com/stencil-hq/tern](https://github.com/stencil-hq/tern).

## License

Tern is released under the [MIT License](LICENSE). The software, fonts, icons, grammars and ported code of others that Tern includes keep their own licenses, noted beside them. [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt) gathers all their notices and license texts, with the Rust crates Tern builds from and what the Windows and Android packages carry; every package ships it beside `LICENSE`. Maintain it when dependencies or notices change.
