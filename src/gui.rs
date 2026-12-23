//! 图形界面（egui / eframe）。
//!
//! 结构很简单：顶部是扫描范围与进度，左侧是分类汇总，中间是结果表格，底部是选择与删除。
//! 扫描和删除都在后台线程里跑，界面线程只负责定时读取进度。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use egui::{Align, Color32, Id, Layout, RichText, Sense, Vec2};

use crate::debug::{self, Automation};
use crate::delete::{self, DeleteItem, DeleteMode, DeleteProgress, DeleteReport};
use crate::fsutil::{display_path, format_size, open_in_file_manager};
use crate::log::{self, LogEntry};
use crate::rules::{self, Category, Risk, RuleSet};
use crate::scanner::{self, Candidate, ScanOptions, ScanProgress, ScanResult};

const ROW_HEIGHT: f32 = 46.0;
const COL_CHECK: f32 = 26.0;
const COL_CATEGORY: f32 = 116.0;
const COL_RISK: f32 = 52.0;
const COL_FILES: f32 = 84.0;
const COL_SIZE: f32 = 92.0;

const COLOR_SAFE: Color32 = Color32::from_rgb(0x6F, 0xC2, 0x76);
const COLOR_CAUTION: Color32 = Color32::from_rgb(0xE6, 0xA2, 0x3E);
const COLOR_DANGER: Color32 = Color32::from_rgb(0xC0, 0x39, 0x2B);
/// 「仅统计」条目（会话历史）的灰显颜色。
const COLOR_REVIEW: Color32 = Color32::from_rgb(0x8A, 0x8F, 0x98);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    Home,
    FullDisk,
    #[cfg(windows)]
    Drives,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sort {
    Size,
    Path,
}

/// 确认对话框里用户的选择。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfirmChoice {
    Trash,
    Permanent,
    Cancel,
}

struct ScanJob {
    rx: Receiver<ScanResult>,
    progress: Arc<ScanProgress>,
    cancel: Arc<AtomicBool>,
    started: Instant,
}

struct DeleteJob {
    rx: Receiver<DeleteReport>,
    progress: Arc<DeleteProgress>,
    cancel: Arc<AtomicBool>,
    mode: DeleteMode,
}

struct Confirm {
    items: Vec<usize>,
    need_ack: bool,
    acknowledged: bool,
    /// 实际会释放的空间（父子同时勾选时只算父目录）。
    total: u64,
    /// 已勾选、但已经包含在某个已选父目录里的项数。
    nested_selected: usize,
    /// 没有勾选、但位于已选目录内部，删除父目录时会一并删除的项数。
    nested_unselected: usize,
}

#[derive(Default)]
pub struct App {
    scope: Option<Scope>,
    #[cfg(windows)]
    selected_drives: HashSet<PathBuf>,
    custom_roots: Vec<PathBuf>,
    custom_input: String,

    scan: Option<ScanJob>,
    scan_error: Option<String>,
    result: Option<ScanResult>,
    selected: HashSet<PathBuf>,
    visible: Vec<usize>,
    visible_dirty: bool,
    category_filter: Option<Category>,
    search: String,
    sort: Option<Sort>,

    path_details: Option<PathBuf>,
    confirm: Option<Confirm>,
    deleting: Option<DeleteJob>,
    report: Option<DeleteReport>,
    last_delete_mode: Option<DeleteMode>,
    automation: Option<Automation>,
    /// 自动化测试：确认对话框打开后直接点「确认删除」。
    auto_confirm: bool,

    show_history: bool,
    history: Vec<LogEntry>,
    history_error: Option<String>,
    /// 「清空日志」的二次确认：第一次点击后置真，第二次点击才真正清空。
    clear_log_armed: bool,
}

