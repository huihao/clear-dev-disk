//! 命令行入口：无界面扫描（`--scan`）与参数解析。

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::fsutil::{display_path, format_size};
use crate::rules::{self, Risk};
use crate::scanner::{self, ScanOptions, ScanProgress, ScanResult};

pub const USAGE: &str = "\
Clear Dev Disk —— 扫描并清理开发者缓存、依赖与临时文件

用法:
  clear-dev-disk                 打开图形界面
  clear-dev-disk --scan [选项]   不打开界面，直接扫描并打印结果（只读，不会删除任何东西）

选项:
  --root <目录>    扫描指定目录，可重复传入；默认扫描主目录
  --all            扫描整盘（所有磁盘）
  --json           以 JSON 输出结果
  -h, --help       显示本帮助
  -V, --version    显示版本";

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Gui,
    Help,
    Version,
    Scan(ScanArgs),
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ScanArgs {
    pub roots: Vec<PathBuf>,
    pub full_disk: bool,
    pub json: bool,
}

pub fn parse(args: &[String]) -> Result<Command, String> {
    let mut scan: Option<ScanArgs> = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Command::Help),
            "-V" | "--version" => return Ok(Command::Version),
            "--scan" => scan = Some(ScanArgs::default()),
            "--all" => scan.get_or_insert_default().full_disk = true,
            "--json" => scan.get_or_insert_default().json = true,
            "--root" => {
                let value = iter.next().ok_or("--root 后面需要一个目录路径")?;
                let root = PathBuf::from(value);
                if !root.is_absolute() {
                    return Err(format!("--root 需要绝对路径：{value}"));
                }
                scan.get_or_insert_default().roots.push(root);
            }
            other => return Err(format!("无法识别的参数：{other}")),
        }
    }
    Ok(scan.map(Command::Scan).unwrap_or(Command::Gui))
}

/// 执行一次只读扫描并打印结果。返回进程退出码。
pub fn run_scan(args: ScanArgs) -> u8 {
    let roots = if !args.roots.is_empty() {
        args.roots.clone()
    } else if args.full_disk {
        rules::full_disk_roots()
    } else {
        rules::home_roots()
    };
    if roots.is_empty() {
        eprintln!("找不到可扫描的目录");
        return 1;
    }

    let progress = Arc::new(ScanProgress::default());
    let cancel = Arc::new(AtomicBool::new(false));
    let watcher = if args.json {
        None
    } else {
        let progress = Arc::clone(&progress);
        let cancel = Arc::clone(&cancel);
        Some(thread::spawn(move || {
            while !cancel.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(500));
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                eprint!(
                    "\r已扫描 {} 个目录，发现 {} 项 / {} …",
                    progress.dirs.load(Ordering::Relaxed),
                    progress.items.load(Ordering::Relaxed),
                    format_size(progress.bytes.load(Ordering::Relaxed))
                );
                let _ = std::io::stderr().flush();
            }
        }))
    };

    let result = scanner::scan(&ScanOptions::new(roots), &progress, &cancel);
    cancel.store(true, Ordering::Relaxed);
    if let Some(watcher) = watcher {
        let _ = watcher.join();
        eprint!("\r\x1b[2K");
    }

    // 管道被提前关闭（例如接了 `head`）时安静地退出，而不是 panic
    let text = if args.json {
        to_json(&result)
    } else {
        to_text(&result)
    };
    let mut stdout = std::io::stdout().lock();
    if stdout.write_all(text.as_bytes()).is_err() || stdout.write_all(b"\n").is_err() {
        return 0;
    }
    0
}

