// Windows 上不弹出控制台窗口（`--scan` 的输出在 PowerShell 或重定向时仍然可见）。
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::process::ExitCode;

use clear_dev_disk::cli::{self, Command};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match cli::parse(&args) {
        Ok(Command::Gui) => match clear_dev_disk::gui::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("无法启动图形界面：{error}");
                ExitCode::FAILURE
            }
        },
        Ok(Command::Help) => {
            println!("{}", cli::USAGE);
            ExitCode::SUCCESS
        }
        Ok(Command::Version) => {
            println!("clear-dev-disk {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Ok(Command::Scan(scan)) => ExitCode::from(cli::run_scan(scan)),
        Err(message) => {
            eprintln!("{message}\n\n{}", cli::USAGE);
            ExitCode::from(2)
        }
    }
}
