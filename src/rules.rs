//! 清理规则表：定义「哪些目录 / 文件属于可清理的缓存、依赖与临时文件」。
//!
//! 规则分三类，扫描时按顺序匹配：
//!
//! 1. **已知路径**（[`KNOWN_COMMON`] 等）：各工具链固定的全局缓存位置，精确到目录；
//! 2. **缓存根 / 临时根的子项**：如 `~/.cache/*`、`~/Library/Caches/*`、系统临时目录下的每一项；
//! 3. **目录名规则**（[`DIR_RULES`]）：项目里的 `node_modules`、`target`、`__pycache__` 等，
//!    容易误伤的通用名字（`target`、`build`、`bin`、`dist`…）必须同时满足「标记文件」校验。
//!
//! 风险等级只有两档：
//!
//! * [`Risk::Safe`]：纯缓存，删掉后工具会自动重新生成；
//! * [`Risk::Caution`]：依赖、构建产物、虚拟环境、临时文件等，删掉后需要重新下载 / 重新构建，
//!   或者可能有程序正在使用。界面里默认不勾选。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::fsutil::{self, FileId};

/// 临时目录里只列出至少这么久没有改动过的内容，避免删掉正在使用的文件。
pub const TEMP_MIN_AGE: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Category {
    Rust,
    Node,
    Python,
    Java,
    Go,
    Native,
    DotNet,
    Apple,
    Mobile,
    Ide,
    Browser,
    Docker,
    Ai,
    AppCache,
    Temp,
    Logs,
    Build,
    Other,
}

impl Category {
    pub const ALL: [Category; 18] = [
        Category::Rust,
        Category::Node,
        Category::Python,
        Category::Java,
        Category::Go,
        Category::Native,
        Category::DotNet,
        Category::Apple,
        Category::Mobile,
        Category::Ide,
        Category::Browser,
        Category::Docker,
        Category::Ai,
        Category::AppCache,
        Category::Temp,
        Category::Logs,
        Category::Build,
        Category::Other,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Category::Rust => "Rust",
            Category::Node => "Node.js",
            Category::Python => "Python",
            Category::Java => "JVM",
            Category::Go => "Go",
            Category::Native => "C/C++ 等原生",
            Category::DotNet => ".NET",
            Category::Apple => "Xcode / Apple",
            Category::Mobile => "移动端",
            Category::Ide => "IDE / 编辑器",
            Category::Browser => "浏览器自动化",
            Category::Docker => "Docker",
            Category::Ai => "AI / 模型",
            Category::AppCache => "应用缓存",
            Category::Temp => "临时文件",
            Category::Logs => "日志",
            Category::Build => "其他构建产物",
            Category::Other => "其他",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Risk {
    /// 纯缓存，删掉后自动重新生成。
    Safe,
    /// 需要重新下载 / 构建，或可能有程序正在使用。
    Caution,
}

impl Risk {
    pub fn name(self) -> &'static str {
        match self {
            Risk::Safe => "安全",
            Risk::Caution => "谨慎",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Risk::Safe => "缓存文件，删除后会自动重新生成",
            Risk::Caution => "删除后需要重新下载 / 构建，或可能有程序正在使用",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rule {
    pub category: Category,
    pub risk: Risk,
    pub desc: &'static str,
}

const fn rule(category: Category, risk: Risk, desc: &'static str) -> Rule {
    Rule {
        category,
        risk,
        desc,
    }
}

// ---------------------------------------------------------------------------
// 目录名规则
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct DirRule {
    /// 目录名。`*` 开头表示按后缀匹配，`*` 结尾表示按前缀匹配。
    pub name: &'static str,
    pub rule: Rule,
    /// 父目录里必须存在的标记（任意一个）。`*` 开头表示按后缀匹配。
    pub parent_markers: &'static [&'static str],
    /// 目录自身内部必须存在的标记（任意一个）。
    pub self_markers: &'static [&'static str],
}

const fn d(name: &'static str, category: Category, risk: Risk, desc: &'static str) -> DirRule {
    DirRule {
        name,
        rule: rule(category, risk, desc),
        parent_markers: &[],
        self_markers: &[],
    }
}

const fn dm(
    name: &'static str,
    category: Category,
    risk: Risk,
    desc: &'static str,
    parent_markers: &'static [&'static str],
) -> DirRule {
    DirRule {
        name,
        rule: rule(category, risk, desc),
        parent_markers,
        self_markers: &[],
    }
}

const fn ds(
    name: &'static str,
    category: Category,
    risk: Risk,
    desc: &'static str,
    self_markers: &'static [&'static str],
) -> DirRule {
    DirRule {
        name,
        rule: rule(category, risk, desc),
        parent_markers: &[],
        self_markers,
    }
}

const fn dms(
    name: &'static str,
    category: Category,
    risk: Risk,
    desc: &'static str,
    parent_markers: &'static [&'static str],
    self_markers: &'static [&'static str],
) -> DirRule {
    DirRule {
        name,
        rule: rule(category, risk, desc),
        parent_markers,
        self_markers,
    }
}

const DOTNET_PROJ: &[&str] = &["*.csproj", "*.fsproj", "*.vbproj"];

