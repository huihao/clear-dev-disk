//! 调试与自动化测试钩子。
//!
//! 默认什么都不做，只有显式设置了环境变量才会生效：
//!
//! * `CLEAR_DEV_DISK_AUTOMATION`：`scan`（启动后立即扫描）、`scan-safe`（扫描后勾选全部安全项）、
//!   `scan-confirm`（再打开确认对话框，但不会真的删除）、`scan-delete`（打开确认对话框并直接确认）；
//! * `CLEAR_DEV_DISK_AUTOMATION_ROOT`：只扫描这个目录。`scan-delete` 必须配合它使用，
//!   避免在真实的主目录上误删；
//! * `CLEAR_DEV_DISK_SCREENSHOT_DIR`：界面状态发生变化时，把窗口截图存成 BMP 文件。
//!
//! 两者都只用于无人值守的冒烟测试，正常使用时不需要设置。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use egui::ColorImage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Automation {
    /// 启动后立即扫描。
    Scan,
    /// 扫描完成后勾选全部「安全」项。
    ScanSafe,
    /// 扫描完成后勾选全部「安全」项并打开确认对话框（不会真的删除）。
    ScanConfirm,
    /// 打开确认对话框后直接确认删除。只在指定了 [`automation_root`] 时可用。
    ScanDelete,
}

pub fn automation() -> Option<Automation> {
    match std::env::var("CLEAR_DEV_DISK_AUTOMATION").ok()?.as_str() {
        "scan" => Some(Automation::Scan),
        "scan-safe" => Some(Automation::ScanSafe),
        "scan-confirm" => Some(Automation::ScanConfirm),
        "scan-delete" if automation_root().is_some() => Some(Automation::ScanDelete),
        _ => None,
    }
}

/// 自动化测试时只扫描这个目录。
pub fn automation_root() -> Option<PathBuf> {
    let path = PathBuf::from(std::env::var_os("CLEAR_DEV_DISK_AUTOMATION_ROOT")?);
    path.is_dir().then_some(path)
}

/// 界面当前所处的状态，用来决定什么时候截图。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UiState {
    pub scanning: bool,
    pub has_result: bool,
    pub confirm: bool,
    pub deleting: bool,
    pub report: bool,
}

impl UiState {
    fn name(self) -> &'static str {
        if self.report {
            "report"
        } else if self.deleting {
            "deleting"
        } else if self.confirm {
            "confirm"
        } else if self.scanning {
            "scanning"
        } else if self.has_result {
            "results"
        } else {
            "idle"
        }
    }
}

struct Shots {
    dir: PathBuf,
    last: Option<&'static str>,
    pending: Option<&'static str>,
    /// 状态变化后先等几帧，让布局稳定下来再截图
    wait: u32,
    counter: u32,
}

fn shots() -> &'static Mutex<Option<Shots>> {
    static SHOTS: OnceLock<Mutex<Option<Shots>>> = OnceLock::new();
    SHOTS.get_or_init(|| {
        let dir = std::env::var_os("CLEAR_DEV_DISK_SCREENSHOT_DIR").map(PathBuf::from);
        Mutex::new(dir.map(|dir| Shots {
            dir,
            last: None,
            pending: None,
            wait: 0,
            counter: 0,
        }))
    })
}

/// 状态变化时截图（未设置 `CLEAR_DEV_DISK_SCREENSHOT_DIR` 时直接返回）。
pub fn maybe_screenshot(ctx: &egui::Context, state: UiState) {
    let mut guard = shots().lock().unwrap_or_else(|e| e.into_inner());
    let Some(shots) = guard.as_mut() else { return };
    let name = state.name();
    if shots.last != Some(name) {
        shots.last = Some(name);
        shots.pending = Some(name);
        shots.wait = 5;
    }
    let Some(pending) = shots.pending else { return };
    if shots.wait > 0 {
        shots.wait -= 1;
        ctx.request_repaint();
        return;
    }
    shots.pending = None;
    shots.counter += 1;
    let path = shots
        .dir
        .join(format!("{:02}-{pending}.bmp", shots.counter));
    ctx.request_screenshot(move |image| write_bmp(&path, &image));
}

/// 把截图写成 24 位 BMP（不依赖任何图像库）。
fn write_bmp(path: &Path, image: &ColorImage) {
    let [width, height] = image.resolution();
    if width == 0 || height == 0 {
        return;
    }
    let row_bytes = (width * 3).div_ceil(4) * 4;
    let data_size = row_bytes * height;
    let mut out = Vec::with_capacity(54 + data_size);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&((54 + data_size) as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(width as u32).to_le_bytes());
    out.extend_from_slice(&(height as u32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(data_size as u32).to_le_bytes());
    out.extend_from_slice(&2835u32.to_le_bytes());
    out.extend_from_slice(&2835u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    let raw = image.as_raw();
    let stride = width * 4;
    for y in (0..height).rev() {
        let row = &raw[y * stride..y * stride + stride];
        for px in row.as_chunks::<4>().0 {
            out.extend_from_slice(&[px[2], px[1], px[0]]);
        }
        out.resize(out.len() + (row_bytes - width * 3), 0);
    }
    let _ = fs::write(path, out);
}
