//! 扫描与删除的集成测试：在临时目录里搭出各种「像 / 不像缓存」的结构，验证结果。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};

use clear_dev_disk::delete::{self, DeleteItem, DeleteMode, DeleteProgress};
use clear_dev_disk::rules::{Category, DirKind, Risk, Rule, RuleSet};
use clear_dev_disk::scanner::{self, ScanOptions, ScanProgress};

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

fn scan(root: &Path, rules: &RuleSet) -> Vec<scanner::Candidate> {
    let progress = ScanProgress::default();
    let cancel = AtomicBool::new(false);
    let result = scanner::scan_with_rules(
        &ScanOptions::isolated(vec![root.to_path_buf()]),
        rules,
        &progress,
        &cancel,
    );
    assert!(!result.cancelled);
    result.candidates
}

fn paths(candidates: &[scanner::Candidate]) -> HashSet<PathBuf> {
    candidates.iter().map(|c| c.path.clone()).collect()
}

fn find<'a>(candidates: &'a [scanner::Candidate], path: &Path) -> &'a scanner::Candidate {
    candidates
        .iter()
        .find(|c| c.path == path)
        .unwrap_or_else(|| panic!("没有找到候选：{path:?}，实际：{:?}", paths(candidates)))
}

/// 一个典型的开发目录：各种缓存、依赖，以及容易误伤的同名目录。
fn sample_tree(root: &Path) {
    write(
        root.join("rust_proj/Cargo.toml"),
        "[package]\nname = \"x\"\n",
    );
    write(root.join("rust_proj/src/main.rs"), "fn main() {}\n");
    write(root.join("rust_proj/target/debug/app"), "0123456789");
    write(root.join("rust_proj/target/debug/build/foo/out"), "abc");

    write(root.join("web/package.json"), "{}\n");
    write(
        root.join("web/node_modules/foo/index.js"),
        "module.exports = 1\n",
    );
    write(
        root.join("web/node_modules/foo/node_modules/bar/index.js"),
        "nested\n",
    );
    write(root.join("web/node_modules/.bin/cli"), "#!/bin/sh\n");
    write(root.join("web/dist/index.html"), "<html></html>");
    write(root.join("web/.eslintcache"), "cache");

    write(root.join("py/main.py"), "print(1)\n");
    write(root.join("py/__pycache__/main.cpython-311.pyc"), "pyc");

    write(root.join("gradle/build.gradle"), "plugins {}\n");
    write(root.join("gradle/build/libs/app.jar"), "jar");

    write(root.join("app/.venv/pyvenv.cfg"), "home = /usr\n");
    write(root.join("app/.venv/lib/site.py"), "x = 1\n");

    // 以下都不应该被列为候选
    write(
        root.join("notes/target/plan.txt"),
        "没有 Cargo.toml 的 target",
    );
    write(
        root.join("notes/venv/readme.txt"),
        "没有 pyvenv.cfg 的 venv",
    );
    write(root.join("notes/src/lib.rs"), "fn main() {}");
    write(root.join("repo/.git/objects/ab/cd"), "git object");
    write(
        root.join("repo/.git/node_modules/evil/index.js"),
        "仓库内部",
    );
    write(root.join("docs/README.md"), "# docs");
}

#[test]
fn finds_project_caches_and_dependencies() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    sample_tree(root);

    let candidates = scan(root, &empty_rules());
    let found = paths(&candidates);

    let expected: HashSet<PathBuf> = [
        "rust_proj/target",
        "web/node_modules",
        "web/dist",
        "web/.eslintcache",
        "py/__pycache__",
        "gradle/build",
        "app/.venv",
    ]
    .iter()
    .map(|p| root.join(p))
    .collect();
    assert_eq!(found, expected, "实际候选：{found:?}");

    assert_eq!(
        find(&candidates, &root.join("rust_proj/target"))
            .rule
            .category,
        Category::Rust
    );
    assert_eq!(
        find(&candidates, &root.join("rust_proj/target")).rule.risk,
        Risk::Safe
    );
    assert_eq!(
        find(&candidates, &root.join("web/node_modules")).rule.risk,
        Risk::Caution
    );
    assert_eq!(
        find(&candidates, &root.join("app/.venv")).rule.category,
        Category::Python
    );
    assert_eq!(find(&candidates, &root.join("py/__pycache__")).files, 1);
    assert_eq!(find(&candidates, &root.join("web/.eslintcache")).files, 1);
}