/// 目录名规则。通用名字（`target`、`build`、`bin`、`obj`、`dist`、`venv`…）
/// 一律要求父目录或自身带标记文件，否则宁可漏掉也不误删。
pub const DIR_RULES: &[DirRule] = &[
    // Rust / JVM
    dm(
        "target",
        Category::Rust,
        Risk::Safe,
        "Rust 编译产物（cargo build 可重建）",
        &["Cargo.toml"],
    ),
    dm(
        "target",
        Category::Java,
        Risk::Caution,
        "Maven 构建产物（mvn package 可重建）",
        &["pom.xml"],
    ),
    // Node.js
    d(
        "node_modules",
        Category::Node,
        Risk::Caution,
        "Node.js 依赖（需 npm / pnpm install 重新下载）",
    ),
    d(
        "bower_components",
        Category::Node,
        Risk::Caution,
        "Bower 依赖（需重新下载）",
    ),
    d(".next", Category::Node, Risk::Safe, "Next.js 构建缓存"),
    d(".nuxt", Category::Node, Risk::Safe, "Nuxt 构建缓存"),
    d(
        ".svelte-kit",
        Category::Node,
        Risk::Safe,
        "SvelteKit 构建缓存",
    ),
    d(".turbo", Category::Node, Risk::Safe, "Turborepo 缓存"),
    d(".parcel-cache", Category::Node, Risk::Safe, "Parcel 缓存"),
    d(".angular", Category::Node, Risk::Safe, "Angular 构建缓存"),
    d(".expo", Category::Mobile, Risk::Safe, "Expo 缓存"),
    d(".metro", Category::Node, Risk::Safe, "Metro 缓存"),
    d(".vite", Category::Node, Risk::Safe, "Vite 依赖缓存"),
    d(".nyc_output", Category::Node, Risk::Safe, "nyc 覆盖率缓存"),
    d(".sass-cache", Category::Node, Risk::Safe, "Sass 缓存"),
    d(".pnpm-store", Category::Node, Risk::Safe, "pnpm 包仓库"),
    ds(".yarn", Category::Node, Risk::Safe, "Yarn 缓存", &["cache"]),
    d(
        ".output",
        Category::Build,
        Risk::Caution,
        "Nuxt 构建产物（需重新构建）",
    ),
    dm(
        "dist",
        Category::Build,
        Risk::Caution,
        "前端构建产物（npm run build 可重建）",
        &["package.json"],
    ),
    dm(
        "dist",
        Category::Python,
        Risk::Caution,
        "Python 打包产物（可重新构建）",
        &["setup.py", "pyproject.toml"],
    ),
    // Python
    d(
        "__pycache__",
        Category::Python,
        Risk::Safe,
        "Python 字节码缓存",
    ),
    d(".pytest_cache", Category::Python, Risk::Safe, "pytest 缓存"),
    d(".mypy_cache", Category::Python, Risk::Safe, "mypy 缓存"),
    d(".ruff_cache", Category::Python, Risk::Safe, "Ruff 缓存"),
    d(".pytype", Category::Python, Risk::Safe, "pytype 缓存"),
    d(".pyre", Category::Python, Risk::Safe, "Pyre 缓存"),
    d(
        ".hypothesis",
        Category::Python,
        Risk::Safe,
        "Hypothesis 示例数据库",
    ),
    d(
        ".ipynb_checkpoints",
        Category::Python,
        Risk::Safe,
        "Jupyter 自动保存的副本",
    ),
    d(".eggs", Category::Python, Risk::Safe, "Python 临时 egg"),
    d(
        "*.egg-info",
        Category::Python,
        Risk::Safe,
        "Python 包元数据（可重建）",
    ),
    d(
        ".tox",
        Category::Python,
        Risk::Caution,
        "tox 虚拟环境（需重新创建）",
    ),
    d(
        ".nox",
        Category::Python,
        Risk::Caution,
        "nox 虚拟环境（需重新创建）",
    ),
    d(
        "__pypackages__",
        Category::Python,
        Risk::Caution,
        "PDM 本地包目录（需重新安装）",
    ),
    ds(
        ".venv",
        Category::Python,
        Risk::Caution,
        "Python 虚拟环境（需重新创建）",
        &["pyvenv.cfg"],
    ),
    ds(
        "venv",
        Category::Python,
        Risk::Caution,
        "Python 虚拟环境（需重新创建）",
        &["pyvenv.cfg"],
    ),
    // JVM
    d(
        ".gradle",
        Category::Java,
        Risk::Caution,
        "项目级 Gradle 缓存",
    ),
    dm(
        "build",
        Category::Java,
        Risk::Caution,
        "Gradle 构建产物（需重新构建）",
        &[
            "build.gradle",
            "build.gradle.kts",
            "settings.gradle",
            "settings.gradle.kts",
        ],
    ),
    dm(
        "build",
        Category::Java,
        Risk::Caution,
        "Ant 构建产物（需重新构建）",
        &["build.xml"],
    ),
    // C/C++ 等原生
    d("CMakeFiles", Category::Native, Risk::Safe, "CMake 中间文件"),
    d(
        "cmake-build-*",
        Category::Native,
        Risk::Safe,
        "CLion / CMake 构建目录",
    ),
    d(".ccls-cache", Category::Native, Risk::Safe, "ccls 索引缓存"),
    d(".clangd", Category::Native, Risk::Safe, "clangd 索引缓存"),
    d(".zig-cache", Category::Native, Risk::Safe, "Zig 构建缓存"),
    d("zig-out", Category::Native, Risk::Safe, "Zig 构建产物"),
    d(".build", Category::Native, Risk::Safe, "SwiftPM 构建产物"),
    dms(
        "build",
        Category::Native,
        Risk::Caution,
        "CMake 构建目录（需重新构建）",
        &["CMakeLists.txt"],
        &["CMakeCache.txt"],
    ),
    dms(
        "build",
        Category::Native,
        Risk::Caution,
        "Meson 构建目录（需重新构建）",
        &["meson.build"],
        &["meson-private", "meson-info", "meson-logs"],
    ),
    d(".swiftpm", Category::Native, Risk::Caution, "SwiftPM 缓存"),
    d(
        ".stack-work",
        Category::Native,
        Risk::Caution,
        "Haskell Stack 构建产物（需重新构建）",
    ),
    d(
        "dist-newstyle",
        Category::Native,
        Risk::Caution,
        "Haskell Cabal 构建产物（需重新构建）",
    ),
    // .NET
    dm(
        "bin",
        Category::DotNet,
        Risk::Caution,
        ".NET 构建产物（需重新构建）",
        DOTNET_PROJ,
    ),
    dm(
        "obj",
        Category::DotNet,
        Risk::Caution,
        ".NET 中间产物（需重新构建）",
        DOTNET_PROJ,
    ),
    // Apple / 移动端
    dm(
        "Pods",
        Category::Mobile,
        Risk::Caution,
        "CocoaPods 依赖（需 pod install 重新下载）",
        &["Podfile", "Podfile.lock", "*.xcodeproj", "*.xcworkspace"],
    ),
    d(".dart_tool", Category::Mobile, Risk::Safe, "Dart 工具缓存"),
    d(".cxx", Category::Mobile, Risk::Safe, "Android NDK 构建缓存"),
    // IDE
    d(
        ".vs",
        Category::Ide,
        Risk::Caution,
        "Visual Studio 本地缓存",
    ),
    d(".metals", Category::Ide, Risk::Safe, "Metals (Scala) 缓存"),
    d(".bloop", Category::Ide, Risk::Safe, "Bloop 缓存"),
    // 其他
    d(".cache", Category::Other, Risk::Caution, "通用缓存目录"),
    d(
        ".terraform",
        Category::Other,
        Risk::Caution,
        "Terraform 插件与模块缓存（需重新下载）",
    ),
    d(
        ".terragrunt-cache",
        Category::Other,
        Risk::Caution,
        "Terragrunt 缓存",
    ),
    d(
        "_build",
        Category::Other,
        Risk::Caution,
        "Elixir 构建产物（需重新构建）",
    ),
    d(
        "elm-stuff",
        Category::Other,
        Risk::Caution,
        "Elm 构建产物（需重新构建）",
    ),
];