impl App {
    fn path_details_window(&mut self, ctx: &egui::Context) {
        let Some(path) = self.path_details.as_ref() else {
            return;
        };
        let mut open = true;
        egui::Window::new("完整路径")
            .id(Id::unique("path-details"))
            .open(&mut open)
            .default_width(640.0)
            .resizable(true)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .max_height(360.0)
                    .show(ui, |ui| {
                        full_path_label(ui, path);
                    });
                if ui.button("复制完整路径").clicked() {
                    ctx.copy_text(path.to_string_lossy().into_owned());
                }
            });
        if !open {
            self.path_details = None;
        }
    }

    fn scope(&self) -> Scope {
        self.scope.unwrap_or(Scope::Home)
    }

    fn sort(&self) -> Sort {
        self.sort.unwrap_or(Sort::Size)
    }

    fn roots(&self) -> Vec<PathBuf> {
        match self.scope() {
            Scope::Home => rules::home_roots(),
            Scope::FullDisk => rules::full_disk_roots(),
            #[cfg(windows)]
            Scope::Drives => rules::drive_roots()
                .into_iter()
                .filter(|drive| self.selected_drives.contains(drive))
                .collect(),
            Scope::Custom => self.custom_roots.clone(),
        }
    }

    fn busy(&self) -> bool {
        self.scan.is_some() || self.deleting.is_some()
    }

    #[cfg(windows)]
    fn drive_picker(&mut self, ui: &mut egui::Ui) {
        let drives = rules::drive_roots();
        self.selected_drives.retain(|drive| drives.contains(drive));
        let label = if drives.is_empty() {
            "没有可用盘符".to_owned()
        } else if self.selected_drives.is_empty() {
            "选择盘符（可多选）".to_owned()
        } else {
            format!("已选 {} 个盘符", self.selected_drives.len())
        };
        egui::ComboBox::from_id_salt("drive-picker")
            .selected_text(label)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show_ui(ui, |ui| {
                for drive in drives {
                    let mut checked = self.selected_drives.contains(&drive);
                    if ui
                        .checkbox(&mut checked, drive.display().to_string())
                        .changed()
                    {
                        if checked {
                            self.selected_drives.insert(drive);
                        } else {
                            self.selected_drives.remove(&drive);
                        }
                    }
                }
            });
    }

    fn add_custom_root(&mut self) {
        let text = self.custom_input.trim();
        if text.is_empty() {
            return;
        }
        let path = PathBuf::from(text);
        if !path.is_absolute() {
            self.scan_error = Some("请输入目录的绝对路径".into());
            return;
        }
        if !path.is_dir() {
            self.scan_error = Some(format!("不是目录：{text}"));
            return;
        }
        if !self.custom_roots.contains(&path) {
            self.custom_roots.push(path);
        }
        self.custom_input.clear();
        self.scan_error = None;
    }

    fn start_scan(&mut self) {
        if self.busy() {
            return;
        }
        let roots = self.roots();
        if roots.is_empty() {
            self.scan_error = Some("没有可扫描的位置，请检查扫描范围".into());
            return;
        }
        self.result = None;
        self.selected.clear();
        self.visible.clear();
        self.category_filter = None;
        self.confirm = None;
        self.report = None;
        self.last_delete_mode = None;
        self.scan_error = None;

        let progress = Arc::new(ScanProgress::default());
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let (worker_progress, worker_cancel) = (Arc::clone(&progress), Arc::clone(&cancel));
        let mut options = ScanOptions::new(roots);
        #[cfg(windows)]
        {
            options.known_on_selected_drives_only = self.scope() == Scope::Drives;
        }
        if debug::automation_root().is_some() {
            // 自动化测试只扫指定的目录，不带上真实的全局缓存
            options.include_known = false;
        }
        thread::spawn(move || {
            let _ = tx.send(scanner::scan(&options, &worker_progress, &worker_cancel));
        });
        self.scan = Some(ScanJob {
            rx,
            progress,
            cancel,
            started: Instant::now(),
        });
    }

    fn start_delete(&mut self, items: Vec<usize>, mode: DeleteMode) {
        let Some(result) = &self.result else { return };
        let items: Vec<DeleteItem> = items
            .iter()
            .filter_map(|i| result.candidates.get(*i))
            .map(|c| DeleteItem {
                path: c.path.clone(),
                size: c.size,
            })
            .collect();
        if items.is_empty() {
            return;
        }
        let allowed: HashSet<PathBuf> = result.candidates.iter().map(|c| c.path.clone()).collect();

        let progress = Arc::new(DeleteProgress::default());
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let (worker_progress, worker_cancel) = (Arc::clone(&progress), Arc::clone(&cancel));
        thread::spawn(move || {
            let rules = RuleSet::detect();
            let _ = tx.send(delete::delete_items(
                &items,
                &allowed,
                &rules,
                &worker_progress,
                &worker_cancel,
                mode,
            ));
        });
        self.deleting = Some(DeleteJob {
            rx,
            progress,
            cancel,
            mode,
        });
    }

    /// 收取后台线程的结果。运行期间请求定时重绘。
    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(job) = &self.scan {
            match job.rx.try_recv() {
                Ok(result) => {
                    self.scan = None;
                    self.result = Some(result);
                    self.visible_dirty = true;
                    match self.automation.take() {
                        Some(Automation::ScanSafe) => self.select_safe(),
                        Some(Automation::ScanConfirm) => {
                            self.select_safe();
                            self.open_confirm();
                        }
                        Some(Automation::ScanDelete) => {
                            self.select_safe();
                            self.open_confirm();
                            self.auto_confirm = true;
                        }
                        _ => {}
                    }
                }
                Err(TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(120)),
                Err(TryRecvError::Disconnected) => {
                    self.scan = None;
                    self.automation = None;
                    self.scan_error = Some("扫描线程意外退出".into());
                }
            }
        }
        if let Some(job) = &self.deleting {
            let mode = job.mode;
            match job.rx.try_recv() {
                Ok(report) => {
                    self.deleting = None;
                    self.apply_report(&report);
                    if let Err(error) = log::record(&report, mode) {
                        self.history_error = Some(format!("写入操作日志失败：{error}"));
                    }
                    self.last_delete_mode = Some(mode);
                    self.report = Some(report);
                    self.reload_history();
                }
                Err(TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(120)),
                Err(TryRecvError::Disconnected) => {
                    self.deleting = None;
                    self.scan_error = Some("删除线程意外退出".into());
                }
            }
        }
    }

    /// 删除完成后：成功的从列表里移除，失败的保留但取消勾选。
    fn apply_report(&mut self, report: &DeleteReport) {
        let removed: HashSet<&Path> = report
            .outcomes
            .iter()
            .filter(|o| o.result.is_ok())
            .map(|o| o.path.as_path())
            .collect();
        if let Some(result) = &mut self.result {
            result
                .candidates
                .retain(|c| !removed.contains(c.path.as_path()));
        }
        for outcome in report.outcomes.iter().filter(|o| o.result.is_err()) {
            self.selected.remove(&outcome.path);
        }
        self.visible_dirty = true;
    }

    /// 打开操作日志窗口，并从磁盘重新加载历史。
    fn open_history(&mut self) {
        self.reload_history();
        self.show_history = true;
    }

    fn reload_history(&mut self) {
        match log::history_file() {
            Some(path) => match log::load_from(&path) {
                Ok(entries) => {
                    self.history = entries;
                    self.history_error = None;
                }
                Err(error) => {
                    self.history_error = Some(format!("读取操作日志失败：{error}"));
                }
            },
            None => {
                self.history_error = Some("找不到操作日志的存储位置".into());
            }
        }
    }

    fn rebuild_visible(&mut self) {
        self.visible_dirty = false;
        let Some(result) = &self.result else {
            self.visible.clear();
            return;
        };
        let query = self.search.trim().to_lowercase();
        let filter = self.category_filter;
        let matches = |i: usize| {
            let c = &result.candidates[i];
            filter.is_none_or(|cat| c.rule.category == cat)
                && (query.is_empty() || c.path.to_string_lossy().to_lowercase().contains(&query))
        };

        // 树形顺序：顶层按当前排序方式排列，每个父目录后面紧跟它的子孙。
        // 被筛选掉的父目录不会把子目录一起藏起来——子目录仍然显示，并保留缩进层级。
        let order = |a: &usize, b: &usize| match self.sort() {
            Sort::Size => result.candidates[*b]
                .size
                .cmp(&result.candidates[*a].size)
                .then_with(|| result.candidates[*a].path.cmp(&result.candidates[*b].path)),
            Sort::Path => result.candidates[*a].path.cmp(&result.candidates[*b].path),
        };

        let mut roots: Vec<usize> = result.top_level().collect();
        roots.sort_by(order);
        let mut visible = Vec::with_capacity(result.candidates.len());
        for root in roots {
            let mut stack = vec![root];
            while let Some(index) = stack.pop() {
                if matches(index) {
                    visible.push(index);
                }
                let mut children = result.children_index[index].clone();
                children.sort_by(order);
                stack.extend(children.into_iter().rev());
            }
        }
        self.visible = visible;
    }

    /// 勾选 / 取消一个候选：父目录连带它的全部子孙一起处理。
    fn set_selected(&mut self, index: usize, checked: bool) {
        let Some(result) = &self.result else { return };
        let mut affected = vec![index];
        affected.extend(result.descendants(index));
        for i in affected {
            let Some(c) = result.candidates.get(i) else {
                continue;
            };
            // 「仅统计」条目永远不进入选择集
            if !c.rule.risk.selectable() {
                self.selected.remove(&c.path);
                continue;
            }
            if checked {
                self.selected.insert(c.path.clone());
            } else {
                self.selected.remove(&c.path);
            }
        }
    }

    /// 已选项目：`(勾选行数, 实际会释放的空间)`。
    /// 父子同时被勾选时，子目录已经包含在父目录里，空间只算一次。
    fn selection_stats(&self) -> (usize, u64) {
        let Some(result) = &self.result else {
            return (0, 0);
        };
        let mut count = 0;
        let mut size = 0;
        for (i, c) in result.candidates.iter().enumerate() {
            if !self.selected.contains(&c.path) {
                continue;
            }
            count += 1;
            let covered_by_parent = result
                .parent_index
                .get(i)
                .copied()
                .flatten()
                .is_some_and(|parent| self.selected.contains(&result.candidates[parent].path));
            if !covered_by_parent {
                size += c.size;
            }
        }
        (count, size)
    }

    fn open_confirm(&mut self) {
        let Some(result) = &self.result else { return };
        let items: Vec<usize> = result
            .candidates
            .iter()
            .enumerate()
            .filter(|(_, c)| self.selected.contains(&c.path) && c.rule.risk.selectable())
            .map(|(i, _)| i)
            .collect();
        let need_ack = items
            .iter()
            .any(|i| result.candidates[*i].rule.risk == Risk::Caution);

        // 父目录被勾选时，它内部的子候选无论勾没勾都会被一起删掉
        let mut total = 0;
        let mut nested_selected = 0;
        let mut nested_unselected = 0;
        for (i, c) in result.candidates.iter().enumerate() {
            let inside_selected_parent = result
                .parent_index
                .get(i)
                .copied()
                .flatten()
                .is_some_and(|parent| self.selected.contains(&result.candidates[parent].path));
            let selected = self.selected.contains(&c.path);
            match (selected, inside_selected_parent) {
                (true, false) => total += c.size,
                (true, true) => nested_selected += 1,
                (false, true) => nested_unselected += 1,
                (false, false) => {}
            }
        }

        self.confirm = Some(Confirm {
            items,
            need_ack,
            acknowledged: false,
            total,
            nested_selected,
            nested_unselected,
        });
    }

    fn select_visible(&mut self) {
        let visible = self.visible.clone();
        for i in visible {
            self.set_selected(i, true);
        }
    }

    fn select_safe(&mut self) {
        if let Some(result) = &self.result {
            for c in result
                .candidates
                .iter()
                .filter(|c| c.rule.risk == Risk::Safe)
            {
                self.selected.insert(c.path.clone());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 绘制
// ---------------------------------------------------------------------------

fn category_color(category: Category) -> Color32 {
    match category {
        Category::Rust => Color32::from_rgb(0xE0, 0x7A, 0x5F),
        Category::Node => Color32::from_rgb(0x7A, 0xC7, 0x4F),
        Category::Python => Color32::from_rgb(0x5B, 0x9B, 0xE0),
        Category::Java => Color32::from_rgb(0xE0, 0x9F, 0x3F),
        Category::Go => Color32::from_rgb(0x5F, 0xC9, 0xC9),
        Category::Native => Color32::from_rgb(0xB0, 0x8F, 0xE0),
        Category::DotNet => Color32::from_rgb(0x9B, 0x7F, 0xE0),
        Category::Apple => Color32::from_rgb(0xA8, 0xB4, 0xC0),
        Category::Mobile => Color32::from_rgb(0xE0, 0x7A, 0xB0),
        Category::Ide => Color32::from_rgb(0x8F, 0xA8, 0xC8),
        Category::Browser => Color32::from_rgb(0xE0, 0xC0, 0x5F),
        Category::Docker => Color32::from_rgb(0x5F, 0xA8, 0xE0),
        Category::Ai => Color32::from_rgb(0xE0, 0x6F, 0x9F),
        Category::AiAgent => Color32::from_rgb(0x7F, 0xD0, 0xB0),
        Category::Installer => Color32::from_rgb(0xE0, 0xA8, 0x7F),
        Category::AppCache => Color32::from_rgb(0x9A, 0xA5, 0xB0),
        Category::Temp => Color32::from_rgb(0xC8, 0xA0, 0x7F),
        Category::Logs => Color32::from_rgb(0xA8, 0xA8, 0xA8),
        Category::Build => Color32::from_rgb(0xC8, 0xB0, 0x7F),
        Category::Other => Color32::from_rgb(0xB8, 0xB8, 0xB8),
    }
}

fn risk_color(risk: Risk) -> Color32 {
    match risk {
        Risk::Safe => COLOR_SAFE,
        Risk::Caution => COLOR_CAUTION,
        Risk::Review => COLOR_REVIEW,
    }
}

fn history_mode_text(mode: DeleteMode) -> &'static str {
    match mode {
        DeleteMode::Trash => "回收站",
        DeleteMode::Permanent => "永久删除",
    }
}

fn history_mode_color(mode: DeleteMode) -> Color32 {
    match mode {
        DeleteMode::Trash => COLOR_SAFE,
        DeleteMode::Permanent => COLOR_DANGER,
    }
}

/// Show the absolute path without home-directory abbreviation or ellipsis.
fn full_path_label(ui: &mut egui::Ui, path: &Path) {
    ui.add(
        egui::Label::new(RichText::new(path.to_string_lossy()).monospace().size(14.0))
            .wrap()
            .selectable(true),
    );
}

fn path_column_width(available: f32, spacing: f32) -> f32 {
    (available - COL_CHECK - COL_CATEGORY - COL_RISK - COL_FILES - COL_SIZE - spacing * 5.0)
        .max(160.0)
}

/// 每一级缩进的宽度。
const INDENT: f32 = 18.0;

/// 画一行需要的层级与勾选状态。
struct RowState {
    /// 层级：0 表示顶层。
    depth: usize,
    /// 直接子候选数量。
    child_count: usize,
    checked: bool,
}

fn draw_row(
    ui: &mut egui::Ui,
    candidate: &Candidate,
    state: RowState,
    on_toggle: &mut dyn FnMut(bool),
    path_width: f32,
    path_details: &mut Option<PathBuf>,
) {
    let RowState {
        depth,
        child_count,
        checked,
    } = state;
    ui.horizontal(|ui| {
        // 「仅统计」条目（会话历史）不可勾选：灰显，删除校验还会再拒一次
        let selectable = candidate.rule.risk.selectable();
        let mut state = checked;
        let response = ui
            .add_enabled_ui(selectable, |ui| {
                ui.add_sized([COL_CHECK, ROW_HEIGHT], egui::Checkbox::new(&mut state, ""))
            })
            .inner;
        if !selectable {
            response.on_hover_text("仅统计：会话历史删除后无法恢复，本工具不提供清理");
        } else if response.changed() {
            // 勾选 / 取消父目录会连带它的全部子孙
            on_toggle(state);
        }

        let name = candidate
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| display_path(&candidate.path));
        let full_path = candidate.path.to_string_lossy().into_owned();
        // 子目录挂在父目录下面：缩进 + 「└」前缀
        let indent = depth as f32 * INDENT;
        let prefix = if depth > 0 { "└ " } else { "" };
        let label = if child_count > 0 {
            format!("{prefix}{name}  ▾ {child_count} 项子目录")
        } else {
            format!("{prefix}{name}")
        };

        // Keep virtualized rows compact; clicking the path opens a wrapped full view.
        let name_cell = ui.vertical(|ui| {
            ui.horizontal(|ui| {
                if indent > 0.0 {
                    ui.add_space(indent);
                }
                cell(
                    ui,
                    (path_width - indent).max(60.0),
                    18.0,
                    if selectable {
                        RichText::new(label).strong()
                    } else {
                        RichText::new(label).strong().color(COLOR_REVIEW)
                    },
                    Align::Min,
                );
            });
            ui.horizontal(|ui| {
                if indent > 0.0 {
                    ui.add_space(indent);
                }
                let response = fixed_cell(
                    ui,
                    (path_width - indent).max(60.0),
                    22.0,
                    egui::Label::new(if selectable {
                        RichText::new(&full_path).monospace().size(14.0)
                    } else {
                        RichText::new(&full_path)
                            .monospace()
                            .size(14.0)
                            .color(COLOR_REVIEW)
                    })
                    .truncate()
                    .sense(Sense::click()),
                );
                if response.clicked() {
                    *path_details = Some(candidate.path.clone());
                }
                response.on_hover_cursor(egui::CursorIcon::PointingHand);
            });
        });
        name_cell.response.on_hover_text(format!(
            "{}\n点击路径查看完整内容并复制\n{}（{} 个文件）{}",
            full_path,
            candidate.rule.desc,
            candidate.files,
            if child_count > 0 {
                format!("\n勾选本项会连带勾选它的 {child_count} 项子目录")
            } else {
                String::new()
            }
        ));

        cell(
            ui,
            COL_CATEGORY,
            ROW_HEIGHT,
            RichText::new(candidate.rule.category.name())
                .color(category_color(candidate.rule.category)),
            Align::Min,
        );
        cell(
            ui,
            COL_RISK,
            ROW_HEIGHT,
            RichText::new(candidate.rule.risk.name()).color(risk_color(candidate.rule.risk)),
            Align::Min,
        )
        .on_hover_text(candidate.rule.risk.hint());
        cell(
            ui,
            COL_FILES,
            ROW_HEIGHT,
            RichText::new(candidate.files.to_string()).weak(),
            Align::Max,
        );
        cell(
            ui,
            COL_SIZE,
            ROW_HEIGHT,
            RichText::new(format_size(candidate.size)).strong(),
            Align::Max,
        );
    });
}

/// 把一个控件放进固定宽度的单元格：宽度不随内容变化，过长时由控件自己截断。
///
/// 做法是先放控件，再用一块不可见的空白把单元格撑到指定宽度，
/// 这样每一行的各列才能对齐（`add_sized` 会把内容居中，不适合表格）。
fn fixed_cell(
    ui: &mut egui::Ui,
    width: f32,
    height: f32,
    widget: impl egui::Widget,
) -> egui::Response {
    let spacing = ui.spacing().item_spacing.x;
    let layout = Layout::left_to_right(Align::Center);
    ui.allocate_ui_with_layout(Vec2::new(width, height), layout, |ui| {
        let response = ui.add(widget);
        let rest = width - response.rect.width() - spacing;
        if rest > 0.0 {
            ui.allocate_exact_size(Vec2::new(rest, 0.0), Sense::hover());
        }
        response
    })
    .inner
}

/// 固定宽度的文字单元格，文字按 `align` 对齐。
fn cell(
    ui: &mut egui::Ui,
    width: f32,
    height: f32,
    text: RichText,
    align: Align,
) -> egui::Response {
    fixed_cell(
        ui,
        width,
        height,
        egui::Label::new(text).truncate().halign(align),
    )
}

/// 表头单元格，点击后返回 true。
fn header_cell(ui: &mut egui::Ui, width: f32, text: &str, active: bool, align: Align) -> bool {
    let text = if active {
        format!("{text} ▼")
    } else {
        text.to_string()
    };
    fixed_cell(
        ui,
        width,
        22.0,
        egui::Label::new(RichText::new(text).strong())
            .halign(align)
            .sense(Sense::click()),
    )
    .clicked()
}

impl App {
    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.heading("Clear Dev Disk");
            ui.label(RichText::new("开发者缓存 / 依赖 / 临时文件清理").weak());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("操作日志").clicked() {
                    self.open_history();
                }
                ui.label(
                    RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                        .small()
                        .weak(),
                );
            });
        });
        ui.add_space(2.0);

        let busy = self.busy();
        ui.horizontal(|ui| {
            ui.label("扫描范围");
            let mut scope = self.scope();
            ui.selectable_value(&mut scope, Scope::Home, "主目录");
            ui.selectable_value(&mut scope, Scope::FullDisk, "整盘");
            #[cfg(windows)]
            ui.selectable_value(&mut scope, Scope::Drives, "指定盘符");
            ui.selectable_value(&mut scope, Scope::Custom, "自定义");
            if scope != self.scope() {
                self.scope = Some(scope);
            }
            ui.add_space(8.0);
            #[cfg(windows)]
            if self.scope() == Scope::Drives {
                ui.add_enabled_ui(!busy, |ui| self.drive_picker(ui));
                return;
            }
            if self.scope() == Scope::Custom {
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut self.custom_input)
                        .hint_text("目录的绝对路径")
                        .desired_width(280.0),
                );
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (ui.add_enabled(!busy, egui::Button::new("添加")).clicked() || enter) && !busy
                {
                    self.add_custom_root();
                }
            } else {
                ui.label(
                    RichText::new("已知的全局缓存目录与系统临时目录始终会被扫描")
                        .small()
                        .weak(),
                );
            }
        });

        if self.scope() == Scope::Custom && !self.custom_roots.is_empty() {
            let mut remove = None;
            ui.horizontal_wrapped(|ui| {
                for (i, root) in self.custom_roots.iter().enumerate() {
                    ui.group(|ui| {
                        ui.label(display_path(root));
                        if ui.small_button("×").clicked() {
                            remove = Some(i);
                        }
                    });
                }
            });
            if let Some(i) = remove {
                self.custom_roots.remove(i);
            }
        }

        ui.horizontal(|ui| {
            if let Some(job) = &self.scan {
                if ui.button("停止").clicked() {
                    job.cancel.store(true, Ordering::Relaxed);
                }
                ui.add(egui::Spinner::new());
                ui.label(format!(
                    "正在扫描：{} 个目录，发现 {} 项 / {}，已用时 {:.0} 秒",
                    job.progress.dirs.load(Ordering::Relaxed),
                    job.progress.items.load(Ordering::Relaxed),
                    format_size(job.progress.bytes.load(Ordering::Relaxed)),
                    job.started.elapsed().as_secs_f64()
                ));
            } else {
                let has_roots = match self.scope() {
                    Scope::FullDisk => true,
                    Scope::Home => !rules::home_roots().is_empty(),
                    Scope::Custom => !self.custom_roots.is_empty(),
                    #[cfg(windows)]
                    Scope::Drives => !self.selected_drives.is_empty(),
                };
                let can_scan = self.deleting.is_none() && has_roots;
                if ui
                    .add_enabled(can_scan, egui::Button::new("开始扫描"))
                    .clicked()
                {
                    self.start_scan();
                }
                if let Some(result) = &self.result {
                    ui.label(format!(
                        "发现 {} 项，共 {}（其中安全项 {}）",
                        result.candidates.len(),
                        format_size(result.total_size()),
                        format_size(result.safe_size())
                    ));
                    if result.errors > 0 {
                        ui.label(
                            RichText::new(format!("{} 个位置访问失败", result.errors))
                                .weak(),
                        )
                        .on_hover_text("没有权限读取的目录会被跳过；macOS 上可以在「隐私与安全性」里授予完全磁盘访问权限");
                    }
                    if result.cancelled {
                        ui.colored_label(COLOR_CAUTION, "扫描已中断，结果不完整");
                    }
                }
            }
            if let Some(error) = &self.scan_error {
                ui.colored_label(COLOR_DANGER, error);
            }
        });
        ui.add_space(6.0);
    }

    fn category_panel(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.strong("分类");
        ui.separator();

        let Some(result) = &self.result else {
            ui.label(RichText::new("扫描完成后在这里显示分类汇总").weak());
            return;
        };

        let mut totals: HashMap<Category, (usize, u64)> = HashMap::new();
        for (i, c) in result.candidates.iter().enumerate() {
            let entry = totals.entry(c.rule.category).or_default();
            entry.0 += 1;
            // 父子同时是候选时只算父目录，避免分类汇总重复统计
            if result.parent_index[i].is_none() {
                entry.1 += c.size;
            }
        }
        let mut cats: Vec<(Category, usize, u64)> = totals
            .into_iter()
            .map(|(cat, (count, size))| (cat, count, size))
            .collect();
        cats.sort_by_key(|entry| std::cmp::Reverse(entry.2));
        let total = result.total_size().max(1);
        let total_count = result.candidates.len();

        let mut filter = self.category_filter;
        // 留出底部图例的位置
        let list_height = (ui.available_height() - 52.0).max(80.0);
        egui::ScrollArea::vertical()
            .max_height(list_height)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if ui
                    .selectable_label(filter.is_none(), format!("全部（{total_count} 项）"))
                    .clicked()
                {
                    filter = None;
                }
                ui.add_space(2.0);
                for (cat, count, size) in cats {
                    ui.horizontal(|ui| {
                        let response = ui.selectable_label(
                            filter == Some(cat),
                            RichText::new(cat.name()).color(category_color(cat)),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(RichText::new(format_size(size)).small());
                        });
                        if response.clicked() {
                            filter = if filter == Some(cat) { None } else { Some(cat) };
                        }
                    });
                    ui.add(
                        egui::ProgressBar::new(size as f32 / total as f32)
                            .desired_width(ui.available_width())
                            .fill(category_color(cat))
                            .text(format!("{count} 项")),
                    );
                    ui.add_space(2.0);
                }
            });
        if filter != self.category_filter {
            self.category_filter = filter;
            self.visible_dirty = true;
        }

        ui.separator();
        ui.label(
            RichText::new("安全：缓存，会自动重新生成")
                .small()
                .color(COLOR_SAFE),
        );
        ui.label(
            RichText::new("谨慎：需重新下载或重新构建")
                .small()
                .color(COLOR_CAUTION),
        );
        ui.label(
            RichText::new("　　　或可能有程序正在使用")
                .small()
                .color(COLOR_CAUTION),
        );
        ui.label(
            RichText::new("仅统计：会话历史，不可清理")
                .small()
                .color(COLOR_REVIEW),
        );
    }

    fn table_panel(&mut self, ui: &mut egui::Ui) {
        if self.result.is_none() {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.3);
                ui.heading("选择扫描范围，然后点击「开始扫描」");
                ui.add_space(8.0);
                ui.label("主目录：扫描项目与缓存，最快");
                ui.label("整盘：扫描所有磁盘；macOS 上部分系统目录需要「完全磁盘访问权限」");
                ui.label("只会列出缓存、依赖、构建产物与临时文件，源代码与文档不会被列出");
            });
            return;
        }

        if self.visible_dirty {
            self.rebuild_visible();
        }
        let sort = self.sort();
        let total_count = self.result.as_ref().map_or(0, |r| r.candidates.len());

        ui.horizontal(|ui| {
            ui.label("过滤");
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("按路径筛选")
                    .desired_width(260.0),
            );
            if edit.changed() {
                self.visible_dirty = true;
            }
            if !self.search.is_empty() && ui.button("清除").clicked() {
                self.search.clear();
                self.visible_dirty = true;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(format!("显示 {} / {} 项", self.visible.len(), total_count))
                        .weak(),
                );
            });
        });

        let spacing = ui.spacing().item_spacing.x;
        let path_width = path_column_width(ui.available_width(), spacing);
        ui.horizontal(|ui| {
            let candidates = self
                .result
                .as_ref()
                .map_or(&[][..], |r| r.candidates.as_slice());
            // 只要还有可勾选的行没选，就显示为未全选
            let selectable_visible: Vec<usize> = self
                .visible
                .iter()
                .copied()
                .filter(|i| candidates[*i].rule.risk.selectable())
                .collect();
            let mut all = !selectable_visible.is_empty()
                && selectable_visible
                    .iter()
                    .all(|i| self.selected.contains(&candidates[*i].path));
            if ui
                .add_sized([COL_CHECK, 22.0], egui::Checkbox::new(&mut all, ""))
                .changed()
            {
                let visible = self.visible.clone();
                for i in visible {
                    self.set_selected(i, all);
                }
            }
            if header_cell(
                ui,
                path_width,
                "名称 / 路径",
                sort == Sort::Path,
                Align::Min,
            ) {
                self.sort = Some(Sort::Path);
                self.visible_dirty = true;
            }
            cell(
                ui,
                COL_CATEGORY,
                22.0,
                RichText::new("分类").strong(),
                Align::Min,
            );
            cell(
                ui,
                COL_RISK,
                22.0,
                RichText::new("风险").strong(),
                Align::Min,
            );
            cell(
                ui,
                COL_FILES,
                22.0,
                RichText::new("文件数").strong(),
                Align::Max,
            );
            if header_cell(ui, COL_SIZE, "占用空间", sort == Sort::Size, Align::Max) {
                self.sort = Some(Sort::Size);
                self.visible_dirty = true;
            }
        });
        ui.separator();

        if self.visible.is_empty() {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                if total_count == 0 {
                    ui.label("没有找到可清理的内容");
                } else {
                    ui.label("没有符合筛选条件的项目");
                }
            });
            return;
        }

        let Some(result) = &self.result else { return };
        let candidates = &result.candidates;
        let visible = &self.visible;
        let selected = &mut self.selected;
        let path_details = &mut self.path_details;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show_rows(ui, ROW_HEIGHT, visible.len(), |ui, range| {
                for i in range {
                    let index = visible[i];
                    let checked = selected.contains(&candidates[index].path);
                    // 勾选父目录连带子孙：这里直接按候选下标展开
                    let descendants = result.descendants(index);
                    let mut on_toggle = |state: bool| {
                        for j in std::iter::once(index).chain(descendants.iter().copied()) {
                            let c = &candidates[j];
                            if !c.rule.risk.selectable() {
                                selected.remove(&c.path);
                            } else if state {
                                selected.insert(c.path.clone());
                            } else {
                                selected.remove(&c.path);
                            }
                        }
                    };
                    draw_row(
                        ui,
                        &candidates[index],
                        RowState {
                            depth: result.depth(index),
                            child_count: result.children_index[index].len(),
                            checked,
                        },
                        &mut on_toggle,
                        path_width,
                        path_details,
                    );
                }
            });
    }

    fn bottom_bar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        let (count, size) = self.selection_stats();
        let busy = self.busy();
        let has_result = self.result.is_some();
        ui.horizontal(|ui| {
            ui.strong(format!("已选 {count} 项，{}", format_size(size)));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let delete_button =
                    egui::Button::new(RichText::new("清理所选…").color(Color32::WHITE))
                        .fill(COLOR_DANGER);
                if ui.add_enabled(!busy && count > 0, delete_button).clicked() {
                    self.open_confirm();
                }
                if ui
                    .add_enabled(!busy && count > 0, egui::Button::new("清空选择"))
                    .clicked()
                {
                    self.selected.clear();
                }
                if ui
                    .add_enabled(!busy && has_result, egui::Button::new("全选当前列表"))
                    .clicked()
                {
                    self.select_visible();
                }
                if ui
                    .add_enabled(!busy && has_result, egui::Button::new("全选安全项"))
                    .clicked()
                {
                    self.select_safe();
                }
            });
        });
        ui.add_space(6.0);
    }

    /// 二次确认：点「清理所选…」之后，在这个对话框里选择「移到回收站」或「直接删除」。
    fn confirm_modal(&mut self, ctx: &egui::Context) {
        let Some(confirm) = &mut self.confirm else {
            return;
        };
        let Some(result) = &self.result else {
            self.confirm = None;
            return;
        };
        let items = &confirm.items;
        let total = confirm.total;
        let caution = items
            .iter()
            .filter_map(|i| result.candidates.get(*i))
            .filter(|c| c.rule.risk == Risk::Caution)
            .count();

        let mut choice = None;
        let response = egui::Modal::new(Id::unique("confirm-delete")).show(ctx, |ui| {
            ui.set_width(760.0);
            ui.heading("清理所选项目");
            ui.label(format!(
                "即将清理以下 {} 项内容，共 {}。",
                items.len(),
                format_size(total)
            ));
            if confirm.nested_selected > 0 {
                ui.label(
                    RichText::new(format!(
                        "其中 {} 项已经包含在所选父目录里，空间只算一次。",
                        confirm.nested_selected
                    ))
                    .small()
                    .weak(),
                );
            }
            if confirm.nested_unselected > 0 {
                ui.colored_label(
                    COLOR_CAUTION,
                    format!(
                        "另有 {} 项子目录没有勾选，但位于所选目录内部，删除父目录时会一并删除。",
                        confirm.nested_unselected
                    ),
                );
            }
            ui.label(
                RichText::new("移到回收站可恢复；直接删除为永久删除，无法恢复。")
                    .small()
                    .weak(),
            );
            ui.add_space(4.0);

            egui::ScrollArea::vertical()
                .max_height(260.0)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for &index in items {
                        if let Some(c) = result.candidates.get(index) {
                            ui.horizontal(|ui| {
                                ui.add_sized(
                                    [COL_SIZE, 20.0],
                                    egui::Label::new(RichText::new(format_size(c.size)).strong()),
                                );
                                ui.add_sized(
                                    [COL_RISK, 20.0],
                                    egui::Label::new(RichText::new(c.rule.risk.name()).color(risk_color(c.rule.risk))),
                                );
                            });
                            full_path_label(ui, &c.path);
                            if ui.small_button("复制路径").clicked() {
                                ui.ctx().copy_text(c.path.to_string_lossy().into_owned());
                            }
                            ui.separator();
                        }
                    }
                });
            ui.add_space(4.0);

            if caution > 0 {
                ui.colored_label(
                    COLOR_CAUTION,
                    format!("其中 {caution} 项为「谨慎」级别：删除后需要重新下载 / 重新构建，或可能有程序正在使用。"),
                );
                ui.checkbox(&mut confirm.acknowledged, "我已确认这些内容可以删除");
            } else {
                ui.colored_label(COLOR_SAFE, "所选内容全部为「安全」级别的缓存，删除后会自动重新生成。");
            }

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let permanent = egui::Button::new(RichText::new("直接删除").color(Color32::WHITE))
                        .fill(COLOR_DANGER);
                    if ui
                        .add_enabled(!confirm.need_ack || confirm.acknowledged, permanent)
                        .clicked()
                    {
                        choice = Some(ConfirmChoice::Permanent);
                    }
                    if ui.button("移到回收站").clicked() {
                        choice = Some(ConfirmChoice::Trash);
                    }
                    if ui.button("取消").clicked() {
                        choice = Some(ConfirmChoice::Cancel);
                    }
                });
            });
        });
        // 点击对话框外面或按 Esc 都视为取消
        if response.should_close() {
            choice = Some(ConfirmChoice::Cancel);
        }
        if std::mem::take(&mut self.auto_confirm) && !confirm.need_ack {
            choice = Some(ConfirmChoice::Permanent);
        }

        match choice {
            Some(ConfirmChoice::Trash) => {
                let items = std::mem::take(&mut confirm.items);
                self.confirm = None;
                self.start_delete(items, DeleteMode::Trash);
            }
            Some(ConfirmChoice::Permanent) => {
                let items = std::mem::take(&mut confirm.items);
                self.confirm = None;
                self.start_delete(items, DeleteMode::Permanent);
            }
            Some(ConfirmChoice::Cancel) => self.confirm = None,
            None => {}
        }
    }

    fn delete_modal(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.deleting else { return };
        let mut stop = false;
        egui::Modal::new(Id::unique("deleting")).show(ctx, |ui| {
            ui.set_min_width(420.0);
            ui.heading("正在清理");
            let done = job.progress.done.load(Ordering::Relaxed);
            let total = job.progress.total.load(Ordering::Relaxed).max(1);
            ui.add(
                egui::ProgressBar::new(done as f32 / total as f32)
                    .text(format!("{done} / {total}")),
            );
            ui.label(format!(
                "已释放 {}",
                format_size(job.progress.freed.load(Ordering::Relaxed))
            ));
            ui.add_space(4.0);
            if ui.button("停止").clicked() {
                stop = true;
            }
        });
        if stop {
            job.cancel.store(true, Ordering::Relaxed);
        }
    }

    fn report_modal(&mut self, ctx: &egui::Context) {
        let Some(report) = &self.report else { return };
        let failures: Vec<_> = report.failures().collect();
        let mut close = false;
        let response = egui::Modal::new(Id::unique("delete-report")).show(ctx, |ui| {
            ui.set_min_width(560.0);
            ui.heading(if failures.is_empty() {
                "清理完成"
            } else {
                "清理完成（部分失败）"
            });
            ui.label(format!(
                "成功清理 {} 项，释放 {}。",
                report.deleted(),
                format_size(report.freed())
            ));
            if let Some(mode) = self.last_delete_mode {
                ui.label(
                    RichText::new(format!("方式：{}", mode.name()))
                        .small()
                        .weak(),
                );
            }
            if report.cancelled {
                ui.colored_label(COLOR_CAUTION, "已停止，剩余项目未处理。");
            }
            if !failures.is_empty() {
                ui.add_space(4.0);
                ui.label(format!("{} 项失败：", failures.len()));
                egui::ScrollArea::vertical()
                    .max_height(220.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for outcome in &failures {
                            ui.label(RichText::new(display_path(&outcome.path)).strong());
                            if let Err(error) = &outcome.result {
                                ui.label(RichText::new(error).small().color(COLOR_CAUTION));
                            }
                            ui.add_space(2.0);
                        }
                    });
            }
            ui.add_space(6.0);
            if ui.button("确定").clicked() {
                close = true;
            }
        });
        if close || response.should_close() {
            self.report = None;
        }
    }

    /// 操作日志窗口：列出历史清理记录，最新的在最上面。
    fn history_window(&mut self, ctx: &egui::Context) {
        if !self.show_history {
            return;
        }
        let mut open = true;
        egui::Window::new("操作日志")
            .id(Id::unique("history"))
            .open(&mut open)
            .default_width(720.0)
            .resizable(true)
            .show(ctx, |ui| {
                if let Some(path) = log::history_file() {
                    ui.label(
                        RichText::new(format!("日志文件：{}", display_path(&path)))
                            .small()
                            .weak(),
                    );
                }
                if let Some(error) = &self.history_error {
                    ui.colored_label(COLOR_CAUTION, error);
                }
                ui.horizontal(|ui| {
                    if let Some(dir) = log::history_dir() {
                        if ui.button("打开日志目录").clicked() {
                            if let Err(error) = open_in_file_manager(&dir) {
                                self.history_error = Some(format!("打开日志目录失败：{error}"));
                            }
                        }
                    }
                    if !self.history.is_empty() {
                        let label = if self.clear_log_armed {
                            "再次点击确认清空"
                        } else {
                            "清空日志"
                        };
                        if ui.button(label).clicked() {
                            if self.clear_log_armed {
                                self.clear_log_armed = false;
                                if let Some(path) = log::history_file() {
                                    if let Err(error) = log::clear(&path) {
                                        self.history_error = Some(format!("清空日志失败：{error}"));
                                    }
                                }
                                self.reload_history();
                            } else {
                                self.clear_log_armed = true;
                            }
                        }
                    }
                });
                ui.separator();
                if self.history.is_empty() {
                    ui.label("还没有清理记录。");
                } else {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            for entry in self.history.iter().rev() {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(entry.time_text()).monospace().small().weak(),
                                    );
                                    ui.label(
                                        RichText::new(history_mode_text(entry.mode))
                                            .small()
                                            .color(history_mode_color(entry.mode)),
                                    );
                                    if entry.ok {
                                        ui.label(RichText::new("成功").small().color(COLOR_SAFE));
                                    } else {
                                        ui.label(RichText::new("失败").small().color(COLOR_DANGER));
                                    }
                                    ui.label(RichText::new(format_size(entry.size)).small());
                                });
                                let text = entry.path.to_string_lossy();
                                let label = ui
                                    .add(
                                        egui::Label::new(
                                            RichText::new(text.as_ref()).monospace().small(),
                                        )
                                        .truncate()
                                        .sense(Sense::click()),
                                    )
                                    .on_hover_text(text.as_ref());
                                if label.clicked() {
                                    ui.ctx().copy_text(text.into_owned());
                                }
                                if let Some(error) = &entry.error {
                                    ui.label(RichText::new(error).small().color(COLOR_CAUTION));
                                }
                                ui.separator();
                            }
                        });
                }
            });
        if !open {
            self.show_history = false;
            self.clear_log_armed = false;
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.automation.is_some() && self.result.is_none() && self.scan.is_none() {
            // 自动化测试：启动后立即扫描；扫描结束时再按需勾选（见 poll）
            self.start_scan();
            if self.scan.is_none() {
                self.automation = None;
            }
        }
        self.poll(&ctx);

        egui::Panel::top("top").show(ui, |ui| self.top_bar(ui));
        egui::Panel::bottom("bottom").show(ui, |ui| self.bottom_bar(ui));
        egui::Panel::left("categories")
            .exact_size(250.0)
            .resizable(false)
            .show(ui, |ui| self.category_panel(ui));
        egui::CentralPanel::default().show(ui, |ui| self.table_panel(ui));

        self.path_details_window(&ctx);
        self.confirm_modal(&ctx);
        self.delete_modal(&ctx);
        self.report_modal(&ctx);
        self.history_window(&ctx);

        debug::maybe_screenshot(
            &ctx,
            debug::UiState {
                scanning: self.scan.is_some(),
                has_result: self.result.is_some(),
                confirm: self.confirm.is_some(),
                deleting: self.deleting.is_some(),
                report: self.report.is_some(),
            },
        );
    }
}

