//! Clear Dev Disk —— 跨平台开发者磁盘清理工具。
//!
//! * [`rules`]：哪些目录 / 文件算缓存、依赖、临时文件；
//! * [`scanner`]：并行扫描，统计占用空间；
//! * [`delete`]：带多重校验的删除；
//! * [`log`]：操作日志，记录历史删除文件；
//! * [`gui`]：图形界面；
//! * [`cli`]：命令行入口与无界面扫描；
//! * [`debug`]：自动化测试钩子（默认不生效）。

pub mod cli;
pub mod debug;
pub mod delete;
pub mod fsutil;
pub mod gui;
pub mod log;
pub mod rules;
pub mod scanner;