/// 文件名规则。
pub const FILE_RULES: &[(&str, Rule)] = &[
    (
        ".eslintcache",
        rule(Category::Node, Risk::Safe, "ESLint 缓存"),
    ),
    (
        ".stylelintcache",
        rule(Category::Node, Risk::Safe, "Stylelint 缓存"),
    ),
    (
        "*.tsbuildinfo",
        rule(Category::Node, Risk::Safe, "TypeScript 增量构建信息"),
    ),
    (
        "npm-debug.log",
        rule(Category::Logs, Risk::Safe, "npm 错误日志"),
    ),
    (
        "yarn-error.log",
        rule(Category::Logs, Risk::Safe, "Yarn 错误日志"),
    ),
    (
        "pnpm-debug.log",
        rule(Category::Logs, Risk::Safe, "pnpm 错误日志"),
    ),
    (
        ".pnpm-debug.log",
        rule(Category::Logs, Risk::Safe, "pnpm 错误日志"),
    ),
    (
        ".flutter-plugins",
        rule(Category::Mobile, Risk::Safe, "Flutter 生成文件"),
    ),
    (
        ".flutter-plugins-dependencies",
        rule(Category::Mobile, Risk::Safe, "Flutter 生成文件"),
    ),
];

pub const APP_CACHE_RULE: Rule = rule(
    Category::AppCache,
    Risk::Caution,
    "应用缓存（删除后应用会重新生成）",
);
pub const TEMP_RULE: Rule = rule(
    Category::Temp,
    Risk::Caution,
    "临时文件（可能有程序正在使用）",
);

// ---------------------------------------------------------------------------
// 已知路径、缓存根、临时根、排除路径
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Known {
    pub path: &'static str,
    pub rule: Rule,
}

const fn k(path: &'static str, category: Category, risk: Risk, desc: &'static str) -> Known {
    Known {
        path,
        rule: rule(category, risk, desc),
    }
}