/// 启动图形界面。
pub fn run() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Clear Dev Disk")
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([940.0, 600.0]),
        wgpu_options: wgpu_options(),
        ..Default::default()
    };
    eframe::run_native(
        "clear-dev-disk",
        options,
        Box::new(|cc| {
            cc.egui_ctx.set_theme(egui::Theme::Dark);
            cc.egui_ctx.all_styles_mut(|style| {
                style.spacing.item_spacing = Vec2::new(8.0, 4.0);
                style.spacing.button_padding = Vec2::new(12.0, 5.0);
            });
            let mut app = App {
                automation: debug::automation(),
                ..Default::default()
            };
            if let Some(root) = debug::automation_root() {
                app.scope = Some(Scope::Custom);
                app.custom_roots.push(root);
            }
            Ok(Box::new(app))
        }),
    )
}

/// Linux 上很多机器（虚拟机、远程桌面）没有 Vulkan，允许退回到 OpenGL。
#[cfg(target_os = "linux")]
fn wgpu_options() -> eframe::WgpuConfiguration {
    use eframe::egui_wgpu::WgpuSetup;

    let mut options = eframe::WgpuConfiguration::default();
    if let WgpuSetup::CreateNew(create_new) = &mut options.wgpu_setup {
        create_new.instance_descriptor.backends = eframe::wgpu::Backends::all();
    }
    options
}

