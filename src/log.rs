//! 操作日志：记录每次清理操作，可随时查看历史删除的文件。
//!
//! 日志以 JSON Lines 的形式写在用户数据目录下（`history.jsonl`），
//! 每行一条记录：时间、路径、占用空间、删除方式（移到回收站 / 直接删除）、
//! 结果与失败原因。日志是追加写入的，缺失或损坏的行会被跳过。

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::delete::{DeleteMode, DeleteReport};

/// 一条清理记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    /// Unix 时间戳（秒）。
    pub time: i64,
    pub path: PathBuf,
    /// 扫描时统计的大小，仅用于展示。
    pub size: u64,
    pub mode: DeleteMode,
    /// 是否成功（移到回收站成功或永久删除成功）。
    pub ok: bool,
    /// 失败原因。
    pub error: Option<String>,
}

impl LogEntry {
    pub fn to_json_line(&self) -> String {
        let error = match &self.error {
            Some(e) => format!("\"{}\"", escape(e)),
            None => "null".to_string(),
        };
        format!(
            "{{\"t\":{},\"path\":\"{}\",\"size\":{},\"mode\":\"{}\",\"ok\":{},\"error\":{}}}",
            self.time,
            escape(&self.path.to_string_lossy()),
            self.size,
            match self.mode {
                DeleteMode::Trash => "trash",
                DeleteMode::Permanent => "delete",
            },
            self.ok,
            error,
        )
    }

    pub fn from_json_line(line: &str) -> Option<LogEntry> {
        parse_entry(line)
    }

    /// 便于展示的时间字符串（UTC）。
    pub fn time_text(&self) -> String {
        format_utc(self.time)
    }
}

/// 日志目录：`<用户数据目录>/clear-dev-disk`。
pub fn history_dir() -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join("clear-dev-disk"))
}

/// 日志文件路径。
pub fn history_file() -> Option<PathBuf> {
    history_dir().map(|d| d.join("history.jsonl"))
}

/// 把一份删除报告写入日志。全部条目共用同一个时间戳（批次完成时间）。
pub fn record(report: &DeleteReport, mode: DeleteMode) -> io::Result<()> {
    let Some(path) = history_file() else {
        return Err(io::Error::other("找不到可写入日志的目录"));
    };
    let now = now_secs();
    let entries: Vec<LogEntry> = report
        .outcomes
        .iter()
        .map(|o| LogEntry {
            time: now,
            path: o.path.clone(),
            size: o.size,
            mode,
            ok: o.result.is_ok(),
            error: o.result.as_ref().err().cloned(),
        })
        .collect();
    append_to(&path, &entries)
}

/// 追加写入日志条目（测试可指定路径）。
pub fn append_to(path: &Path, entries: &[LogEntry]) -> io::Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    for entry in entries {
        writeln!(file, "{}", entry.to_json_line())?;
    }
    Ok(())
}

/// 清空日志（截断到空文件）。
pub fn clear(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, b"")
}

/// 读取日志（测试可指定路径）。文件不存在视为空；损坏的行跳过。
pub fn load_from(path: &Path) -> io::Result<Vec<LogEntry>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    Ok(text.lines().filter_map(LogEntry::from_json_line).collect())
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// JSON 序列化 / 反序列化
// ---------------------------------------------------------------------------