#[test]
fn sizes_cover_whole_subtree_without_double_counting() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    sample_tree(root);

    let candidates = scan(root, &empty_rules());
    // node_modules 里还有一层 node_modules，只能算一次
    let node_modules = find(&candidates, &root.join("web/node_modules"));
    assert_eq!(node_modules.files, 3);
    let on_disk: u64 = [
        "web/node_modules/foo/index.js",
        "web/node_modules/foo/node_modules/bar/index.js",
        "web/node_modules/.bin/cli",
    ]
    .iter()
    .map(|p| fs::metadata(root.join(p)).unwrap().len())
    .sum();
    assert!(
        node_modules.size >= on_disk,
        "{} 应不小于 {}",
        node_modules.size,
        on_disk
    );
    // 结果按大小从大到小排序
    let sizes: Vec<u64> = candidates.iter().map(|c| c.size).collect();
    let mut sorted = sizes.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    assert_eq!(sizes, sorted);
}

#[test]
fn never_reports_sources_or_repositories() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    sample_tree(root);

    for candidate in scan(root, &empty_rules()) {
        let text = candidate.path.to_string_lossy();
        assert!(!text.contains(".git"), "不应报告仓库内部：{text}");
        assert!(
            !text.contains("notes"),
            "不应报告没有标记文件的同名目录：{text}"
        );
        assert!(!text.contains("docs"), "不应报告文档：{text}");
    }
}

#[cfg(unix)]
#[test]
fn does_not_follow_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    sample_tree(root);
    std::os::unix::fs::symlink(root.join("web/node_modules"), root.join("link_to_modules"))
        .unwrap();
    std::os::unix::fs::symlink(root.join("web"), root.join("link_to_web")).unwrap();

    let candidates = scan(root, &empty_rules());
    let found = paths(&candidates);
    assert!(!found.contains(&root.join("link_to_modules")));
    assert!(!found
        .iter()
        .any(|p| p.starts_with(root.join("link_to_web"))));
    assert_eq!(
        found.iter().filter(|p| p.ends_with("node_modules")).count(),
        1
    );

    // 统计大小时也不跟随符号链接
    let cancel = AtomicBool::new(false);
    let (size, files) = scanner::dir_size(root, &cancel);
    assert!(size > 0 && files > 0);
}

