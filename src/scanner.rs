//! 并行扫描引擎。
//!
//! 做法是按层（广度优先）并行遍历目录树：
//!
//! * 每一层的目录用 rayon 并行 `read_dir`，因此耗时取决于线程数而不是目录深度；
//! * 命中规则的目录直接记为一个候选，并统计它的大小，**不再深入**（`node_modules` 里不会再冒出第二个候选）；
//! * 用「设备号 + inode」给目录去重，macOS 的 firmlink、绑定挂载、符号链接指向的重复目录都只算一次，
//!   同时也杜绝了环；
//! * 永远不跟随符号链接，不进入 [`rules`] 里列出的排除路径。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rayon::prelude::*;

use crate::fsutil::{self, FileId};
use crate::rules::{self, DirKind, Rule, RuleSet};

/// 扫描过程中的实时计数，界面线程定时读取。
#[derive(Debug, Default)]
pub struct ScanProgress {
    pub dirs: AtomicU64,
    pub entries: AtomicU64,
    pub items: AtomicU64,
    pub bytes: AtomicU64,
    pub errors: AtomicU64,
}

/// 一个可清理的候选：目录或文件。
#[derive(Debug, Clone)]
pub struct Candidate {
    pub path: PathBuf,
    pub rule: Rule,
    /// 占用空间（字节）。
    pub size: u64,
    /// 包含的文件数（候选本身是文件时为 1）。
    pub files: u64,
}

#[derive(Debug, Default)]
pub struct ScanResult {
    /// 按占用空间从大到小排序。
    pub candidates: Vec<Candidate>,
    /// 与 `candidates` 同序：`Some(j)` 表示 `candidates[j]` 是它的最近祖先候选。
    ///
    /// 父子同时成为候选是可能的：已知缓存路径落在通用缓存根的子目录里
    /// （`~/Library/Caches/Codex/Default` 之于 `~/Library/Caches/Codex`），
    /// 或者用户把扫描范围选在了某个候选内部。
    pub parent_index: Vec<Option<usize>>,
    /// 与 `candidates` 同序：每个候选的直接子候选下标。
    pub children_index: Vec<Vec<usize>>,
    /// 用户选定的扫描范围。
    pub scope_roots: Vec<PathBuf>,
    /// 实际扫描的全部根目录：扫描范围 + 已知缓存目录 + 缓存根 + 临时目录。
    pub roots: Vec<PathBuf>,
    pub scanned_dirs: u64,
    pub scanned_entries: u64,
    pub errors: u64,
    pub elapsed: Duration,
    /// 被用户中断。此时结果不完整，大小可能偏小。
    pub cancelled: bool,
}

impl ScanResult {
    /// 候选的层级：0 表示顶层，父目录也是候选时递增。
    pub fn depth(&self, index: usize) -> usize {
        let mut depth = 0;
        let mut current = self.parent_index.get(index).copied().flatten();
        while let Some(parent) = current {
            depth += 1;
            current = self.parent_index.get(parent).copied().flatten();
        }
        depth
    }

    /// `index` 的全部后代候选下标（不含自身），按层级从浅到深。
    pub fn descendants(&self, index: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut stack: Vec<usize> = self
            .children_index
            .get(index)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .rev()
            .collect();
        while let Some(current) = stack.pop() {
            out.push(current);
            if let Some(children) = self.children_index.get(current) {
                stack.extend(children.iter().rev().copied());
            }
        }
        out
    }

    /// 顶层候选下标（没有祖先候选的那些）。
    pub fn top_level(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.candidates.len()).filter(|i| self.parent_index[*i].is_none())
    }

    /// 占用空间合计。父子同时是候选时只算父目录，避免重复统计。
    pub fn total_size(&self) -> u64 {
        self.top_level().map(|i| self.candidates[i].size).sum()
    }

    pub fn safe_size(&self) -> u64 {
        self.top_level()
            .map(|i| &self.candidates[i])
            .filter(|c| c.rule.risk == rules::Risk::Safe)
            .map(|c| c.size)
            .sum()
    }

    /// 「仅统计」条目（会话历史等）占用的空间：会显示，但不能清理。
    pub fn review_size(&self) -> u64 {
        self.top_level()
            .map(|i| &self.candidates[i])
            .filter(|c| c.rule.risk == rules::Risk::Review)
            .map(|c| c.size)
            .sum()
    }
}