/// 各平台通用：主目录下位置固定的缓存。
const KNOWN_COMMON: &[Known] = &[
    // Rust
    k(
        "~/.cargo/registry",
        Category::Rust,
        Risk::Safe,
        "Cargo 依赖包缓存",
    ),
    k(
        "~/.cargo/git",
        Category::Rust,
        Risk::Safe,
        "Cargo git 依赖缓存",
    ),
    k(
        "~/.rustup/downloads",
        Category::Rust,
        Risk::Safe,
        "rustup 下载缓存",
    ),
    k(
        "~/.rustup/tmp",
        Category::Rust,
        Risk::Safe,
        "rustup 临时文件",
    ),
    // Node.js
    k("~/.npm/_cacache", Category::Node, Risk::Safe, "npm 包缓存"),
    k("~/.npm/_logs", Category::Logs, Risk::Safe, "npm 日志"),
    k("~/.pnpm-store", Category::Node, Risk::Safe, "pnpm 包仓库"),
    k("~/.yarn/cache", Category::Node, Risk::Safe, "Yarn 缓存"),
    k("$CACHE/yarn", Category::Node, Risk::Safe, "Yarn 缓存"),
    k(
        "~/.bun/install/cache",
        Category::Node,
        Risk::Safe,
        "Bun 包缓存",
    ),
    k(
        "$CACHE/node-gyp",
        Category::Node,
        Risk::Safe,
        "node-gyp 头文件缓存",
    ),
    k(
        "$CACHE/typescript",
        Category::Node,
        Risk::Safe,
        "TypeScript 缓存",
    ),
    k("$CACHE/deno", Category::Node, Risk::Safe, "Deno 缓存"),
    k("$CACHE/nuxt", Category::Node, Risk::Safe, "Nuxt 缓存"),
    k(
        "$CACHE/electron",
        Category::Node,
        Risk::Caution,
        "Electron 二进制缓存（需重新下载）",
    ),
    // Python
    k("$CACHE/pip", Category::Python, Risk::Safe, "pip 下载缓存"),
    k("$CACHE/pytest", Category::Python, Risk::Safe, "pytest 缓存"),
    k("$CACHE/mypy", Category::Python, Risk::Safe, "mypy 缓存"),
    k("$CACHE/ruff", Category::Python, Risk::Safe, "Ruff 缓存"),
    // JVM
    k(
        "~/.gradle/caches",
        Category::Java,
        Risk::Safe,
        "Gradle 缓存",
    ),
    k(
        "~/.gradle/daemon",
        Category::Logs,
        Risk::Safe,
        "Gradle 守护进程日志",
    ),
    k(
        "~/.gradle/wrapper/dists",
        Category::Java,
        Risk::Caution,
        "Gradle 发行版（需重新下载）",
    ),
    k(
        "~/.m2/repository",
        Category::Java,
        Risk::Caution,
        "Maven 本地仓库（需重新下载）",
    ),
    k("~/.ivy2/cache", Category::Java, Risk::Safe, "Ivy 缓存"),
    k("~/.sbt/boot", Category::Java, Risk::Safe, "sbt 启动缓存"),
    k(
        "$CACHE/coursier",
        Category::Java,
        Risk::Safe,
        "Coursier 缓存",
    ),
    // Go
    k(
        "~/go/pkg/mod",
        Category::Go,
        Risk::Caution,
        "Go 模块缓存（需重新下载）",
    ),
    k("$CACHE/go-build", Category::Go, Risk::Safe, "Go 构建缓存"),
    // 原生
    k("~/.ccache", Category::Native, Risk::Safe, "ccache 编译缓存"),
    k(
        "$CACHE/ccache",
        Category::Native,
        Risk::Safe,
        "ccache 编译缓存",
    ),
    k(
        "$CACHE/sccache",
        Category::Native,
        Risk::Safe,
        "sccache 编译缓存",
    ),
    // .NET
    k(
        "~/.nuget/packages",
        Category::DotNet,
        Risk::Caution,
        "NuGet 包缓存（需重新下载）",
    ),
    // IDE
    k(
        "$CONFIG/Code/CachedData",
        Category::Ide,
        Risk::Safe,
        "VS Code 缓存",
    ),
    k(
        "$CONFIG/Code/CachedExtensionVSIXs",
        Category::Ide,
        Risk::Safe,
        "VS Code 扩展包缓存",
    ),
    k(
        "$CONFIG/Code/Code Cache",
        Category::Ide,
        Risk::Safe,
        "VS Code 代码缓存",
    ),
    k(
        "$CONFIG/Cursor/CachedData",
        Category::Ide,
        Risk::Safe,
        "Cursor 缓存",
    ),
    k(
        "$CONFIG/Cursor/CachedExtensionVSIXs",
        Category::Ide,
        Risk::Safe,
        "Cursor 扩展包缓存",
    ),
    k(
        "$CONFIG/Cursor/Code Cache",
        Category::Ide,
        Risk::Safe,
        "Cursor 代码缓存",
    ),
    k(
        "$CACHE/com.microsoft.VSCode",
        Category::Ide,
        Risk::Safe,
        "VS Code 缓存",
    ),
    k(
        "$CACHE/com.google.android.studio",
        Category::Ide,
        Risk::Safe,
        "Android Studio 缓存",
    ),
    // 浏览器自动化
    k(
        "$CACHE/ms-playwright",
        Category::Browser,
        Risk::Caution,
        "Playwright 浏览器（需重新下载）",
    ),
    k(
        "$CACHE/puppeteer",
        Category::Browser,
        Risk::Caution,
        "Puppeteer 浏览器（需重新下载）",
    ),
    k(
        "~/.cache/puppeteer",
        Category::Browser,
        Risk::Caution,
        "Puppeteer 浏览器（需重新下载）",
    ),
    k("~/.cache/uv", Category::Python, Risk::Safe, "uv 缓存"),
    k(
        "$CACHE/cypress",
        Category::Browser,
        Risk::Caution,
        "Cypress 二进制（需重新下载）",
    ),
    k(
        "$CACHE/selenium",
        Category::Browser,
        Risk::Caution,
        "Selenium 驱动（需重新下载）",
    ),
    k(
        "~/.cache/selenium",
        Category::Browser,
        Risk::Caution,
        "Selenium 驱动（需重新下载）",
    ),
    // Docker
    k(
        "~/.docker/buildx",
        Category::Docker,
        Risk::Safe,
        "Docker buildx 缓存",
    ),
    // AI
    k(
        "$CACHE/huggingface",
        Category::Ai,
        Risk::Caution,
        "HuggingFace 模型缓存（需重新下载）",
    ),
    k(
        "$CACHE/torch",
        Category::Ai,
        Risk::Caution,
        "PyTorch 模型缓存（需重新下载）",
    ),
    k(
        "$CACHE/whisper",
        Category::Ai,
        Risk::Caution,
        "Whisper 模型缓存（需重新下载）",
    ),
    k(
        "~/.ollama/models",
        Category::Ai,
        Risk::Caution,
        "Ollama 模型（需重新下载）",
    ),
    // 其他
    k(
        "$CACHE/Homebrew",
        Category::Other,
        Risk::Safe,
        "Homebrew 下载缓存",
    ),
    k(
        "$CACHE/pre-commit",
        Category::Other,
        Risk::Safe,
        "pre-commit 缓存",
    ),
    k(
        "~/.cocoapods",
        Category::Mobile,
        Risk::Safe,
        "CocoaPods 缓存",
    ),
    k(
        "~/.pub-cache",
        Category::Mobile,
        Risk::Caution,
        "Dart / Flutter 包缓存（需重新下载）",
    ),
    k(
        "~/.conda/pkgs",
        Category::Python,
        Risk::Safe,
        "Conda 包缓存",
    ),
    k(
        "~/.android/cache",
        Category::Mobile,
        Risk::Safe,
        "Android 缓存",
    ),
];