#[test]
fn known_cache_roots_and_temp_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root.join("known/registry/crate-a/src/lib.rs"),
        "pub fn a() {}",
    );
    write(root.join("known/registry/nested/deep/file.bin"), "deep");
    write(root.join("known/other/file.txt"), "不属于已知路径");
    write(root.join("cache/app-one/blob"), "one");
    write(root.join("cache/app-two/blob"), "two");
    write(
        root.join("cache/app-two/__pycache__/x.pyc"),
        "不应当作独立候选",
    );
    write(root.join("tmp/fresh.txt"), "刚创建");
    write(root.join("tmp/old.txt"), "很久以前");
    write(root.join("workspace/node_modules/pkg/index.js"), "dep");

    let known_rule = Rule {
        category: Category::Rust,
        risk: Risk::Safe,
        desc: "测试用已知缓存",
    };
    let rules = RuleSet::new(
        vec![
            (root.join("known/registry"), known_rule),
            // 嵌套在另一个已知路径里，应当只保留外层
            (root.join("known/registry/nested"), known_rule),
        ],
        vec![root.join("cache")],
        vec![root.join("tmp")],
        Vec::new(),
    );

    // 把 old.txt 的修改时间改到两天前
    let old = fs::File::options()
        .write(true)
        .open(root.join("tmp/old.txt"))
        .unwrap();
    old.set_modified(SystemTime::now() - Duration::from_secs(48 * 3600))
        .unwrap();
    drop(old);

    let progress = ScanProgress::default();
    let cancel = AtomicBool::new(false);
    let options = ScanOptions::new(vec![root.join("workspace")]);
    let result = scanner::scan_with_rules(&options, &rules, &progress, &cancel);
    let candidates = result.candidates;
    let found = paths(&candidates);

    // 已知路径即使不在扫描范围内也会被找到，并且只出现一次
    assert_eq!(
        find(&candidates, &root.join("known/registry")).rule.desc,
        "测试用已知缓存"
    );
    assert!(!found.contains(&root.join("known/registry/nested")));
    assert!(!found.contains(&root.join("known/other")));

    // 缓存根的每个一级子目录都是一个候选；里面的内容不再单独统计
    assert!(found.contains(&root.join("cache/app-one")));
    assert!(found.contains(&root.join("cache/app-two")));
    assert!(!found.contains(&root.join("cache/app-two/__pycache__")));
    assert_eq!(
        find(&candidates, &root.join("cache/app-one")).rule.category,
        Category::AppCache
    );

    // 临时目录：太新的不列出
    assert!(found.contains(&root.join("tmp/old.txt")));
    assert!(!found.contains(&root.join("tmp/fresh.txt")));
    assert_eq!(
        find(&candidates, &root.join("tmp/old.txt")).rule.category,
        Category::Temp
    );

    assert!(found.contains(&root.join("workspace/node_modules")));
}

#[test]
fn roots_inside_the_scope_are_counted_once() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root.join("proj/Cargo.toml"), "[package]\n");
    write(root.join("proj/target/debug/app"), "binary");
    write(root.join("cache/app/blob"), "blob");
    write(root.join("tmp/old.txt"), "old");

    let old = fs::File::options()
        .write(true)
        .open(root.join("tmp/old.txt"))
        .unwrap();
    old.set_modified(SystemTime::now() - Duration::from_secs(48 * 3600))
        .unwrap();
    drop(old);

    let known_rule = Rule {
        category: Category::Rust,
        risk: Risk::Safe,
        desc: "测试用已知缓存",
    };
    // 已知路径、缓存根、临时根都在扫描范围之内
    let rules = RuleSet::new(
        vec![(root.join("proj/target"), known_rule)],
        vec![root.join("cache")],
        vec![root.join("tmp")],
        Vec::new(),
    );
    let progress = ScanProgress::default();
    let cancel = AtomicBool::new(false);
    let result = scanner::scan_with_rules(
        &ScanOptions::new(vec![root.to_path_buf()]),
        &rules,
        &progress,
        &cancel,
    );
    let found = paths(&result.candidates);

    assert_eq!(found.len(), 3, "实际候选：{found:?}");
    assert!(found.contains(&root.join("proj/target")));
    assert!(found.contains(&root.join("cache/app")));
    assert!(found.contains(&root.join("tmp/old.txt")));
    assert_eq!(
        find(&result.candidates, &root.join("proj/target"))
            .rule
            .desc,
        "测试用已知缓存"
    );
}

#[test]
fn excluded_paths_are_not_traversed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root.join("keep/node_modules/a/index.js"), "a");
    write(root.join("skipme/node_modules/b/index.js"), "b");
    write(root.join("skipme/__pycache__/b.pyc"), "b");

    let rules = RuleSet::new(
        Vec::new(),
        Vec::new(),
        Vec::new(),
        vec![root.join("skipme")],
    );
    let found = paths(&scan(root, &rules));
    assert!(found.contains(&root.join("keep/node_modules")));
    assert!(!found.iter().any(|p| p.starts_with(root.join("skipme"))));
}

#[test]
fn custom_root_that_is_itself_a_cache_is_a_candidate() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root.join("node_modules/pkg/index.js"), "dep");

    let candidates = scan(&root.join("node_modules"), &empty_rules());
    assert_eq!(
        paths(&candidates),
        HashSet::from([root.join("node_modules")])
    );
}