/// 计算每个候选的最近祖先候选下标，以及每个候选的直接子候选。
fn link_parents(candidates: &[Candidate]) -> (Vec<Option<usize>>, Vec<Vec<usize>>) {
    let index: HashMap<String, usize> = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| (rules::path_key(&c.path), i))
        .collect();
    let parents: Vec<Option<usize>> = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| {
            c.path
                .ancestors()
                .skip(1)
                .find_map(|ancestor| index.get(&rules::path_key(ancestor)).copied())
                .filter(|parent| *parent != i)
        })
        .collect();
    let mut children = vec![Vec::new(); candidates.len()];
    for (i, parent) in parents.iter().enumerate() {
        if let Some(parent) = parent {
            children[*parent].push(i);
        }
    }
    (parents, children)
}

#[derive(Debug, Clone)]
pub struct ScanOptions {
    /// 用户选定的扫描根目录。
    pub roots: Vec<PathBuf>,
    /// 是否同时扫描已知的全局缓存目录、通用缓存根与系统临时目录。
    pub include_known: bool,
    #[cfg(windows)]
    pub known_on_selected_drives_only: bool,
}

impl ScanOptions {
    pub fn new(roots: Vec<PathBuf>) -> Self {
        ScanOptions {
            roots,
            include_known: true,
            #[cfg(windows)]
            known_on_selected_drives_only: false,
        }
    }

    /// 只扫描给定目录，不带任何全局缓存（测试用）。
    pub fn isolated(roots: Vec<PathBuf>) -> Self {
        ScanOptions {
            roots,
            include_known: false,
            #[cfg(windows)]
            known_on_selected_drives_only: false,
        }
    }

    fn includes_known_root(&self, _path: &Path) -> bool {
        #[cfg(windows)]
        if self.include_known && self.known_on_selected_drives_only {
            return fsutil::windows_volume_root(_path).is_some_and(|volume| {
                self.roots
                    .iter()
                    .any(|root| rules::same_path(root, &volume))
            });
        }
        self.include_known
    }
}

struct Ctx<'a> {
    rules: &'a RuleSet,
    seen: Mutex<HashSet<FileId>>,
    /// 已经作为根目录处理过的路径（见 [`Ctx::is_root`]）。
    roots: Mutex<Vec<PathBuf>>,
    progress: &'a ScanProgress,
    cancel: &'a AtomicBool,
    max_excluded_depth: usize,
    /// 根目录的最大深度，只有比它浅的目录才需要做 [`Ctx::is_root`] 检查。
    max_root_depth: AtomicUsize,
}

impl Ctx<'_> {
    /// 标记一个文件已被处理；返回 false 表示之前已经处理过。
    fn mark_seen(&self, id: FileId) -> bool {
        self.seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id)
    }

    fn error(&self) {
        self.progress.errors.fetch_add(1, Ordering::Relaxed);
    }

    /// 这个目录是否已经作为根目录处理过。
    ///
    /// 在取不到文件标识的平台上（Windows），同一个目录可能既被当作根目录扫描，
    /// 又在遍历另一个更大的根目录时被遇到；这里按路径把它拦掉，避免重复统计。
    fn is_root(&self, path: &Path) -> bool {
        let roots = self.roots.lock().unwrap_or_else(|e| e.into_inner());
        roots.iter().any(|root| rules::same_path(root, path))
    }
}

#[derive(Default)]
struct DirOutput {
    next: Vec<(PathBuf, DirKind, usize)>,
    cands: Vec<Candidate>,
}

fn dir_candidate(ctx: &Ctx, path: PathBuf, rule: Rule) -> Candidate {
    let (size, files) = dir_size(&path, ctx.cancel);
    ctx.progress.items.fetch_add(1, Ordering::Relaxed);
    ctx.progress.bytes.fetch_add(size, Ordering::Relaxed);
    Candidate {
        path,
        rule,
        size,
        files,
    }
}

