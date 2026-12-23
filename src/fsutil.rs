//! 文件系统相关的跨平台小工具：文件标识、占用空间、路径展示、权限修复。

use std::fs;
use std::path::{Path, PathBuf};

/// 文件系统内的唯一标识（设备号 + inode）。
///
/// macOS 的 firmlink、绑定挂载等会让同一个目录出现在不同路径下，
/// 用它去重可以避免重复统计，也能防止遍历时陷入环。
/// 取不到时（例如 Windows）返回 `None`，调用方照常处理，只是不去重。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileId {
    pub dev: u64,
    pub ino: u64,
}

#[cfg(unix)]
pub fn file_id(meta: &fs::Metadata) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    Some(FileId {
        dev: meta.dev(),
        ino: meta.ino(),
    })
}

/// Windows 上没有稳定可用的文件索引接口，不做去重。
/// 这不影响安全性：符号链接和 junction 本身就会被跳过，遍历不会成环。
#[cfg(not(unix))]
pub fn file_id(_meta: &fs::Metadata) -> Option<FileId> {
    None
}

/// 实际占用的磁盘空间。
///
/// Unix 上取 `st_blocks * 512`（大量小文件时会明显大于文件长度之和），
/// Windows 上没有廉价的 API，退回文件长度。
#[cfg(unix)]
pub fn allocated_size(meta: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.blocks().saturating_mul(512)
}

#[cfg(not(unix))]
pub fn allocated_size(meta: &fs::Metadata) -> u64 {
    meta.len()
}

/// 目录是否是挂载点（与父目录不在同一个设备上）。
/// 删除挂载点只会删掉一个空壳，真正想清理的内容在别的设备上，所以要拒绝。
#[cfg(unix)]
pub fn is_mount_point(path: &Path, meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    match path.parent().and_then(|p| fs::symlink_metadata(p).ok()) {
        Some(parent) => parent.dev() != meta.dev(),
        None => true,
    }
}

#[cfg(not(any(unix, windows)))]
pub fn is_mount_point(_path: &Path, _meta: &fs::Metadata) -> bool {
    false
}

#[cfg(windows)]
pub fn is_mount_point(path: &Path, meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::{
        GetVolumeNameForVolumeMountPointW, FILE_ATTRIBUTE_REPARSE_POINT,
    };

    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        return false;
    }
    let mut mount_path = windows_path_wide(path);
    if mount_path.last() != Some(&(b'\\' as u16)) {
        mount_path.push(b'\\' as u16);
    }
    mount_path.push(0);
    let mut volume = [0; 50];
    unsafe { GetVolumeNameForVolumeMountPointW(mount_path.as_ptr(), volume.as_mut_ptr(), 50) != 0 }
}

#[cfg(windows)]
fn windows_path_wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;

    path.as_os_str().encode_wide().collect()
}

#[cfg(windows)]
pub fn windows_volume_root(path: &Path) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW;

    let mut path = windows_path_wide(path);
    path.push(0);
    let mut mount = vec![0; path.len() + 1];
    let success =
        unsafe { GetVolumePathNameW(path.as_ptr(), mount.as_mut_ptr(), mount.len() as u32) };
    if success == 0 {
        return None;
    }
    let end = mount.iter().position(|unit| *unit == 0)?;
    Some(PathBuf::from(OsString::from_wide(&mount[..end])))
}