#[cfg(target_os = "macos")]
const KNOWN_PLATFORM: &[Known] = &[
    k(
        "~/Library/Caches/pnpm",
        Category::Node,
        Risk::Safe,
        "pnpm 包仓库",
    ),
    k(
        "~/Library/pnpm/store",
        Category::Node,
        Risk::Safe,
        "pnpm 包仓库",
    ),
    k(
        "~/Library/Caches/pypoetry/cache",
        Category::Python,
        Risk::Safe,
        "Poetry 缓存",
    ),
    k(
        "~/Library/Caches/uv",
        Category::Python,
        Risk::Safe,
        "uv 缓存",
    ),
    k(
        "~/Library/Caches/JetBrains",
        Category::Ide,
        Risk::Safe,
        "JetBrains IDE 缓存",
    ),
    k(
        "~/Library/Developer/Xcode/DerivedData",
        Category::Apple,
        Risk::Safe,
        "Xcode DerivedData（重新编译即可生成）",
    ),
    k(
        "~/Library/Developer/Xcode/iOS DeviceSupport",
        Category::Apple,
        Risk::Caution,
        "iOS 设备符号文件（需重新下载）",
    ),
    k(
        "~/Library/Developer/Xcode/watchOS DeviceSupport",
        Category::Apple,
        Risk::Caution,
        "watchOS 设备符号文件（需重新下载）",
    ),
    k(
        "~/Library/Developer/CoreSimulator/Caches",
        Category::Apple,
        Risk::Safe,
        "iOS 模拟器缓存",
    ),
    k(
        "~/Library/Caches/com.apple.dt.Xcode",
        Category::Apple,
        Risk::Safe,
        "Xcode 缓存",
    ),
    k(
        "~/Library/Caches/org.swift.swiftpm",
        Category::Apple,
        Risk::Safe,
        "SwiftPM 缓存",
    ),
    k("~/Library/Logs", Category::Logs, Risk::Caution, "应用日志"),
    k(
        "/Library/Developer/CoreSimulator/Caches",
        Category::Apple,
        Risk::Safe,
        "iOS 模拟器缓存（需 root 权限）",
    ),
];

#[cfg(target_os = "linux")]
const KNOWN_PLATFORM: &[Known] = &[
    k("~/.cache/pnpm", Category::Node, Risk::Safe, "pnpm 缓存"),
    k(
        "~/.local/share/pnpm/store",
        Category::Node,
        Risk::Safe,
        "pnpm 包仓库",
    ),
    k(
        "~/.cache/pypoetry/cache",
        Category::Python,
        Risk::Safe,
        "Poetry 缓存",
    ),
    k("~/.cache/uv", Category::Python, Risk::Safe, "uv 缓存"),
    k(
        "~/.cache/JetBrains",
        Category::Ide,
        Risk::Safe,
        "JetBrains IDE 缓存",
    ),
    k(
        "/var/cache/apt/archives",
        Category::Other,
        Risk::Safe,
        "APT 下载缓存（需 root 权限）",
    ),
    k(
        "/var/cache/dnf",
        Category::Other,
        Risk::Safe,
        "DNF 下载缓存（需 root 权限）",
    ),
    k(
        "/var/cache/yum",
        Category::Other,
        Risk::Safe,
        "YUM 下载缓存（需 root 权限）",
    ),
    k(
        "/var/cache/pacman/pkg",
        Category::Other,
        Risk::Safe,
        "Pacman 下载缓存（需 root 权限）",
    ),
];

#[cfg(target_os = "windows")]
const KNOWN_PLATFORM: &[Known] = &[
    k(
        "$CACHE/pnpm/store",
        Category::Node,
        Risk::Safe,
        "pnpm 包仓库",
    ),
    k(
        "$CACHE/pypoetry/cache",
        Category::Python,
        Risk::Safe,
        "Poetry 缓存",
    ),
    k("$CACHE/uv/cache", Category::Python, Risk::Safe, "uv 缓存"),
    k(
        "$CACHE/Cypress/Cache",
        Category::Browser,
        Risk::Caution,
        "Cypress 二进制（需重新下载）",
    ),
];

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
const KNOWN_PLATFORM: &[Known] = &[];

/// 通用应用缓存根：其下的每个一级子目录都算一个候选。
/// `~/.cache` 是 XDG 规范定义的缓存目录，macOS / Windows 上的命令行工具也会用它。
const CACHE_ROOT_TEMPLATES: &[&str] = &[
    "~/.cache",
    "$CACHE",
    #[cfg(target_os = "macos")]
    "~/Library/Caches",
];

/// 系统临时目录。
#[cfg(any(target_os = "macos", target_os = "linux"))]
const TEMP_ROOT_TEMPLATES: &[&str] = &["/tmp", "/var/tmp"];

#[cfg(target_os = "windows")]
const TEMP_ROOT_TEMPLATES: &[&str] = &["$CACHE/Temp", "C:/Windows/Temp"];

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
const TEMP_ROOT_TEMPLATES: &[&str] = &[];

/// 不遍历的路径：已安装的软件、应用数据、版本管理器、容器存储等。
/// 这些地方既没有我们要找的缓存，又可能含有同名目录（例如 IDE 扩展里的 `node_modules`），
/// 误删会破坏软件本身。
const EXCLUDED_COMMON: &[&str] = &[
    // 版本管理器与全局包目录
    "~/.nvm",
    "~/.fnm",
    "~/.volta",
    "~/.asdf",
    "~/.nodenv",
    "~/.n",
    "~/.local/share/fnm",
    "~/Library/Application Support/fnm",
    "~/.npm-global",
    "~/.yarn/global",
    "~/.bun/install/global",
    "~/.local/share/pnpm",
    "~/Library/pnpm",
    "~/.pyenv",
    "~/.rbenv",
    "~/.rvm",
    "~/.sdkman",
    "~/.rustup/toolchains",
    "~/.docker",
    // IDE 扩展与配置（扩展里常常自带 node_modules）
    "~/.vscode/extensions",
    "~/.vscode-insiders/extensions",
    "~/.vscode-oss/extensions",
    "~/.cursor/extensions",
    "~/.windsurf/extensions",
    "~/.trae/extensions",
    "~/.antigravity/extensions",
    "~/.vscode-server",
    "~/.vscode-insiders-server",
    "~/.cursor-server",
    "~/.windsurf-server",
    "~/.trae-server",
    "~/.config/coc",
    "$CONFIG/Code",
    "$CONFIG/Cursor",
    "$CONFIG/JetBrains",
    "~/.local/share/JetBrains",
    // SDK
    "~/Library/Android/sdk",
    "~/Android/Sdk",
    "$LOCALDATA/Android/Sdk",
];