fn to_text(result: &ScanResult) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let scope: Vec<String> = result.scope_roots.iter().map(|r| display_path(r)).collect();
    let extra = result.roots.len().saturating_sub(result.scope_roots.len());
    let _ = writeln!(
        out,
        "扫描范围：{}{}",
        scope.join("、"),
        if extra > 0 {
            format!("（另含 {extra} 个已知缓存目录与临时目录）")
        } else {
            String::new()
        }
    );

    let mut totals: std::collections::HashMap<rules::Category, (usize, u64)> = Default::default();
    for c in &result.candidates {
        let entry = totals.entry(c.rule.category).or_default();
        entry.0 += 1;
        entry.1 += c.size;
    }
    let mut cats: Vec<_> = totals.into_iter().collect();
    cats.sort_by_key(|entry| std::cmp::Reverse(entry.1 .1));
    if !cats.is_empty() {
        let _ = writeln!(out, "\n分类汇总：");
        for (cat, (count, size)) in &cats {
            let _ = writeln!(
                out,
                "  {:<14} {:>6} 项  {:>10}",
                cat.name(),
                count,
                format_size(*size)
            );
        }
    }

    let _ = writeln!(out, "\n明细：");
    for (i, c) in result.candidates.iter().enumerate() {
        // 子目录挂在父目录下面：缩进 + 「└」前缀
        let depth = result.depth(i);
        let prefix = if depth == 0 {
            String::new()
        } else {
            format!("{}└ ", "  ".repeat(depth))
        };
        let _ = writeln!(
            out,
            "  {:>10}  {:<4}  {:<12}  {}{}",
            format_size(c.size),
            c.rule.risk.name(),
            c.rule.category.name(),
            prefix,
            display_path(&c.path)
        );
    }

    let _ = writeln!(
        out,
        "\n共 {} 项，{}（其中安全项 {}，仅统计 {}）。扫描 {} 个目录，用时 {:.1} 秒，{} 个位置无权限访问。",
        result.candidates.len(),
        format_size(result.total_size()),
        format_size(result.safe_size()),
        format_size(result.review_size()),
        result.scanned_dirs,
        result.elapsed.as_secs_f64(),
        result.errors
    );
    if result.cancelled {
        let _ = writeln!(out, "扫描被中断，结果不完整。");
    }
    out
}

fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn to_json(result: &ScanResult) -> String {
    let roots: Vec<String> = result
        .roots
        .iter()
        .map(|r| format!("\"{}\"", json_escape(&r.to_string_lossy())))
        .collect();
    let items: Vec<String> = result
        .candidates
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let parent = result.parent_index[i]
                .map(|p| json_escape(&result.candidates[p].path.to_string_lossy()))
                .map(|p| format!("\"{p}\""))
                .unwrap_or_else(|| "null".to_string());
            format!(
                "{{\"path\":\"{}\",\"parent\":{},\"depth\":{},\"category\":\"{}\",\"risk\":\"{}\",\"size\":{},\"files\":{},\"desc\":\"{}\"}}",
                json_escape(&c.path.to_string_lossy()),
                parent,
                result.depth(i),
                json_escape(c.rule.category.name()),
                match c.rule.risk {
                    Risk::Safe => "safe",
                    Risk::Caution => "caution",
                    Risk::Review => "review",
                },
                c.size,
                c.files,
                json_escape(c.rule.desc)
            )
        })
        .collect();
    format!(
        "{{\"roots\":[{}],\"candidates\":[{}],\"total_size\":{},\"safe_size\":{},\"review_size\":{},\"scanned_dirs\":{},\"scanned_entries\":{},\"errors\":{},\"elapsed_secs\":{:.3},\"cancelled\":{}}}",
        roots.join(","),
        items.join(","),
        result.total_size(),
        result.safe_size(),
        result.review_size(),
        result.scanned_dirs,
        result.scanned_entries,
        result.errors,
        result.elapsed.as_secs_f64(),
        result.cancelled
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_gui_by_default() {
        assert_eq!(parse(&args(&[])), Ok(Command::Gui));
    }

    #[test]
    fn parses_scan_options() {
        let parsed = parse(&args(&["--scan", "--all", "--json"])).unwrap();
        assert_eq!(
            parsed,
            Command::Scan(ScanArgs {
                roots: vec![],
                full_disk: true,
                json: true
            })
        );
        // 用系统临时目录，保证在 Windows 上也是绝对路径。
        let root = std::env::temp_dir();
        let parsed = parse(&args(&["--scan", "--root", root.to_str().unwrap()])).unwrap();
        let Command::Scan(scan) = parsed else {
            panic!("应当是扫描命令")
        };
        assert_eq!(scan.roots, vec![root]);
    }

    #[test]
    fn rejects_unknown_and_relative() {
        assert!(parse(&args(&["--oops"])).is_err());
        assert!(parse(&args(&["--scan", "--root", "relative"])).is_err());
        assert!(parse(&args(&["--root"])).is_err());
    }

    #[test]
    fn escapes_json() {
        assert_eq!(json_escape("a\"b\\c\n"), "a\\\"b\\\\c\\n");
    }
}