fn escape(text: &str) -> String {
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

/// 解析一条我们自己写出的 JSON 行。格式固定、扁平，值只有字符串 / 整数 / 布尔 / null。
fn parse_entry(line: &str) -> Option<LogEntry> {
    let mut p = Parser {
        bytes: line.as_bytes(),
        pos: 0,
    };
    p.skip_ws();
    if !p.consume(b'{') {
        return None;
    }
    let mut time = None;
    let mut path = None;
    let mut size = None;
    let mut mode = None;
    let mut ok = None;
    let mut error: Option<Option<String>> = None;

    loop {
        p.skip_ws();
        if p.consume(b'}') {
            break;
        }
        let key = p.string()?;
        p.skip_ws();
        if !p.consume(b':') {
            return None;
        }
        p.skip_ws();
        match key.as_str() {
            "t" => time = Some(p.number()? as i64),
            "path" => path = Some(p.string()?),
            "size" => size = Some(p.number()? as u64),
            "mode" => mode = Some(p.string()?),
            "ok" => ok = Some(p.bool()?),
            "error" => error = Some(p.string_or_null()?),
            _ => p.skip_value()?,
        }
        p.skip_ws();
        if p.consume(b',') {
            continue;
        }
        if p.consume(b'}') {
            break;
        }
        return None;
    }

    Some(LogEntry {
        time: time?,
        path: PathBuf::from(path?),
        size: size?,
        mode: match mode?.as_str() {
            "trash" => DeleteMode::Trash,
            _ => DeleteMode::Permanent,
        },
        ok: ok?,
        error: error?,
    })
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r')
        {
            self.pos += 1;
        }
    }

    fn consume(&mut self, byte: u8) -> bool {
        if self.bytes.get(self.pos) == Some(&byte) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn consume_str(&mut self, s: &[u8]) -> bool {
        if self.bytes[self.pos..].starts_with(s) {
            self.pos += s.len();
            true
        } else {
            false
        }
    }

    fn number(&mut self) -> Option<f64> {
        let start = self.pos;
        if matches!(self.bytes.get(self.pos), Some(b'-') | Some(b'+')) {
            self.pos += 1;
        }
        let mut seen_digit = false;
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
            seen_digit = true;
        }
        if self.bytes.get(self.pos) == Some(&b'.') {
            self.pos += 1;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
                seen_digit = true;
            }
        }
        if matches!(self.bytes.get(self.pos), Some(b'e') | Some(b'E')) {
            self.pos += 1;
            if matches!(self.bytes.get(self.pos), Some(b'+') | Some(b'-')) {
                self.pos += 1;
            }
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
        }
        if !seen_digit {
            return None;
        }
        std::str::from_utf8(&self.bytes[start..self.pos])
            .ok()?
            .parse()
            .ok()
    }

    fn bool(&mut self) -> Option<bool> {
        if self.consume_str(b"true") {
            Some(true)
        } else if self.consume_str(b"false") {
            Some(false)
        } else {
            None
        }
    }

    fn string_or_null(&mut self) -> Option<Option<String>> {
        if self.consume_str(b"null") {
            Some(None)
        } else {
            self.string().map(Some)
        }
    }

    fn string(&mut self) -> Option<String> {
        if !self.consume(b'"') {
            return None;
        }
        let mut out = String::new();
        loop {
            let start = self.pos;
            while self.pos < self.bytes.len() {
                let c = self.bytes[self.pos];
                if c == b'"' || c == b'\\' {
                    break;
                }
                self.pos += 1;
            }
            if self.pos > start {
                out.push_str(std::str::from_utf8(&self.bytes[start..self.pos]).ok()?);
            }
            if self.pos >= self.bytes.len() {
                return None;
            }
            if self.bytes[self.pos] == b'"' {
                self.pos += 1;
                return Some(out);
            }
            // 反斜杠转义
            self.pos += 1;
            let e = *self.bytes.get(self.pos)?;
            self.pos += 1;
            match e {
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'/' => out.push('/'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'b' => out.push('\u{0008}'),
                b'f' => out.push('\u{000c}'),
                b'u' => out.push(char::from_u32(self.hex4()? as u32)?),
                _ => return None,
            }
        }
    }

    fn hex4(&mut self) -> Option<u16> {
        if self.pos + 4 > self.bytes.len() {
            return None;
        }
        let digits = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4]).ok()?;
        self.pos += 4;
        u16::from_str_radix(digits, 16).ok()
    }

    fn skip_value(&mut self) -> Option<()> {
        self.skip_ws();
        match self.bytes.get(self.pos)? {
            b'"' => {
                self.string()?;
            }
            b't' | b'f' => {
                self.bool()?;
            }
            b'n' => {
                if !self.consume_str(b"null") {
                    return None;
                }
            }
            _ => {
                self.number()?;
            }
        }
        Some(())
    }
}

// ---------------------------------------------------------------------------
// 时间格式化（UTC，不依赖日期库）
// ---------------------------------------------------------------------------

/// 由「自 Unix 纪元以来的天数」计算公历日期（Howard Hinnant 算法）。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// 把 Unix 秒格式化成 `YYYY-MM-DD HH:MM:SS UTC`。
pub fn format_utc(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let h = rem / 3600;
    let mi = (rem % 3600) / 60;
    let s = rem % 60;
    format!("{y:04}-{m:02}-{d:02} {h:02}:{mi:02}:{s:02} UTC")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_utc_from_epoch() {
        assert_eq!(format_utc(0), "1970-01-01 00:00:00 UTC");
        // 2025-01-01 00:00:00 UTC
        assert_eq!(format_utc(1_735_689_600), "2025-01-01 00:00:00 UTC");
        // 2024 年是闰年，验证 2 月 29 日
        assert_eq!(format_utc(1_709_164_800), "2024-02-29 00:00:00 UTC");
    }

    #[test]
    fn round_trips_entries_with_tricky_paths() {
        let entries = vec![
            LogEntry {
                time: 1_735_689_600,
                path: PathBuf::from("/tmp/a\"b\\c\n"),
                size: 42,
                mode: DeleteMode::Trash,
                ok: true,
                error: None,
            },
            LogEntry {
                time: 1_735_689_601,
                path: PathBuf::from("中文/目录/文件"),
                size: 0,
                mode: DeleteMode::Permanent,
                ok: false,
                error: Some("权限不足\t无法删除".into()),
            },
        ];
        let file = tempfile::NamedTempFile::new().unwrap();
        append_to(file.path(), &entries).unwrap();
        let loaded = load_from(file.path()).unwrap();
        assert_eq!(loaded, entries);
        drop(file);
    }

    #[test]
    fn skips_broken_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let good = LogEntry {
            time: 1,
            path: PathBuf::from("/a"),
            size: 1,
            mode: DeleteMode::Trash,
            ok: true,
            error: None,
        };
        fs::write(
            &path,
            format!("not json\n{}\n{{\"t\":bad}}\n", good.to_json_line()),
        )
        .unwrap();
        let loaded = load_from(&path).unwrap();
        assert_eq!(loaded, vec![good]);
    }

    #[test]
    fn missing_file_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let loaded = load_from(&dir.path().join("none.jsonl")).unwrap();
        assert!(loaded.is_empty());
    }

    #[test]
    fn clear_truncates_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let entry = LogEntry {
            time: 1,
            path: PathBuf::from("/a"),
            size: 1,
            mode: DeleteMode::Trash,
            ok: true,
            error: None,
        };
        append_to(&path, std::slice::from_ref(&entry)).unwrap();
        assert_eq!(load_from(&path).unwrap().len(), 1);

        clear(&path).unwrap();
        assert!(load_from(&path).unwrap().is_empty());
    }
}