/// 列出 `dir` 的内容：命中的记为候选，其余目录进入下一层。
fn process_dir(ctx: &Ctx, dir: &Path, kind: DirKind, depth: usize) -> DirOutput {
    let mut out = DirOutput::default();
    let Ok(rd) = fs::read_dir(dir) else {
        ctx.error();
        return out;
    };
    let mut entries = 0u64;
    for entry in rd {
        let Ok(entry) = entry else {
            ctx.error();
            continue;
        };
        entries += 1;
        let Ok(ft) = entry.file_type() else {
            ctx.error();
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let path = entry.path();

        if ft.is_dir() {
            if rules::is_excluded_name(&name) {
                continue;
            }
            // AI 编程助手的凭据、配置、扩展与会话历史：既不清理，也不深入
            if ctx.rules.is_protected_path(&path) {
                continue;
            }
            if depth < ctx.max_excluded_depth && ctx.rules.is_excluded_path(&path) {
                continue;
            }
            if depth < ctx.max_root_depth.load(Ordering::Relaxed) && ctx.is_root(&path) {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                ctx.error();
                continue;
            };
            #[cfg(windows)]
            if fsutil::is_mount_point(&path, &meta) {
                continue;
            }
            if let Some(id) = fsutil::file_id(&meta) {
                if !ctx.mark_seen(id) {
                    continue;
                }
            }
            // 临时目录里太新的内容直接跳过：可能正在被程序使用
            if kind == DirKind::TempRoot && !rules::is_old_enough(&meta) {
                continue;
            }
            let child_kind = ctx.rules.kind_of(&path, &meta);
            match ctx.rules.classify_dir(kind, dir, &name, &path, &meta) {
                Some(rule) => out.cands.push(dir_candidate(ctx, path, rule)),
                None => out.next.push((path, child_kind, depth + 1)),
            }
        } else if ft.is_file() {
            if ctx.rules.is_protected_path(&path) {
                continue;
            }
            // 普通目录里先按文件名判断，避免对每个文件都做 lstat
            let rule = if kind == DirKind::TempRoot {
                entry
                    .metadata()
                    .ok()
                    .and_then(|meta| ctx.rules.classify_file(kind, &name, &meta, &path))
            } else {
                // 会话历史（仅统计）优先，其次才是按文件名的缓存规则
                ctx.rules
                    .history_rule(&path)
                    .or_else(|| rules::match_file(&name))
            };
            let Some(rule) = rule else { continue };
            let Ok(meta) = entry.metadata() else {
                ctx.error();
                continue;
            };
            if let Some(id) = fsutil::file_id(&meta) {
                if !ctx.mark_seen(id) {
                    continue;
                }
            }
            let size = fsutil::allocated_size(&meta);
            ctx.progress.items.fetch_add(1, Ordering::Relaxed);
            ctx.progress.bytes.fetch_add(size, Ordering::Relaxed);
            out.cands.push(Candidate {
                path,
                rule,
                size,
                files: 1,
            });
        }
    }
    ctx.progress.entries.fetch_add(entries, Ordering::Relaxed);
    out
}

/// 统计一个目录树占用的空间与文件数。不跟随符号链接，按文件标识去重。
pub fn dir_size(root: &Path, cancel: &AtomicBool) -> (u64, u64) {
    let mut dirs = vec![root.to_path_buf()];
    let mut seen: HashSet<FileId> = HashSet::new();
    let mut size = 0u64;
    let mut files = 0u64;
    while !dirs.is_empty() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let results: Vec<LevelSize> = dirs.par_iter().map(|dir| size_level(dir)).collect();
        dirs = Vec::new();
        for level in results {
            size = size.saturating_add(level.size);
            files = files.saturating_add(level.files);
            for (path, id) in level.dirs {
                if let Some(id) = id {
                    if !seen.insert(id) {
                        continue;
                    }
                }
                dirs.push(path);
            }
        }
    }
    (size, files)
}

#[derive(Default)]
struct LevelSize {
    size: u64,
    files: u64,
    dirs: Vec<(PathBuf, Option<FileId>)>,
}

fn size_level(dir: &Path) -> LevelSize {
    let mut out = LevelSize::default();
    let Ok(rd) = fs::read_dir(dir) else {
        return out;
    };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            let Ok(meta) = entry.metadata() else { continue };
            let path = entry.path();
            #[cfg(windows)]
            if fsutil::is_mount_point(&path, &meta) {
                continue;
            }
            out.size = out.size.saturating_add(fsutil::allocated_size(&meta));
            out.dirs.push((path, fsutil::file_id(&meta)));
        } else if ft.is_file() {
            let Ok(meta) = entry.metadata() else { continue };
            out.size = out.size.saturating_add(fsutil::allocated_size(&meta));
            out.files += 1;
        }
    }
    out
}

