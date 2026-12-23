# Clear Dev Disk

**English** | [简体中文](README.zh-CN.md)

A cross-platform developer disk cleanup tool for Windows, macOS, and Linux, written in Rust. Scan local caches, dependencies, and temporary files, review their disk usage, and delete selected items after confirmation.

- Parallel scanning with performance comparable to `du`.
- Rules identify caches, dependencies, build artifacts, and temporary files that can usually be regenerated. Candidate directories may still contain important data; review each item.
- Risk labels, confirmation dialogs, and multiple checks before deletion.
- A GUI built with [egui](https://github.com/emilk/egui), with no additional runtime to install.

## Deletion warning

Cleaning offers two modes: **Move to Trash** (recoverable from the system Trash/Recycle Bin) and **Delete permanently** (irreversible). Permanent deletion does not go to the Recycle Bin or Trash, and this tool provides no undo or recovery feature. Back up important data, check the full paths, and close programs using the selected directories before deleting. A “Safe” label is a rule-based assessment, not a guarantee that deletion is harmless or that the contents can be regenerated.

See the [file deletion disclaimer (Chinese)](DISCLAIMER.md) for details.

## Quick start

### Download a build

Grab the archive for your platform from [Releases](https://github.com/huihao/clear-dev-disk/releases) and run the binary directly — no Rust toolchain needed:

| Platform | File |
| --- | --- |
| Windows x64 | `clear-dev-disk-vX.Y.Z-x86_64-pc-windows-msvc.zip` |
| macOS Apple Silicon | `clear-dev-disk-vX.Y.Z-aarch64-apple-darwin.tar.gz` |
| macOS Intel | `clear-dev-disk-vX.Y.Z-x86_64-apple-darwin.tar.gz` |
| Linux x64 | `clear-dev-disk-vX.Y.Z-x86_64-unknown-linux-gnu.tar.gz` |

On macOS, if Gatekeeper blocks the first launch, right-click → Open in Finder, or run `xattr -dr com.apple.quarantine clear-dev-disk`.

### Build from source

Requires Rust 1.95 or later. With rustup, the repository selects Rust 1.95.0 automatically. Windows source builds using the default MSVC toolchain also require the Desktop development with C++ workload in Visual Studio Build Tools, including the Windows SDK.

```bash
cargo run --release           # Open the GUI
cargo run --release -- --scan # Read-only scan and print results without the GUI
```

## Usage

The GUI currently uses Chinese labels; the corresponding labels are included below.

1. Choose a scan scope: **Home directory (主目录)**, **All disks (整盘)**, or **Custom (自定义)** for one or more directories.
   On Windows, **All disks** includes volumes mounted in folders. Choose **Specific drives (指定盘符)** to select one or more drive letters from the dropdown.
   Known global cache locations, such as `~/.cargo/registry`, `~/Library/Caches`, and system temporary directories, are always scanned as well.
2. Click **Start scan (开始扫描)**. The left panel shows category totals; the results list shows names, paths, categories, risk levels, file counts, and disk usage.
3. Select items to clean. Filter by category or path, or use **Select all safe items (全选安全项)** / **Select all listed items (全选当前列表)**.
4. Click **Clean selected… (清理所选…)**, review the list, then choose **Move to Trash (移到回收站)** (recoverable) or **Delete permanently (直接删除)**.
   If any selected item is labeled “Caution,” check **I have confirmed these contents can be deleted (我已确认这些内容可以删除)** before deleting permanently.
5. After cleaning, the tool reports space freed and failed items, typically caused by insufficient permissions or files in use.
   Every operation is appended to the log; click **Operation log (操作日志)** in the top-right corner to review past deletions.

## What it finds

| Category | Examples | Risk |
| --- | --- | --- |
| Rust | `target/` next to `Cargo.toml`, `~/.cargo/registry`, `~/.cargo/git` | Safe |
| Node.js | `node_modules/`, `~/.npm/_cacache`, pnpm / Yarn / Bun caches, `.next`, `.nuxt`, `.turbo`, `.parcel-cache` | Safe for caches; caution for dependencies |
| Python | `__pycache__/`, `.pytest_cache/`, `.mypy_cache/`, `.ruff_cache/`, `*.egg-info`, pip / uv / Poetry caches | Safe for caches; caution for `.venv`, `venv`, `.tox` |
| JVM | `~/.gradle/caches`, `~/.m2/repository`, project `.gradle/` and `build/` | Caution |
| Go | `~/go/pkg/mod`, Go build cache | Caution for modules; safe for build cache |
| C/C++ and other native tools | `CMakeFiles/`, `cmake-build-*`, `build/` containing `CMakeCache.txt`, ccache / sccache, `.zig-cache` | Safe for caches; caution for build directories |
| .NET | `bin/`, `obj/` next to `*.csproj` | Caution |
| Xcode / Apple | DerivedData, simulator caches, device symbols | Safe for caches; caution for symbols |
| Mobile | `Pods/`, `.dart_tool/`, `.cxx/`, `~/.pub-cache` | Safe for caches; caution for dependencies |
| IDEs / editors | VS Code, Cursor, JetBrains caches | Safe |
| Browser automation | Playwright, Puppeteer, Cypress, Selenium | Caution; requires downloading again |
| Docker | `~/.docker/buildx` | Safe |
| AI / models | HuggingFace, PyTorch, Whisper, Ollama models | Caution; requires downloading again |
| AI coding agents | MCP caches (`~/.npm/_npx`, uv tools), caches, logs and old versions of Codex / Claude Code / OpenCode | Safe for caches; caution for runtimes and old versions |
| Installers | `*.dmg`, `*.pkg`, `*.msi`, `*.deb`, `*.rpm`, `*.apk`, `*.ipa`, `*.iso`, `*.whl`, `*.nupkg`, `*.vsix`, plus `*.exe` whose name contains setup / install | Caution; user data, review before deleting |
| Application caches | Each immediate subdirectory of `~/.cache/*` and `~/Library/Caches/*` | Caution |
| Temporary files | Contents in system temporary directories not modified for at least 24 hours | Caution |

### Nested candidates and cascading selection

A directory and its child can both show up as candidates (for example a known cache path inside a cache-root child:
`~/Library/Caches/Codex` and `~/Library/Caches/Codex/Default`). In that case:

- the child is **nested under its parent** (indented, with a `└` prefix) and the parent shows “▾ N 项子目录”;
- **checking a parent also checks all of its descendants**, and unchecking does the same; the header checkbox and
  “select all visible” follow the same rule;
- sizes are counted once (the parent already includes its children) and only the parent is deleted;
- the confirmation dialog reports how many selected items are already covered by a selected parent, and how many
  unselected children will be deleted along with it.

The CLI output is indented the same way, and `--json` adds `parent` and `depth` to every candidate.

The full rules are in [`src/rules.rs`](src/rules.rs). Matching uses known paths, children of cache / temporary roots, and directory-name rules.
Common names that could match unrelated content (`target`, `build`, `bin`, `obj`, `dist`, `venv`) also require marker-file checks.
For example, `target` must have a neighboring `Cargo.toml`, and `venv` must contain `pyvenv.cfg`; otherwise the candidate is skipped.

### Installer packages

Installer and image files (`*.dmg`, `*.pkg`, `*.msi`, `*.deb`, `*.rpm`, `*.apk`, `*.ipa`, `*.iso`, `*.whl`, `*.nupkg`,
`*.vsix`, …) are found anywhere in the scan scope under the “Installers” category. They are always **Caution** and unselected
by default: they are user data that is usually only needed once, so only you can decide whether to delete them.

Extensions that are deliberately left out:

- `*.exe`: too broad — it would flag ordinary compiled binaries. Only executables whose name contains `setup` / `install` match.
- `*.snap`: collides with Jest snapshot files.
- `*.xpi` / `*.crx`: inside a browser profile these are **installed** extensions; deleting them breaks the browser.

Installer caches and receipts (`%LOCALAPPDATA%\Package Cache`, `C:\Windows\Installer`, `/Library/Receipts`,
`/private/var/db/receipts`, `~/Library/Developer/DeveloperDiskImages`) are never scanned: uninstall, repair and debugging need them.

### Session history of AI coding agents

Session history of Claude Code, Codex, OpenCode, Kimi and friends (`~/.codex/sessions`, `~/.local/share/opencode/opencode.db`,
`~/.claude/projects`, `~/.kimi/sessions`, …) is listed with its size under the **Review** risk: greyed out, checkbox disabled,
never picked up by “select all visible”, and refused again by the delete validation. Clean it with the tool's own command
(`claude purge`, Codex session management, and so on).

### Protected names inside AI coding agent folders

Claude Code, Codex, Gemini CLI, OpenCode and Cursor keep credentials, settings, memory, extensions and session history in the same
folders as their caches (`~/.codex` holds `auth.json`, `config.toml`, `sessions/` and `tmp/` side by side). Inside those home folders
(`~/.claude`, `~/.codex`, `~/.gemini`, `~/.cursor`, `~/.local/share/opencode`, …) the following names are **never** listed as candidates
and are never traversed, at any depth:

- Credentials: `auth.json`, `.credentials.json`, `oauth_creds.json`, `credentials`, `token` …
- Settings and instructions: `config.toml`, `settings.json`, `mcp.json`, `CLAUDE.md`, `AGENTS.md`, `GEMINI.md` …
- Memory, extensions and skills: `memory`, `plugins`, `skills`, `extensions` …

So `node_modules` inside `~/.claude/plugins/foo/` is not deleted either. The full list is `AGENT_PROTECTED_NAMES` in
`src/rules.rs`; session history lives in `AGENT_HISTORY_DIR_NAMES` and `AGENT_HISTORY_FILE_PATTERNS`.

### Risk levels

- **Safe (安全)**: Rules identify a cache that can usually be regenerated. This does not guarantee that it contains no important data. “Select all safe items” selects these entries, but you should still review them before deleting.
- **Caution (谨慎)**: May require downloading or rebuilding, or may be in use by a program. Unselected by default; review each item.
- **Review (仅统计)**: Session history and anything else that cannot be restored. Shown with its size, greyed out, never selectable, and rejected by the delete validation.

## Safety measures

- **Symbolic links are not followed**, including during deletion.
- Directories are deduplicated using device and inode identifiers, avoiding duplicate traversal and cycles from macOS firmlinks and bind mounts.
- Installed software, application data, version managers, IDE extensions, and container storage are **excluded** from traversal, including `/Applications`, `Program Files`, `~/Library/Application Support`, `~/.vscode/extensions`, and `/var/lib/docker`. These locations may contain dependencies such as `node_modules` that are essential to installed applications.
- Each item is validated before deletion: it must come from the current scan and must not be a symbolic link, mount point, path inside `.git`, home directory, or protected cache root. Cleanup rules are checked again.
- Temporary-directory entries must not have been modified for at least 24 hours to reduce the risk of removing files in use.
- Deletion uses `std::fs::remove_dir_all`. For read-only contents, such as Go module caches, the tool makes them writable and retries once.

## Command line

```text
clear-dev-disk                  Open the GUI
clear-dev-disk --scan [options] Read-only scan and print results (no deletion)

  --root <directory> Scan a directory; repeatable; defaults to the home directory
  --all              Scan all disks
  --json             Output JSON
  -h, --help         Show help
  -V, --version      Show version
```

## Platform notes

- **macOS**: Scanning locations such as Desktop and Documents may require granting Full Disk Access to the terminal or app. Inaccessible locations are skipped, and the GUI reports their count. Deleting system caches such as `/Library/...` and `/var/cache/...` requires root privileges.
- **Windows**: The app runs as a GUI application without a console window. `--scan` output is visible in PowerShell or when redirected to a file, but not in `cmd.exe`.
- **Linux**: GUI rendering requires Vulkan or OpenGL. Deleting system caches requires root privileges.

## Known limitations

- Disk usage uses allocated disk blocks (`st_blocks`) on Unix and file lengths on Windows. Hard links may be counted more than once.
- “Caution” entries may include dependencies bundled with tools, such as `~/.opencode/node_modules`. They are unselected by default; check their paths before deleting.
- Rules are a static table and must be updated manually to support new tools.
- Scan speed depends on filesystem metadata access; adding threads does not necessarily improve performance.

## Development

```bash
cargo test          # Unit tests and scan / deletion integration tests
cargo clippy --all-targets
cargo fmt --check
```

Source layout:

```text
src/rules.rs     Cleanup rules: categories, risks, known paths, exclusions
src/scanner.rs   Parallel scanning engine
src/delete.rs    Deletion with validation (move to Trash / delete permanently)
src/log.rs       Operation log: history of past cleanups
src/gui.rs       Graphical interface
src/cli.rs       CLI entry point and headless scanning
src/fsutil.rs    Cross-platform file identifiers, disk usage, path display
src/debug.rs     Automation test hooks (inactive by default)
```

Automation hooks are enabled only through environment variables and support unattended GUI smoke tests:

- `CLEAR_DEV_DISK_AUTOMATION`: `scan` / `scan-safe` / `scan-confirm` / `scan-delete`.
- `CLEAR_DEV_DISK_AUTOMATION_ROOT`: restricts automation scanning to this directory; required for `scan-delete`.
- `CLEAR_DEV_DISK_SCREENSHOT_DIR`: saves window screenshots as BMP files when the GUI state changes.

The “move to Trash” integration test (`tests/trash.rs`) runs on Linux only: it redirects `XDG_DATA_HOME` to a temporary directory to verify files actually enter the FreeDesktop trash instead of being deleted permanently.

GitHub Actions runs tests on Linux, macOS, and Windows. Pushing a `v*` tag builds the release archives for all four targets and publishes them to [Releases](https://github.com/huihao/clear-dev-disk/releases).

## License

Licensed under the [MIT License](LICENSE). Use, modification, and commercial distribution are permitted, provided the copyright and permission notices are retained. The software is provided “AS IS,” without warranty. See the [disclaimer (Chinese)](DISCLAIMER.md) for file deletion risks.