#[cfg(target_os = "macos")]
const EXCLUDED_PLATFORM: &[&str] = &[
    "~/Library/Containers",
    "~/Library/Group Containers",
    "~/Library/Application Support",
    "~/Library/Developer/Xcode",
    "~/Library/Developer/CoreSimulator",
    "/System",
    "/usr",
    "/bin",
    "/sbin",
    "/opt",
    "/Applications",
    "/Volumes",
    "/dev",
    "/cores",
    "/private/var/vm",
    "/private/var/db",
    "/System/Volumes/Data",
    "/Library/Developer/CoreSimulator/Volumes",
    "/Library/Application Support",
    "/Library/Containers",
];

#[cfg(target_os = "linux")]
const EXCLUDED_PLATFORM: &[&str] = &[
    "/proc",
    "/sys",
    "/dev",
    "/run",
    "/snap",
    "/usr",
    "/bin",
    "/sbin",
    "/lib",
    "/lib32",
    "/lib64",
    "/boot",
    "/opt",
    "/var/lib/docker",
    "/var/lib/containerd",
    "/var/lib/containers",
    "/var/lib/lxd",
    "/var/lib/snapd",
];

#[cfg(target_os = "windows")]
const EXCLUDED_PLATFORM: &[&str] = &["$CONFIG", "$LOCALDATA/Packages"];

/// Windows 上每个盘符下都要排除的目录名。
#[cfg(target_os = "windows")]
const EXCLUDED_DRIVE_DIRS: &[&str] = &[
    "Windows",
    "Program Files",
    "Program Files (x86)",
    "ProgramData",
    "$Recycle.Bin",
    "System Volume Information",
    "Recovery",
];

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
const EXCLUDED_PLATFORM: &[&str] = &[];

/// 任何层级都不进入的目录名。
const EXCLUDED_NAMES: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    ".Trash",
    ".Spotlight-V100",
    ".fseventsd",
    "$Recycle.Bin",
    "System Volume Information",
];

/// 任何层级都不进入的目录名后缀（应用包）。
const EXCLUDED_SUFFIXES: &[&str] = &[".app", ".framework", ".bundle", ".xcframework", ".dSYM"];

// ---------------------------------------------------------------------------
// 匹配
// ---------------------------------------------------------------------------

/// 模式匹配：`*` 开头按后缀，`*` 结尾按前缀，其余精确匹配。
/// Windows 上文件名不区分大小写。
fn pattern_matches(pattern: &str, name: &str) -> bool {
    if let Some(suffix) = pattern.strip_prefix('*') {
        return name.ends_with(suffix);
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        return name.starts_with(prefix);
    }
    if cfg!(windows) {
        name.eq_ignore_ascii_case(pattern)
    } else {
        name == pattern
    }
}

fn has_marker(dir: &Path, markers: &[&str]) -> bool {
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    rd.flatten().any(|entry| {
        entry
            .file_name()
            .to_str()
            .is_some_and(|name| markers.iter().any(|m| pattern_matches(m, name)))
    })
}

/// 按目录名规则匹配。`parent` 是父目录，`path` 是目录自身。
pub fn match_dir(parent: &Path, name: &str, path: &Path) -> Option<Rule> {
    for rule in DIR_RULES {
        if !pattern_matches(rule.name, name) {
            continue;
        }
        if !rule.parent_markers.is_empty() && !has_marker(parent, rule.parent_markers) {
            continue;
        }
        if !rule.self_markers.is_empty() && !has_marker(path, rule.self_markers) {
            continue;
        }
        return Some(rule.rule);
    }
    None
}

pub fn match_file(name: &str) -> Option<Rule> {
    FILE_RULES
        .iter()
        .find(|(pattern, _)| pattern_matches(pattern, name))
        .map(|(_, rule)| *rule)
}

pub fn is_excluded_name(name: &str) -> bool {
    EXCLUDED_NAMES.iter().any(|n| pattern_matches(n, name))
        || EXCLUDED_SUFFIXES.iter().any(|s| name.ends_with(s))
}

/// 临时目录里的内容是否已经「冷却」足够久。
pub fn is_old_enough(meta: &fs::Metadata) -> bool {
    match meta.modified() {
        Ok(t) => SystemTime::now()
            .duration_since(t)
            .map(|age| age >= TEMP_MIN_AGE)
            .unwrap_or(false),
        Err(_) => false,
    }
}

/// 展开路径模板。
///
/// * `~` → 用户主目录
/// * `$CACHE` / `$LOCALDATA` / `$CONFIG` → 各平台对应的缓存 / 本地数据 / 配置目录
/// * 以 `/` 开头 → 从根目录开始；`C:/…` → 从盘符开始
pub fn expand(template: &str) -> Option<PathBuf> {
    let mut parts = template.split('/');
    let first = parts.next()?;
    let mut path = match first {
        "~" => fsutil::home_dir()?,
        "$CACHE" => dirs::cache_dir()?,
        "$LOCALDATA" => dirs::data_local_dir()?,
        "$CONFIG" => dirs::config_dir()?,
        "" => PathBuf::from(std::path::MAIN_SEPARATOR_STR),
        drive if drive.len() == 2 && drive.ends_with(':') => PathBuf::from(format!("{drive}\\")),
        other => PathBuf::from(other),
    };
    for part in parts {
        if !part.is_empty() {
            path.push(part);
        }
    }
    Some(path)
}