#[test]
fn cancelling_stops_the_scan() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    sample_tree(root);

    let progress = ScanProgress::default();
    let cancel = AtomicBool::new(true);
    let result = scanner::scan_with_rules(
        &ScanOptions::isolated(vec![root.to_path_buf()]),
        &empty_rules(),
        &progress,
        &cancel,
    );
    assert!(result.cancelled);
}

// ---------------------------------------------------------------------------
// 删除
// ---------------------------------------------------------------------------

fn delete(
    rules: &RuleSet,
    selected: &[PathBuf],
    candidates: &[scanner::Candidate],
) -> delete::DeleteReport {
    let items: Vec<DeleteItem> = selected
        .iter()
        .map(|p| DeleteItem {
            path: p.clone(),
            size: candidates
                .iter()
                .find(|c| &c.path == p)
                .map_or(0, |c| c.size),
        })
        .collect();
    let allowed: HashSet<PathBuf> = candidates.iter().map(|c| c.path.clone()).collect();
    delete::delete_items(
        &items,
        &allowed,
        rules,
        &DeleteProgress::default(),
        &AtomicBool::new(false),
        DeleteMode::Permanent,
    )
}

#[test]
fn deletes_only_selected_candidates() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    sample_tree(root);
    let rules = empty_rules();
    let candidates = scan(root, &rules);

    let report = delete(
        &rules,
        &[root.join("web/node_modules"), root.join("py/__pycache__")],
        &candidates,
    );
    assert_eq!(
        report.deleted(),
        2,
        "失败：{:?}",
        report.failures().collect::<Vec<_>>()
    );
    assert!(report.freed() > 0);
    assert!(!root.join("web/node_modules").exists());
    assert!(!root.join("py/__pycache__").exists());

    // 其他内容原封不动
    assert!(root.join("web/package.json").exists());
    assert!(root.join("web/dist/index.html").exists());
    assert!(root.join("rust_proj/target/debug/app").exists());
    assert!(root.join("py/main.py").exists());
}

#[test]
fn refuses_paths_that_are_not_scan_results() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    sample_tree(root);
    let rules = empty_rules();
    let candidates = scan(root, &rules);
    let allowed: HashSet<PathBuf> = candidates.iter().map(|c| c.path.clone()).collect();

    // 不是候选的路径：即使看起来像缓存也不删
    for path in [
        root.join("notes/target"),
        root.join("rust_proj/src"),
        root.join("web"),
        root.to_path_buf(),
    ] {
        let error = delete::validate(&path, &allowed, &rules).unwrap_err();
        assert!(error.contains("不在本次扫描结果中"), "{path:?}: {error}");
    }
    assert!(root.join("notes/target/plan.txt").exists());

    // 不在白名单里的候选路径同样拒绝
    let error =
        delete::validate(&root.join("rust_proj/target"), &HashSet::new(), &rules).unwrap_err();
    assert!(error.contains("不在本次扫描结果中"), "{error}");
}

#[test]
fn refuses_home_repository_and_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root.join("repo/.git/node_modules/x/index.js"), "x");
    write(root.join("web/node_modules/pkg/index.js"), "x");
    let rules = empty_rules();
    let candidates = scan(root, &rules);
    let allowed: HashSet<PathBuf> = candidates.iter().map(|c| c.path.clone()).collect();

    if let Some(home) = clear_dev_disk::fsutil::home_dir() {
        // 即使主目录出现在白名单里也拒绝
        let allowed_with_home: HashSet<PathBuf> =
            allowed.iter().cloned().chain([home.clone()]).collect();
        let error = delete::validate(&home, &allowed_with_home, &rules).unwrap_err();
        assert!(error.contains("主目录"), "{error}");
    }

    let inside_git = root.join("repo/.git/node_modules");
    let allowed_with_git: HashSet<PathBuf> = allowed
        .iter()
        .cloned()
        .chain([inside_git.clone()])
        .collect();
    let error = delete::validate(&inside_git, &allowed_with_git, &rules).unwrap_err();
    assert!(error.contains("Git"), "{error}");
    assert!(inside_git.exists());

    #[cfg(unix)]
    {
        let link = root.join("link");
        std::os::unix::fs::symlink(root.join("web/node_modules"), &link).unwrap();
        let allowed_with_link: HashSet<PathBuf> =
            allowed.iter().cloned().chain([link.clone()]).collect();
        let error = delete::validate(&link, &allowed_with_link, &rules).unwrap_err();
        assert!(error.contains("符号链接"), "{error}");
        assert!(root.join("web/node_modules/pkg/index.js").exists());
    }
}