#[cfg(target_os = "windows")]
fn wgpu_options() -> eframe::WgpuConfiguration {
    use eframe::egui_wgpu::WgpuSetup;
    use eframe::wgpu::Backends;

    let mut options = eframe::WgpuConfiguration::default();
    if let WgpuSetup::CreateNew(create_new) = &mut options.wgpu_setup {
        create_new.instance_descriptor.backends = Backends::from_env().unwrap_or(Backends::DX12);
    }
    options
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn wgpu_options() -> eframe::WgpuConfiguration {
    eframe::WgpuConfiguration::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delete_confirmation_stays_open_until_dismissed() {
        let path = std::env::temp_dir().join(".eslintcache");
        let mut app = App {
            result: Some(ScanResult {
                candidates: vec![scanner::Candidate {
                    path: path.clone(),
                    rule: rules::match_file(".eslintcache").unwrap(),
                    size: 1,
                    files: 1,
                }],
                ..Default::default()
            }),
            selected: HashSet::from([path]),
            ..Default::default()
        };
        app.open_confirm();

        let ctx = egui::Context::default();
        for _ in 0..2 {
            ctx.run_ui(egui::RawInput::default(), |ui| app.confirm_modal(ui.ctx()))
                .textures_delta
                .clear();
            assert_eq!(app.confirm.as_ref().unwrap().items, vec![0]);
            assert!(app.deleting.is_none());
        }

        let input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        ctx.run_ui(input, |ui| app.confirm_modal(ui.ctx()))
            .textures_delta
            .clear();
        assert!(app.confirm.is_none());
    }
}