/// 必须是真实目录（不是符号链接）才返回 true。
fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// 当前机器上存在的盘符（Windows），其他平台为空。
#[cfg(windows)]
pub fn drive_roots() -> Vec<PathBuf> {
    let drives = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
    ('A'..='Z')
        .enumerate()
        .filter(|(index, _)| drives & (1 << index) != 0)
        .map(|(_, letter)| PathBuf::from(format!("{letter}:\\")))
        .collect()
}

#[cfg(not(windows))]
pub fn drive_roots() -> Vec<PathBuf> {
    Vec::new()
}

/// 扫描范围的默认根目录。
pub fn home_roots() -> Vec<PathBuf> {
    fsutil::home_dir().into_iter().collect()
}

/// 整盘扫描的根目录。
pub fn full_disk_roots() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let mut roots = drive_roots();
        roots.extend(fsutil::windows_folder_volumes());
        roots
    }
    #[cfg(not(windows))]
    {
        vec![PathBuf::from("/")]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirKind {
    Normal,
    /// 通用应用缓存根。
    CacheRoot,
    /// 系统临时目录。
    TempRoot,
}

/// 一台机器上解析好的全部规则。
#[derive(Debug, Default)]
pub struct RuleSet {
    known_paths: Vec<(PathBuf, Rule)>,
    known_index: HashMap<String, Rule>,
    pub cache_roots: Vec<PathBuf>,
    pub temp_roots: Vec<PathBuf>,
    pub excluded: Vec<PathBuf>,
    special: HashMap<FileId, DirKind>,
}

/// 路径的索引键。macOS / Windows 的文件系统通常不区分大小写
/// （`~/Library/Caches/Yarn` 与 `…/yarn` 是同一个目录），统一用小写形式做键。
pub fn path_key(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        text.to_lowercase()
    } else {
        text.into_owned()
    }
}

/// 两个路径是否指向同一个位置（Windows / macOS 上不区分大小写）。
pub fn same_path(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
    } else {
        a == b
    }
}

impl RuleSet {
    pub fn detect() -> RuleSet {
        let mut known: Vec<(PathBuf, Rule)> = Vec::new();
        for entry in KNOWN_COMMON.iter().chain(KNOWN_PLATFORM.iter()) {
            if let Some(path) = expand(entry.path) {
                if is_real_dir(&path) {
                    known.push((path, entry.rule));
                }
            }
        }
        let cache_roots: Vec<PathBuf> = CACHE_ROOT_TEMPLATES
            .iter()
            .filter_map(|t| expand(t))
            .filter(|p| is_real_dir(p))
            .collect();

        // 临时目录常常是符号链接（macOS 的 /tmp → /private/tmp），统一解析成真实路径
        let mut temp_roots: Vec<PathBuf> = Vec::new();
        let mut temp_ids: HashSet<FileId> = HashSet::new();
        let env_tmp = ["TMPDIR", "TEMP", "TMP"]
            .iter()
            .filter_map(std::env::var_os)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute());
        for path in TEMP_ROOT_TEMPLATES
            .iter()
            .filter_map(|t| expand(t))
            .chain(env_tmp)
        {
            // Windows 的 canonicalize 会加上 `\\?\` 前缀，反而和遍历时的路径对不上
            let real = if cfg!(windows) {
                path
            } else {
                let Ok(real) = fs::canonicalize(&path) else {
                    continue;
                };
                real
            };
            let Some(meta) = fs::symlink_metadata(&real).ok() else {
                continue;
            };
            if !meta.is_dir() {
                continue;
            }
            // 同一目录只保留一次；被别的临时根包含的也跳过
            if temp_roots
                .iter()
                .any(|p| p.starts_with(&real) || real.starts_with(p))
            {
                continue;
            }
            let id = fsutil::file_id(&meta);
            if let Some(id) = id {
                if !temp_ids.insert(id) {
                    continue;
                }
            }
            temp_roots.push(real);
        }

        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut excluded: Vec<PathBuf> = EXCLUDED_COMMON
            .iter()
            .chain(EXCLUDED_PLATFORM.iter())
            .filter_map(|t| expand(t))
            .collect();
        #[cfg(windows)]
        for drive in drive_roots() {
            for name in EXCLUDED_DRIVE_DIRS {
                excluded.push(drive.join(name));
            }
        }