/// 扫描并返回全部候选。
pub fn scan(opts: &ScanOptions, progress: &ScanProgress, cancel: &AtomicBool) -> ScanResult {
    scan_with_rules(opts, &RuleSet::detect(), progress, cancel)
}

pub fn scan_with_rules(
    opts: &ScanOptions,
    rules: &RuleSet,
    progress: &ScanProgress,
    cancel: &AtomicBool,
) -> ScanResult {
    let start = Instant::now();
    let ctx = Ctx {
        rules,
        seen: Mutex::new(HashSet::new()),
        roots: Mutex::new(Vec::new()),
        progress,
        cancel,
        max_excluded_depth: rules
            .excluded
            .iter()
            .map(|p| p.components().count())
            .max()
            .unwrap_or(0),
        max_root_depth: AtomicUsize::new(0),
    };

    let mut candidates: Vec<Candidate> = Vec::new();
    let mut level: Vec<(PathBuf, DirKind, usize)> = Vec::new();
    let mut roots: Vec<PathBuf> = Vec::new();

    // 根目录：符号链接不进入；已被处理过的不重复
    let mut add_root = |path: &Path,
                        candidates: &mut Vec<Candidate>,
                        level: &mut Vec<(PathBuf, DirKind, usize)>| {
        let Ok(meta) = fs::symlink_metadata(path) else {
            ctx.error();
            return;
        };
        #[cfg(windows)]
        let mounted_volume = fsutil::is_mount_point(path, &meta);
        #[cfg(not(windows))]
        let mounted_volume = false;
        if !meta.is_dir() && !mounted_volume {
            return;
        }
        if roots.iter().any(|root| rules::same_path(root, path)) {
            return;
        }
        if rules.is_protected_path(path) {
            return;
        }
        if let Some(id) = fsutil::file_id(&meta) {
            if !ctx.mark_seen(id) {
                return;
            }
        }
        roots.push(path.to_path_buf());
        ctx.roots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(path.to_path_buf());
        ctx.max_root_depth
            .fetch_max(path.components().count(), Ordering::Relaxed);
        let kind = rules.kind_of(path, &meta);
        let rule = if mounted_volume {
            None
        } else {
            rules.classify_root(path, &meta)
        };
        match rule {
            Some(rule) => candidates.push(dir_candidate(&ctx, path.to_path_buf(), rule)),
            None => level.push((path.to_path_buf(), kind, path.components().count())),
        }
    };

    // 落在已知缓存路径内部的扫描根直接跳过：它已经被外层的候选覆盖
    let scope_roots = opts.roots.iter().filter(|root| {
        !rules.known().iter().any(|(known, _)| {
            *root != known && root.starts_with(known) && opts.includes_known_root(known)
        })
    });
    for root in scope_roots {
        add_root(root, &mut candidates, &mut level);
    }
    for path in rules
        .known()
        .iter()
        .map(|(path, _)| path)
        .chain(&rules.cache_roots)
        .chain(&rules.temp_roots)
        .filter(|path| opts.includes_known_root(path))
    {
        add_root(path, &mut candidates, &mut level);
    }

    let mut cancelled = false;
    while !level.is_empty() {
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        let outputs: Vec<DirOutput> = level
            .par_iter()
            .map(|(dir, kind, depth)| process_dir(&ctx, dir, *kind, *depth))
            .collect();
        let mut next = Vec::new();
        for output in outputs {
            candidates.extend(output.cands);
            next.extend(output.next);
        }
        progress
            .dirs
            .fetch_add(level.len() as u64, Ordering::Relaxed);
        level = next;
    }

    candidates.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
    let (parent_index, children_index) = link_parents(&candidates);

    ScanResult {
        candidates,
        parent_index,
        children_index,
        scope_roots: opts.roots.clone(),
        roots,
        scanned_dirs: progress.dirs.load(Ordering::Relaxed),
        scanned_entries: progress.entries.load(Ordering::Relaxed),
        errors: progress.errors.load(Ordering::Relaxed),
        elapsed: start.elapsed(),
        cancelled,
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn known_roots_in_drive_mode_are_limited_to_selected_volumes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        let drive = fsutil::windows_volume_root(path).unwrap();
        let mut options = ScanOptions::new(rules::drive_roots());
        options.known_on_selected_drives_only = true;
        assert!(options.includes_known_root(path));
        options.roots.retain(|root| !rules::same_path(root, &drive));
        assert!(!options.includes_known_root(path));
    }
}
