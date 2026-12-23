//! 安全删除。
//!
//! 每个路径在真正动手之前都要过一遍校验，无论是移到回收站还是永久删除：
//!
//! 1. 必须来自本次扫描结果（白名单）；
//! 2. 必须是真实的文件 / 目录：符号链接、挂载点、特殊文件一律拒绝；
//! 3. 不能是主目录、已知缓存根或它们的上级目录，不能位于 Git 仓库内部；
//! 4. 重新走一遍规则表，确认它确实是可清理的内容（防止界面状态出错导致误删）。
//!
//! 永久删除用 `std::fs::remove_dir_all`，它不会跟随符号链接。遇到只读内容
//! （Go 模块缓存等）会先放开权限再重试一次。移到回收站走系统原生实现，
//! 可从回收站恢复。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::fsutil;
use crate::rules::RuleSet;

#[derive(Debug, Default)]
pub struct DeleteProgress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub freed: AtomicU64,
}

#[derive(Debug, Clone)]
pub struct DeleteItem {
    pub path: PathBuf,
    /// 扫描时统计的大小，仅用于展示「已释放」。
    pub size: u64,
}

/// 删除方式：移到系统回收站（可恢复）或直接永久删除。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteMode {
    /// 移到系统回收站，可从回收站恢复。
    Trash,
    /// 永久删除，无法恢复。
    Permanent,
}

impl DeleteMode {
    pub fn name(self) -> &'static str {
        match self {
            DeleteMode::Trash => "移到回收站",
            DeleteMode::Permanent => "直接删除",
        }
    }
}

#[derive(Debug)]
pub struct DeleteOutcome {
    pub path: PathBuf,
    pub size: u64,
    pub result: Result<(), String>,
}

#[derive(Debug, Default)]
pub struct DeleteReport {
    pub outcomes: Vec<DeleteOutcome>,
    pub cancelled: bool,
}

impl DeleteReport {
    pub fn deleted(&self) -> usize {
        self.outcomes.iter().filter(|o| o.result.is_ok()).count()
    }

    pub fn freed(&self) -> u64 {
        self.outcomes
            .iter()
            .filter(|o| o.result.is_ok())
            .map(|o| o.size)
            .sum()
    }

    pub fn failures(&self) -> impl Iterator<Item = &DeleteOutcome> {
        self.outcomes.iter().filter(|o| o.result.is_err())
    }
}

/// 校验一个路径是否可以删除。`allowed` 是本次扫描得到的全部候选路径。
pub fn validate(path: &Path, allowed: &HashSet<PathBuf>, rules: &RuleSet) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("不是绝对路径".into());
    }
    if !allowed.contains(path) {
        return Err("不在本次扫描结果中".into());
    }
    let meta = fs::symlink_metadata(path).map_err(|e| format!("无法访问：{e}"))?;
    if meta.file_type().is_symlink() {
        return Err("是符号链接，拒绝删除".into());
    }
    if !meta.is_dir() && !meta.is_file() {
        return Err("不是普通文件或目录".into());
    }
    if path.parent().is_none() {
        return Err("不能删除根目录".into());
    }
    if fsutil::is_mount_point(path, &meta) {
        return Err("是挂载点，拒绝删除".into());
    }
    if path
        .components()
        .any(|c| c.as_os_str().eq_ignore_ascii_case(".git"))
    {
        return Err("位于 Git 仓库内部，拒绝删除".into());
    }
    if let Some(home) = fsutil::home_dir() {
        if path == home || home.starts_with(path) {
            return Err("是主目录或其上级目录，拒绝删除".into());
        }
    }
    // 不能删掉包含已知缓存目录的父目录。例外：那个已知路径本身也是本次扫描的候选
    // （父子同时被勾选时，删掉父目录就等于一起删掉它），缓存根与临时根永远不在此列。
    let protected = rules
        .known()
        .iter()
        .map(|(path, _)| path)
        .chain(rules.cache_roots.iter())
        .chain(rules.temp_roots.iter());
    if protected
        .into_iter()
        .any(|root| root != path && root.starts_with(path) && !allowed.contains(root))
    {
        return Err("包含已知的缓存目录，拒绝删除".into());
    }
    match rules.reclassify(path) {
        Some(rule) if !rule.risk.selectable() => Err("仅统计项（会话历史），不提供删除".into()),
        Some(_) => Ok(()),
        None => Err("未通过规则复核（内容可能已变化）".into()),
    }
}

/// 把单个路径移到系统回收站。
///
/// 在 macOS 上使用 `NSFileManager`（不弹权限、不出提示音、速度更快），
/// 其余平台用 `trash` 的默认实现（Windows IFileOperation / Linux FreeDesktop 规范）。
fn trash_path(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        use trash::macos::{DeleteMethod, TrashContextExtMacos};
        let mut ctx = trash::TrashContext::new();
        ctx.set_delete_method(DeleteMethod::NsFileManager);
        ctx.delete(path).map_err(|e| e.to_string())
    }
    #[cfg(not(target_os = "macos"))]
    {
        trash::delete(path).map_err(|e| e.to_string())
    }
}

fn remove(path: &Path, is_dir: bool) -> Result<(), String> {
    let attempt = || {
        if is_dir {
            fs::remove_dir_all(path)
        } else {
            fs::remove_file(path)
        }
    };
    let first = attempt();
    if first.is_ok() {
        return Ok(());
    }
    // 只读内容（例如 Go 模块缓存）先放开权限再试一次
    fsutil::make_writable_recursive(path);
    attempt().map_err(|second| match first {
        Err(first) => format!("{second}（首次尝试：{first}）"),
        Ok(()) => second.to_string(),
    })?;
    if fs::symlink_metadata(path).is_ok() {
        return Err("删除后路径仍然存在（可能被其他程序占用）".into());
    }
    Ok(())
}

/// 删除一组候选。`allowed` 应当包含扫描得到的全部候选路径。
///
/// 被另一个待删目录包含的路径会被跳过（外层目录已经覆盖它）。
/// `mode` 决定是移到系统回收站还是永久删除。
pub fn delete_items(
    items: &[DeleteItem],
    allowed: &HashSet<PathBuf>,
    rules: &RuleSet,
    progress: &DeleteProgress,
    cancel: &AtomicBool,
    mode: DeleteMode,
) -> DeleteReport {
    let selected: HashSet<&Path> = items.iter().map(|i| i.path.as_path()).collect();
    let mut report = DeleteReport::default();
    progress.total.store(items.len() as u64, Ordering::Relaxed);

    for item in items {
        if cancel.load(Ordering::Relaxed) {
            report.cancelled = true;
            break;
        }
        let nested = item
            .path
            .ancestors()
            .skip(1)
            .any(|ancestor| selected.contains(ancestor));
        if nested {
            continue;
        }
        let result = validate(&item.path, allowed, rules)
            .and_then(|()| fs::symlink_metadata(&item.path).map_err(|e| e.to_string()))
            .and_then(|meta| match mode {
                DeleteMode::Permanent => remove(&item.path, meta.is_dir()),
                DeleteMode::Trash => trash_path(&item.path),
            });
        if result.is_ok() {
            progress.freed.fetch_add(item.size, Ordering::Relaxed);
        }
        progress.done.fetch_add(1, Ordering::Relaxed);
        report.outcomes.push(DeleteOutcome {
            path: item.path.clone(),
            size: item.size,
            result,
        });
    }
    report
}