        RuleSet::new(known, cache_roots, temp_roots, excluded)
    }

    /// 用给定的规则构造（测试用）。`known` 里互相嵌套的路径只保留最外层。
    pub fn new(
        known: Vec<(PathBuf, Rule)>,
        cache_roots: Vec<PathBuf>,
        temp_roots: Vec<PathBuf>,
        excluded: Vec<PathBuf>,
    ) -> RuleSet {
        let mut known = known;
        known.sort_by_key(|(path, _)| path.components().count());
        let mut filtered: Vec<(PathBuf, Rule)> = Vec::new();
        for (path, rule) in known {
            if filtered.iter().any(|(outer, _)| path.starts_with(outer)) {
                continue;
            }
            filtered.push((path, rule));
        }

        // 同一个目录只保留一次（`~/.cache` 与 `$CACHE` 在 Linux 上可能是同一个目录）
        let mut unique_roots: Vec<PathBuf> = Vec::new();
        for path in cache_roots {
            if !unique_roots.iter().any(|p| same_path(p, &path)) {
                unique_roots.push(path);
            }
        }
        let cache_roots = unique_roots;

        let mut special = HashMap::new();
        for path in &cache_roots {
            if let Some(id) = fs::symlink_metadata(path)
                .ok()
                .and_then(|m| fsutil::file_id(&m))
            {
                special.insert(id, DirKind::CacheRoot);
            }
        }
        for path in &temp_roots {
            if let Some(id) = fs::symlink_metadata(path)
                .ok()
                .and_then(|m| fsutil::file_id(&m))
            {
                special.insert(id, DirKind::TempRoot);
            }
        }

        RuleSet {
            known_index: filtered
                .iter()
                .map(|(path, rule)| (path_key(path), *rule))
                .collect(),
            known_paths: filtered,
            cache_roots,
            temp_roots,
            excluded,
            special,
        }
    }

    /// 已存在的已知缓存路径。
    pub fn known(&self) -> &[(PathBuf, Rule)] {
        &self.known_paths
    }

    /// 路径是否命中已知缓存路径。
    pub fn known_rule(&self, path: &Path) -> Option<Rule> {
        self.known_index.get(&path_key(path)).copied()
    }

    /// 目录是否属于缓存根 / 临时根。按文件标识判断，路径写法不同也能认出来。
    pub fn kind_of(&self, dir: &Path, meta: &fs::Metadata) -> DirKind {
        if let Some(id) = fsutil::file_id(meta) {
            if let Some(kind) = self.special.get(&id) {
                return *kind;
            }
        }
        if self.cache_roots.iter().any(|p| same_path(p, dir)) {
            DirKind::CacheRoot
        } else if self.temp_roots.iter().any(|p| same_path(p, dir)) {
            DirKind::TempRoot
        } else {
            DirKind::Normal
        }
    }

    pub fn is_excluded_path(&self, path: &Path) -> bool {
        if cfg!(any(target_os = "macos", target_os = "windows")) {
            // 不区分大小写：按路径分隔符对齐后比较小写形式
            let key = path_key(path);
            self.excluded.iter().any(|p| {
                let excluded = path_key(p);
                key == excluded
                    || (key.starts_with(&excluded)
                        && key.as_bytes().get(excluded.len())
                            == Some(&(std::path::MAIN_SEPARATOR as u8)))
            })
        } else {
            self.excluded.iter().any(|p| path.starts_with(p))
        }
    }

    /// 判断一个目录是否可清理。
    pub fn classify_dir(
        &self,
        kind: DirKind,
        parent: &Path,
        name: &str,
        path: &Path,
        meta: &fs::Metadata,
    ) -> Option<Rule> {
        if let Some(rule) = self.known_rule(path) {
            return Some(rule);
        }
        match kind {
            DirKind::CacheRoot => Some(APP_CACHE_RULE),
            DirKind::TempRoot if is_old_enough(meta) => Some(TEMP_RULE),
            DirKind::TempRoot => None,
            DirKind::Normal => match_dir(parent, name, path),
        }
    }

    /// 判断扫描根目录自身是否可清理。缓存根、临时根本身永远不是候选。
    pub fn classify_root(&self, path: &Path, meta: &fs::Metadata) -> Option<Rule> {
        if let Some(rule) = self.known_rule(path) {
            return Some(rule);
        }
        if self.kind_of(path, meta) != DirKind::Normal {
            return None;
        }
        match_dir(path.parent()?, path.file_name()?.to_str()?, path)
    }

    /// 判断一个文件是否可清理。
    pub fn classify_file(&self, kind: DirKind, name: &str, meta: &fs::Metadata) -> Option<Rule> {
        match kind {
            DirKind::TempRoot if is_old_enough(meta) => Some(TEMP_RULE),
            DirKind::TempRoot => None,
            _ => match_file(name),
        }
    }

    /// 删除前的复核：重新走一遍规则，确认这个路径确实是可清理的内容。
    pub fn reclassify(&self, path: &Path) -> Option<Rule> {
        let meta = fs::symlink_metadata(path).ok()?;
        if meta.file_type().is_symlink() {
            return None;
        }
        if let Some(rule) = self.known_rule(path) {
            return Some(rule);
        }
        let parent = path.parent()?;
        let name = path.file_name()?.to_str()?;
        let parent_meta = fs::symlink_metadata(parent).ok()?;
        let kind = self.kind_of(parent, &parent_meta);
        if meta.is_dir() {
            self.classify_dir(kind, parent, name, path, &meta)
        } else {
            self.classify_file(kind, name, &meta)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_patterns() {
        assert!(pattern_matches("node_modules", "node_modules"));
        assert!(!pattern_matches("node_modules", "node_modules2"));
        assert!(pattern_matches("*.egg-info", "foo.egg-info"));
        assert!(!pattern_matches("*.egg-info", "egg-info"));
        assert!(pattern_matches("cmake-build-*", "cmake-build-debug"));
        assert!(!pattern_matches("cmake-build-*", "build"));
    }

    #[test]
    fn matches_file_rules() {
        assert_eq!(match_file(".eslintcache").unwrap().category, Category::Node);
        assert!(match_file("tsconfig.tsbuildinfo").is_some());
        assert!(match_file("main.rs").is_none());
    }

    #[test]
    fn excluded_names() {
        assert!(is_excluded_name(".git"));
        assert!(is_excluded_name("Visual Studio Code.app"));
        assert!(!is_excluded_name("git"));
    }

    #[test]
    fn expands_templates() {
        let home = fsutil::home_dir().expect("测试环境应有主目录");
        assert_eq!(expand("~/.cargo").unwrap(), home.join(".cargo"));
        assert!(expand("~/.cargo").unwrap().is_absolute());
        #[cfg(unix)]
        assert_eq!(expand("/var/tmp").unwrap(), PathBuf::from("/var/tmp"));
    }

    #[test]
    fn detect_does_not_panic() {
        let rules = RuleSet::detect();
        // 已知路径必须都是真实目录
        for (path, _) in rules.known() {
            assert!(is_real_dir(path), "{path:?} 应当是真实目录");
        }
        // 临时根不能互相包含
        for (i, a) in rules.temp_roots.iter().enumerate() {
            for (j, b) in rules.temp_roots.iter().enumerate() {
                if i != j {
                    assert!(!a.starts_with(b), "{a:?} 不应包含 {b:?}");
                }
            }
        }
    }
}
