//! 「移到回收站」的集成测试（仅 Linux）。
//!
//! 通过重定向 `XDG_DATA_HOME` 到一个临时目录，验证 `DeleteMode::Trash`
//! 走 FreeDesktop 规范把文件移入 `<数据目录>/Trash/files/`，而不是直接删除。
//! 该测试会修改进程级环境变量，因此放在单独的测试二进制里，并用 `serial_test`
//! 保证它不与同文件里的其他测试并行运行。
#![cfg(target_os = "linux")]

use std::fs;
use std::path::Path;

use clear_dev_disk::delete::{self, DeleteItem, DeleteMode, DeleteProgress};
use clear_dev_disk::rules::RuleSet;
use clear_dev_disk::scanner::{self, ScanOptions, ScanProgress};
use serial_test::serial;

fn write(path: impl AsRef<Path>, content: &str) {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn empty_rules() -> RuleSet {
    RuleSet::new(Vec::new(), Vec::new(), Vec::new(), Vec::new())
}

/// 在测试结束时（包括 panic）恢复环境变量。
struct EnvGuard {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, value: &Path) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        EnvGuard { key, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

#[test]
#[serial]
fn trash_moves_to_freedesktop_trash() {
    let root = tempfile::tempdir().unwrap();
    // 两者都放在同一个临时目录下，保证与 `XDG_DATA_HOME` 在同一文件系统，
    // 这样 `trash` 会走「home trash」而不是按卷的回收站，断言路径才可预期。
    let data_home = root.path().join("data");
    let work = root.path().join("work");
    write(work.join("node_modules/pkg/index.js"), "dep");

    let progress = ScanProgress::default();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let result = scanner::scan_with_rules(
        &ScanOptions::isolated(vec![work.clone()]),
        &empty_rules(),
        &progress,
        &cancel,
    );
    let candidate = result
        .candidates
        .iter()
        .find(|c| c.path == work.join("node_modules"))
        .expect("应扫描出 node_modules 候选");

    let _guard = EnvGuard::set("XDG_DATA_HOME", &data_home);

    let items = vec![DeleteItem {
        path: candidate.path.clone(),
        size: candidate.size,
    }];
    let allowed = std::collections::HashSet::from([candidate.path.clone()]);
    let report = delete::delete_items(
        &items,
        &allowed,
        &empty_rules(),
        &DeleteProgress::default(),
        &cancel,
        DeleteMode::Trash,
    );

    assert_eq!(
        report.deleted(),
        1,
        "失败：{:?}",
        report.failures().collect::<Vec<_>>()
    );
    assert!(
        !candidate.path.exists(),
        "原路径应已移走：{}",
        candidate.path.display()
    );
    let trashed = data_home.join("Trash/files/node_modules/pkg/index.js");
    assert!(
        trashed.exists(),
        "文件应被移入回收站：{}",
        trashed.display()
    );
}