#[test]
fn revalidates_against_the_rules_before_deleting() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // 扫描时它是「旁边有 Cargo.toml 的 target」；之后 Cargo.toml 被删掉，规则复核应当拒绝
    write(root.join("proj/Cargo.toml"), "[package]\nname = \"x\"\n");
    write(root.join("proj/target/debug/app"), "binary");
    let rules = empty_rules();
    let candidates = scan(root, &rules);
    let target = root.join("proj/target");
    let allowed: HashSet<PathBuf> = candidates.iter().map(|c| c.path.clone()).collect();
    assert!(delete::validate(&target, &allowed, &rules).is_ok());

    fs::remove_file(root.join("proj/Cargo.toml")).unwrap();
    let error = delete::validate(&target, &allowed, &rules).unwrap_err();
    assert!(error.contains("规则复核"), "{error}");
    assert!(target.join("debug/app").exists());
}

#[cfg(unix)]
#[test]
fn removes_read_only_trees() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root.join("go/node_modules/pkg/index.js"), "module");
    let rules = empty_rules();
    let candidates = scan(root, &rules);
    let target = root.join("go/node_modules");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o555)).unwrap();

    let report = delete(&rules, std::slice::from_ref(&target), &candidates);
    assert_eq!(
        report.deleted(),
        1,
        "失败：{:?}",
        report.failures().collect::<Vec<_>>()
    );
    assert!(!target.exists());
}

#[test]
fn skips_items_covered_by_a_selected_parent() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root.join("node_modules/a/node_modules/b/index.js"), "x");
    let rules = empty_rules();
    let candidates = scan(root, &rules);

    let outer = root.join("node_modules");
    let inner = root.join("node_modules/a/node_modules");
    let report = delete(&rules, &[inner.clone(), outer.clone()], &candidates);
    assert_eq!(report.outcomes.len(), 1);
    assert!(report.outcomes[0].result.is_ok());
    assert!(!outer.exists());
}

#[test]
fn rules_detect_special_parents() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("cache")).unwrap();
    fs::create_dir_all(root.join("tmp")).unwrap();
    let rules = RuleSet::new(
        Vec::new(),
        vec![root.join("cache")],
        vec![root.join("tmp")],
        Vec::new(),
    );

    let meta = fs::symlink_metadata(root.join("cache")).unwrap();
    assert_eq!(
        rules.kind_of(&root.join("cache"), &meta),
        DirKind::CacheRoot
    );
    let meta = fs::symlink_metadata(root.join("tmp")).unwrap();
    assert_eq!(rules.kind_of(&root.join("tmp"), &meta), DirKind::TempRoot);
    let meta = fs::symlink_metadata(root).unwrap();
    assert_eq!(rules.kind_of(root, &meta), DirKind::Normal);

    // 缓存根 / 临时根本身不是候选
    let cache_meta = fs::symlink_metadata(root.join("cache")).unwrap();
    assert!(rules
        .classify_root(&root.join("cache"), &cache_meta)
        .is_none());
    assert!(rules.reclassify(&root.join("cache")).is_none());
}

