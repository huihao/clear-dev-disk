# Clear Dev Disk

[English](README.md) | **简体中文**

跨平台（Windows / macOS / Linux）的开发者磁盘清理工具：用 Rust 编写，快速扫描本地缓存、本地依赖与临时文件，列出它们占用的空间，确认后一键删除。

- 并行扫描，速度与 `du` 相当；
- 按规则识别通常可以重新生成的缓存、依赖、构建产物和临时文件；规则不能保证候选目录中没有重要数据，请逐项核对；
- 每项都标注风险等级，删除前有二次确认和多重校验；
- 图形界面基于 [egui](https://github.com/emilk/egui)，不需要额外安装运行时。

## 删除风险提示

清理提供两种方式：**移到回收站**（可从系统回收站恢复）和**直接删除**（永久删除，无法恢复）。直接删除不会进入回收站或废纸篓，本工具不提供撤销或恢复功能。使用前请备份重要数据，核对完整路径，并关闭使用相关目录的程序。「安全」等级仅表示规则判断，不保证可以无损删除或重新生成。

完整说明请阅读 [文件删除风险与免责声明](DISCLAIMER.md)。

## 快速开始

### 直接下载

到 [Releases](https://github.com/huihao/clear-dev-disk/releases) 下载对应平台的压缩包，解压后直接运行，无需安装 Rust：

| 平台 | 文件 |
| --- | --- |
| Windows x64 | `clear-dev-disk-vX.Y.Z-x86_64-pc-windows-msvc.zip` |
| macOS Apple Silicon | `clear-dev-disk-vX.Y.Z-aarch64-apple-darwin.tar.gz` |
| macOS Intel | `clear-dev-disk-vX.Y.Z-x86_64-apple-darwin.tar.gz` |
| Linux x64 | `clear-dev-disk-vX.Y.Z-x86_64-unknown-linux-gnu.tar.gz` |

macOS 首次打开若提示「无法验证开发者」，在 Finder 里右键 → 打开，或执行 `xattr -dr com.apple.quarantine clear-dev-disk`。

### 从源码构建

需要 Rust 1.95 或更新版本。使用 rustup 时，仓库会自动选择 Rust 1.95.0。Windows 使用默认的 MSVC 工具链构建前，需要安装 Visual Studio Build Tools 的「使用 C++ 的桌面开发」工作负载（含 Windows SDK）。

```bash
cargo run --release            # 打开图形界面
cargo run --release -- --scan  # 不开界面，只读扫描并打印结果
```

## 使用

1. 选择扫描范围：**主目录**（最快）、**整盘**（所有磁盘）或**自定义**（一个或多个目录）。
   Windows 的**整盘**包含挂载到文件夹的卷。也可以切换到**指定盘符**，在下拉列表里勾选一个或多个盘符。
   已知的全局缓存目录（`~/.cargo/registry`、`~/Library/Caches`、系统临时目录等）始终会被扫描。
2. 点击 **开始扫描**。左侧是分类汇总，中间是结果列表：名称、路径、分类、风险、文件数、占用空间。
3. 勾选要清理的项。可以按分类筛选、按路径过滤，也可以用 **全选安全项** / **全选当前列表**。
4. 点击 **清理所选…**，在弹出的对话框里核对清单，然后选择 **移到回收站**（可恢复）或 **直接删除**（永久删除）。
   如果选了「谨慎」级别的项目，直接删除前需要先勾选「我已确认这些内容可以删除」。
5. 清理完成后会显示释放的空间和失败项（失败原因通常是权限不足或文件被占用）。
   每次清理都会写入操作日志，点右上角 **操作日志** 可查看历史清理记录（时间、路径、方式、结果）。

## 它会找什么

| 分类 | 例子 | 风险 |
| --- | --- | --- |
| Rust | `target/`（旁边有 `Cargo.toml`）、`~/.cargo/registry`、`~/.cargo/git` | 安全 |
| Node.js | `node_modules/`、`~/.npm/_cacache`、pnpm / Yarn / Bun 缓存、`.next`、`.nuxt`、`.turbo`、`.parcel-cache` | 缓存安全；依赖谨慎 |
| Python | `__pycache__/`、`.pytest_cache/`、`.mypy_cache/`、`.ruff_cache/`、`*.egg-info`、pip / uv / Poetry 缓存 | 缓存安全；`.venv`、`venv`、`.tox` 谨慎 |
| JVM | `~/.gradle/caches`、`~/.m2/repository`、项目里的 `.gradle/` 与 `build/` | 谨慎 |
| Go | `~/go/pkg/mod`、Go 构建缓存 | 模块谨慎；构建缓存安全 |
| C/C++ 等原生 | `CMakeFiles/`、`cmake-build-*`、`build/`（内含 `CMakeCache.txt`）、ccache / sccache、`.zig-cache` | 缓存安全；构建目录谨慎 |
| .NET | `bin/`、`obj/`（旁边有 `*.csproj`） | 谨慎 |
| Xcode / Apple | DerivedData、模拟器缓存、设备符号文件 | 缓存安全；符号文件谨慎 |
| 移动端 | `Pods/`、`.dart_tool/`、`.cxx/`、`~/.pub-cache` | 缓存安全；依赖谨慎 |
| IDE / 编辑器 | VS Code、Cursor、JetBrains 缓存 | 安全 |
| 浏览器自动化 | Playwright、Puppeteer、Cypress、Selenium | 谨慎（需重新下载） |
| Docker | `~/.docker/buildx` | 安全 |
| AI / 模型 | HuggingFace、PyTorch、Whisper、Ollama 模型 | 谨慎（需重新下载） |
| AI 编程助手 | MCP 缓存（`~/.npm/_npx`、uv tool）、Codex / Claude Code / OpenCode 的缓存、日志与旧版本 | 缓存安全；运行时与旧版本谨慎 |
| 安装包 | `*.dmg`、`*.pkg`、`*.msi`、`*.deb`、`*.rpm`、`*.apk`、`*.ipa`、`*.iso`、`*.whl`、`*.nupkg`、`*.vsix`，以及名字带 setup / install 的 `*.exe` | 谨慎（属于用户数据，需自己确认） |
| 应用缓存 | `~/.cache/*`、`~/Library/Caches/*` 下的每个一级目录 | 谨慎 |
| 临时文件 | 系统临时目录里 24 小时以上没有改动的内容 | 谨慎 |

### 父子嵌套与连带勾选

父目录和它的子目录可能同时出现在结果里（例如已知缓存路径落在通用缓存根的子目录中：
`~/Library/Caches/Codex` 与 `~/Library/Caches/Codex/Default`）。这时：

- 子目录会**挂在父目录下面**显示（缩进 + `└` 前缀），父目录名称后标注「▾ N 项子目录」；
- **勾选父目录会连带勾选它的全部子孙**，取消勾选同理；表头全选与「全选当前列表」也遵循同一规则；
- 合计空间只算一次（父目录的体积已经包含子目录），删除时也只删父目录；
- 确认对话框会提示「其中 N 项已经包含在所选父目录里」以及「另有 N 项子目录没有勾选，但会一并删除」。

命令行输出同样带缩进，`--json` 里每个候选多了 `parent` 与 `depth` 两个字段。

完整规则在 [`src/rules.rs`](src/rules.rs)，按「已知路径 → 缓存根 / 临时根的子项 → 目录名规则」三类匹配。
容易误伤的通用名字（`target`、`build`、`bin`、`obj`、`dist`、`venv`）必须同时满足标记文件校验，例如
`target` 旁边必须有 `Cargo.toml`，`venv` 里必须有 `pyvenv.cfg`，否则宁可漏掉也不误删。

### 安装包

各类安装包 / 镜像文件（`*.dmg`、`*.pkg`、`*.msi`、`*.deb`、`*.rpm`、`*.apk`、`*.ipa`、`*.iso`、`*.whl`、
`*.nupkg`、`*.vsix` 等）会在整个扫描范围内被找出来，统一归到「安装包」分类，标为**谨慎**、默认不勾选——
它们是下载来的用户数据，装过一次后通常不会再用，但删不删只能由你决定。

刻意不收录的扩展名：

- `*.exe`：太宽，会误伤项目里编译出来的普通二进制；只匹配名字里带 `setup` / `install` 的安装程序。
- `*.snap`：与 Jest 快照文件撞名。
- `*.xpi` / `*.crx`：浏览器 profile 里的是**已安装**的扩展，删掉会破坏浏览器。

安装器缓存与收据（`%LOCALAPPDATA%\Package Cache`、`C:\Windows\Installer`、`/Library/Receipts`、
`/private/var/db/receipts`、`~/Library/Developer/DeveloperDiskImages`）不参与扫描：卸载、修复与调试还要用。

### AI 编程助手的会话历史

Claude Code、Codex、OpenCode、Kimi 等工具的会话历史（`~/.codex/sessions`、`~/.local/share/opencode/opencode.db`、
`~/.claude/projects`、`~/.kimi/sessions` 等）会被列出来统计体积，风险等级是**仅统计**：界面里灰显、复选框禁用，
「全选当前列表」不会选中它们，删除前的校验也会再拒一次。想清理请用工具自带的命令
（例如 `claude purge`、`ollama rm`、Codex 里的会话管理）。

### AI 编程助手的保护名单

Claude Code、Codex、Gemini CLI、OpenCode、Cursor 等工具把凭据、配置、记忆、扩展和会话历史与缓存放在同一个目录里
（例如 `~/.codex` 同时有 `auth.json`、`config.toml`、`sessions/` 和 `tmp/`）。因此这些家目录（`~/.claude`、`~/.codex`、
`~/.gemini`、`~/.cursor`、`~/.local/share/opencode` 等）之下，下列名字在任意层级都**不会**被列出、也不会被遍历：

- 凭据：`auth.json`、`.credentials.json`、`oauth_creds.json`、`credentials`、`token` …
- 配置与指令：`config.toml`、`settings.json`、`mcp.json`、`CLAUDE.md`、`AGENTS.md`、`GEMINI.md` …
- 记忆、扩展与技能：`memory`、`plugins`、`skills`、`extensions` …

也就是说 `~/.claude/plugins/foo/node_modules` 里的 `node_modules` 同样不会被删除。
完整名单见 `src/rules.rs` 的 `AGENT_PROTECTED_NAMES`；会话历史见 `AGENT_HISTORY_DIR_NAMES` 与
`AGENT_HISTORY_FILE_PATTERNS`。

### 风险等级

- **安全**：按规则判断为通常可重新生成的缓存，不保证目录中没有重要数据。默认可以用「全选安全项」一键选中，删除前仍需核对。
- **谨慎**：删除后需要重新下载 / 重新构建，或者可能有程序正在使用。默认不勾选，请逐项确认。
- **仅统计**：会话历史这类删除后无法恢复的内容。只显示占用空间，界面里灰显、不可勾选，删除校验也会拒绝。

## 安全设计

- **不跟随符号链接**，删除时也不会。
- 用「设备号 + inode」给目录去重：macOS 的 firmlink、绑定挂载造成的重复目录只算一次，遍历也不会陷入环。
- **不进入**已安装的软件、应用数据、版本管理器、IDE 扩展和容器存储（`/Applications`、`Program Files`、
  `~/Library/Application Support`、`~/.vscode/extensions`、`/var/lib/docker` 等）。这些地方常常有同名的
  `node_modules`，删掉会破坏软件本身。
- 删除前逐项校验：必须来自本次扫描结果；不能是符号链接、挂载点、Git 仓库内部、主目录或缓存根目录；
  还要重新走一遍规则表确认它确实是可清理的内容。
- 临时目录只列出 24 小时以上没有改动的内容，避免删掉正在使用的文件。
- 提供两种删除方式：**移到回收站**走系统原生实现（macOS 用 `NSFileManager`，Windows 用 `IFileOperation`，
  Linux 遵循 FreeDesktop 规范），可从回收站恢复；**直接删除**用 `std::fs::remove_dir_all`，
  遇到只读内容（Go 模块缓存等）会先放开权限再重试一次。
- 每次清理都会写入操作日志（JSON Lines），记录时间、路径、大小、删除方式与结果。

## 命令行

```
clear-dev-disk                 打开图形界面
clear-dev-disk --scan [选项]   只读扫描并打印结果（不会删除任何东西）

  --root <目录>    扫描指定目录，可重复传入；默认扫描主目录
  --all            扫描整盘
  --json           以 JSON 输出
  -h, --help       显示帮助
  -V, --version    显示版本
```

## 各平台说明

- **macOS**：整盘扫描时，「桌面」「文稿」等目录需要给终端或本程序授予「完全磁盘访问权限」，
  否则这些位置会被跳过（界面上会显示无权限访问的数量）。系统级缓存（如 `/Library/...`、`/var/cache/...`）需要 root 权限才能删除。
- **Windows**：程序以图形子系统运行，不会弹出控制台窗口。`--scan` 的输出在 PowerShell 里或重定向到文件时可见，在 `cmd.exe` 里看不到。
- **Linux**：界面渲染需要 Vulkan 或 OpenGL。系统级缓存需要 root 权限。

## 已知限制

- 「占用空间」在 Unix 上取磁盘块大小（`st_blocks`），Windows 上取文件长度；硬链接会被重复计算。
- 「谨慎」级别里可能包含某些工具自带的依赖（例如 `~/.opencode/node_modules`）。它们标为谨慎且默认不勾选，删除前请确认路径。
- 规则是静态表，新出现的工具需要手动补充。
- 扫描速度取决于文件系统的元数据读取速度，增加线程数不会更快。

## 开发

```bash
cargo test          # 单元测试 + 扫描 / 删除的集成测试
cargo clippy --all-targets
cargo fmt --check
```

目录结构：

```
src/rules.rs     清理规则表：分类、风险、已知路径、排除路径
src/scanner.rs   并行扫描引擎
src/delete.rs    带校验的删除（移到回收站 / 直接删除）
src/log.rs       操作日志：历史清理记录
src/gui.rs       图形界面
src/cli.rs       命令行入口与无界面扫描
src/fsutil.rs    跨平台的小工具（文件标识、占用空间、路径展示）
src/debug.rs     自动化测试钩子（默认不生效）
```

自动化测试钩子只在设置了环境变量时生效，用于无人值守的界面冒烟测试：
`CLEAR_DEV_DISK_AUTOMATION`（`scan` / `scan-safe` / `scan-confirm` / `scan-delete`）、
`CLEAR_DEV_DISK_AUTOMATION_ROOT`（只扫描这个目录，`scan-delete` 必须配合它使用）、
`CLEAR_DEV_DISK_SCREENSHOT_DIR`（界面状态变化时把窗口截图存成 BMP）。

「移到回收站」的集成测试（`tests/trash.rs`）仅在 Linux 上运行：它把 `XDG_DATA_HOME` 重定向到临时目录，
验证文件确实进入 FreeDesktop 回收站而不是被直接删除。

GitHub Actions 会在 Linux、macOS、Windows 上运行测试；推送 `v*` 标签会构建四个平台的发布包并上传到 [Releases](https://github.com/huihao/clear-dev-disk/releases)。

## 许可证

本项目采用 [MIT License](LICENSE)，允许使用、修改和商业分发，分发时需保留版权声明及许可声明。软件按「原样」提供，不附带担保；文件删除的具体风险见 [免责声明](DISCLAIMER.md)。