#[cfg(windows)]
pub fn windows_folder_volumes() -> Vec<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_MORE_DATA, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetVolumePathNamesForVolumeNameW,
    };

    let mut roots = Vec::new();
    let mut volume = [0; 50];
    let handle = unsafe { FindFirstVolumeW(volume.as_mut_ptr(), volume.len() as u32) };
    if handle == INVALID_HANDLE_VALUE {
        return roots;
    }
    loop {
        let mut paths = vec![0; 256];
        let mut required = 0;
        let mut success = unsafe {
            GetVolumePathNamesForVolumeNameW(
                volume.as_ptr(),
                paths.as_mut_ptr(),
                paths.len() as u32,
                &mut required,
            )
        };
        if success == 0 && unsafe { GetLastError() } == ERROR_MORE_DATA {
            paths.resize(required as usize, 0);
            success = unsafe {
                GetVolumePathNamesForVolumeNameW(
                    volume.as_ptr(),
                    paths.as_mut_ptr(),
                    paths.len() as u32,
                    &mut required,
                )
            };
        }
        if success != 0 {
            let mounts: Vec<PathBuf> = paths
                .split(|unit| *unit == 0)
                .take_while(|mount| !mount.is_empty())
                .map(|mount| PathBuf::from(OsString::from_wide(mount)))
                .collect();
            if !mounts.iter().any(|mount| mount.parent().is_none()) {
                if let Some(mount) = mounts.iter().find(|mount| mount.is_dir()) {
                    roots.push(mount.components().collect());
                }
            }
        }
        if unsafe { FindNextVolumeW(handle, volume.as_mut_ptr(), volume.len() as u32) } == 0 {
            break;
        }
    }
    unsafe { FindVolumeClose(handle) };
    roots.sort_unstable();
    roots
}

/// 递归放开只读权限。
///
/// Go 模块缓存、部分包管理器的缓存目录是只读的，直接删除会失败。
/// 不跟随符号链接。
pub fn make_writable_recursive(root: &Path) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            let path = entry.path();
            if ft.is_dir() {
                #[cfg(windows)]
                if entry
                    .metadata()
                    .map_or(true, |meta| is_mount_point(&path, &meta))
                {
                    continue;
                }
                set_writable(&path, true);
                stack.push(path);
            } else {
                set_writable(&path, false);
            }
        }
        set_writable(&dir, true);
    }
}

#[cfg(unix)]
fn set_writable(path: &Path, is_dir: bool) {
    use std::os::unix::fs::PermissionsExt;
    let mode = if is_dir { 0o700 } else { 0o600 };
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
}

// 仅 Windows 走这个分支：这里清除只读位正是目的，不会出现 clippy 提示的
// “Unix 上把文件变成所有人可写” 的问题。
#[cfg(not(unix))]
#[allow(clippy::permissions_set_readonly_false)]
fn set_writable(path: &Path, _is_dir: bool) {
    if let Ok(meta) = fs::symlink_metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

/// 把字节数格式化成便于阅读的字符串。
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else if value >= 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

/// 展示用路径：把用户主目录替换成 `~`。
pub fn display_path(path: &Path) -> String {
    let text = path.to_string_lossy().into_owned();
    if let Some(home) = home_dir() {
        let home = home.to_string_lossy();
        if !home.is_empty() && text.starts_with(home.as_ref()) {
            let rest = &text[home.len()..];
            if rest.is_empty() || rest.starts_with(std::path::MAIN_SEPARATOR) {
                return format!("~{rest}");
            }
        }
    }
    text
}

pub fn home_dir() -> Option<PathBuf> {
    dirs::home_dir()
}

/// 在系统文件管理器中打开一个路径（通常是目录）。
///
/// 各平台用系统自带命令，找不到命令时返回错误。
pub fn open_in_file_manager(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let command = "open";
    #[cfg(target_os = "windows")]
    let command = "explorer";
    #[cfg(all(unix, not(target_os = "macos")))]
    let command = "xdg-open";

    std::process::Command::new(command)
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("{command}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_sizes() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(999), "999 B");
        assert_eq!(format_size(1024), "1.00 KB");
        assert_eq!(format_size(1536), "1.50 KB");
        assert_eq!(format_size(10 * 1024 * 1024), "10.0 MB");
        assert_eq!(format_size(150 * 1024 * 1024), "150 MB");
        assert_eq!(format_size(3 * 1024_u64.pow(4)), "3.00 TB");
    }
}