#[test]
fn review_only_items_are_listed_but_never_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root.join("agent/sessions/2026/rollout.jsonl"), "history");
    write(root.join("agent/tmp/scratch.bin"), "scratch");

    let history_rule = Rule {
        category: Category::AiAgent,
        risk: Risk::Review,
        desc: "会话历史（仅统计体积，删除后无法恢复）",
    };
    let scratch_rule = Rule {
        category: Category::AiAgent,
        risk: Risk::Safe,
        desc: "测试用缓存",
    };
    let rules = RuleSet::new(
        vec![
            (root.join("agent/sessions"), history_rule),
            (root.join("agent/tmp"), scratch_rule),
        ],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );

    let candidates = scan(root, &rules);
    // 「仅统计」条目会被列出来
    let history = find(&candidates, &root.join("agent/sessions"));
    assert_eq!(history.rule.risk, Risk::Review);
    assert!(!history.rule.risk.selectable());
    // 历史目录内部不再冒出子候选
    assert!(!paths(&candidates).contains(&root.join("agent/sessions/2026")));

    // 即使被强行塞进删除列表，校验也会拒绝
    let report = delete(&rules, &[root.join("agent/sessions")], &candidates);
    assert_eq!(report.deleted(), 0);
    let failure = report.failures().next().expect("应当有一条失败记录");
    assert!(
        failure.result.as_ref().unwrap_err().contains("仅统计"),
        "实际错误：{:?}",
        failure.result
    );
    assert!(root.join("agent/sessions/2026/rollout.jsonl").exists());

    // 同一目录树里的普通缓存照常可删
    let report = delete(&rules, &[root.join("agent/tmp")], &candidates);
    assert_eq!(
        report.deleted(),
        1,
        "失败：{:?}",
        report.failures().collect::<Vec<_>>()
    );
    assert!(!root.join("agent/tmp").exists());
}

#[test]
fn nested_candidates_are_linked_to_their_parent() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // 缓存根下的 app 是一个候选；app/inner 同时是一条已知路径，于是父子都成为候选
    write(root.join("cache/app/inner/blob.bin"), "0123456789");
    write(root.join("cache/app/other.bin"), "0123456789");
    write(root.join("cache/other/blob.bin"), "0123456789");

    let known_rule = Rule {
        category: Category::AppCache,
        risk: Risk::Safe,
        desc: "测试用已知缓存",
    };
    let rules = RuleSet::new(
        vec![(root.join("cache/app/inner"), known_rule)],
        vec![root.join("cache")],
        Vec::new(),
        Vec::new(),
    );

    let progress = ScanProgress::default();
    let cancel = AtomicBool::new(false);
    // include_known：让已知路径也作为根目录参与扫描
    let result = scanner::scan_with_rules(
        &ScanOptions::new(vec![root.to_path_buf()]),
        &rules,
        &progress,
        &cancel,
    );
    let candidates = &result.candidates;
    let index_of = |path: &Path| {
        candidates
            .iter()
            .position(|c| c.path == path)
            .unwrap_or_else(|| panic!("没有找到候选：{path:?}，实际：{:?}", paths(candidates)))
    };

    let app = index_of(&root.join("cache/app"));
    let inner = index_of(&root.join("cache/app/inner"));
    let other = index_of(&root.join("cache/other"));

    // 父子关系
    assert_eq!(result.parent_index[inner], Some(app));
    assert_eq!(result.parent_index[app], None);
    assert_eq!(result.parent_index[other], None);
    assert_eq!(result.depth(app), 0);
    assert_eq!(result.depth(inner), 1);
    assert_eq!(result.children_index[app], vec![inner]);
    assert_eq!(result.descendants(app), vec![inner]);
    assert!(result.descendants(inner).is_empty());

    // 合计只算父目录，不重复统计
    let expected: u64 = candidates[app].size + candidates[other].size;
    assert_eq!(result.total_size(), expected);

    // 删除时子目录被父目录覆盖，只删一次
    let report = delete(
        &rules,
        &[root.join("cache/app"), root.join("cache/app/inner")],
        candidates,
    );
    assert_eq!(report.deleted(), 1);
    assert!(!root.join("cache/app").exists());
}
