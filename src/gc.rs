use anyhow::Result;
use std::path::Path;
use std::time::{Duration, SystemTime};

use crate::state::StateFile;

/// `incremental/<crate>-<seed>/` 会话目录按 crate 分组保留最近 N 个。
/// lib / bin / test / check 各是独立会话，N=3 覆盖常见的 lib+bin+1 个余量；
/// 过小的 N 会把仍在使用的增量会话删掉，导致下次该单元从零重编。
const KEEP_SESSIONS: usize = 3;
const KEEP_SESSIONS_AGGRESSIVE: usize = 1;

/// 构建宽限期：hash 目录（含直接子项）在最近 N 秒内有写入就一律保留。
/// 并行构建中，同 crate 其他单元可能已产出但尚未 record，其 mtime 刚刚更新，
/// 被此窗口保护；真正的旧 hash 目录 mtime 较老，延迟一轮构建后自然被清。
/// 没有 grace 时，构建中途的 GC 会删掉正在编译的产物导致链接失败（实测复现）。
const BUILD_GRACE: Duration = Duration::from_secs(600);

#[derive(Default)]
pub struct GcOptions {
    pub aggressive: bool,
    pub dry_run: bool,
}

#[derive(Debug, Default)]
pub struct GcReport {
    pub scanned: usize,
    pub removed: usize,
    pub kept: usize,
    pub errors: usize,
}

pub fn run(target_dir: &Path, opts: &GcOptions) -> Result<GcReport> {
    let mut report = GcReport::default();
    gc_root(target_dir, opts, &mut report);

    // rust-analyzer 开 cargo.targetDir 隔离后，check 产物全部进入
    // target/rust-analyzer/，且它的结构是一个「独立的 target 根」：
    // target/rust-analyzer/<profile>/{build,incremental}。wrapper 在 RA
    // check 时已经把记录写到该根自己的 .hashprune/state.json（推断逻辑
    // 对两种根一致），因此用同一套规则清理它，与主 target 互不干扰。
    // 目录不存在时 gc_root 自然空转，无需额外探测。
    let ra_root = target_dir.join("rust-analyzer");
    if ra_root.is_dir() {
        gc_root(&ra_root, opts, &mut report);
    }

    Ok(report)
}

/// 清理一个 target 根（主 target 或 rust-analyzer 隔离根）。
/// 根级错误只影响该根，不影响其他根。
fn gc_root(target_dir: &Path, opts: &GcOptions, report: &mut GcReport) {
    let Ok(state) = StateFile::load(target_dir) else {
        return;
    };
    // 一次性建索引："profile|crate" -> 该 crate 全部 kind 的最新 hash。
    // 避免每个 crate 目录都全表扫描 state（大项目 O(crates × N)，这里 O(N + crates)）。
    let keep_index = build_keep_index(&state);
    for profile in list_profiles(target_dir) {
        gc_build_dir(target_dir, &profile, &keep_index, opts, report);
        gc_incremental_dir(target_dir, &profile, opts, report);
    }
}

fn build_keep_index<'a>(state: &'a StateFile) -> std::collections::HashMap<&'a str, Vec<&'a str>> {
    let mut idx: std::collections::HashMap<&'a str, Vec<&'a str>> =
        std::collections::HashMap::new();
    for (k, v) in &state.latest_unit {
        if v.is_empty() {
            continue;
        }
        // key 形如 "profile|crate|kind"，kind 段不含 '|'，取前缀 "profile|crate"。
        if let Some(pos) = k.rfind('|') {
            idx.entry(&k[..pos]).or_default().push(v.as_str());
        }
    }
    idx
}

fn list_profiles(target_dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(target_dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == "rust-analyzer" || name == "doc" {
                continue;
            }
            let p = e.path();
            if p.is_dir()
                && (p.join("build").exists() || p.join("incremental").exists())
            {
                out.push(name);
            }
        }
    }
    out
}

/// 清理 `target/<profile>/build/<crate>/<unit_hash>/` 下的旧 hash 目录。
///
/// - crate 在 state 中有记录：保留该 crate 全部 unit_kind 的最新 hash，其余删除
/// - crate 在 state 中无记录（wrapper 从未见过）：默认保留；`--aggressive` 才删。
///   注意：cargo fresh 命中的依赖不会经过 wrapper，首次 aggressive 清理会把这类
///   活跃产物一并删除，代价是下一次构建全量重编——先 `cargo clean` 再启用可避免。
fn gc_build_dir(
    target_dir: &Path,
    profile: &str,
    keep_index: &std::collections::HashMap<&str, Vec<&str>>,
    opts: &GcOptions,
    report: &mut GcReport,
) {
    let dir = target_dir.join(profile).join("build");
    let rd = match std::fs::read_dir(&dir) {
        Ok(r) => r,
        Err(_) => return,
    };
    for crate_entry in rd.flatten() {
        let crate_dir = crate_entry.path();
        if !crate_dir.is_dir() {
            continue;
        }
        // build/ 目录用包名（连字符），state 记录用 crate 名（下划线），对齐后比较。
        // 若包名与 crate 名不一致，会因查不到记录而安全跳过（不会被误删）。
        let crate_name = crate_entry
            .file_name()
            .to_string_lossy()
            .replace('-', "_");
        let idx_key = format!("{profile}|{crate_name}");
        let keep = keep_index.get(idx_key.as_str()).map(Vec::as_slice).unwrap_or(&[]);
        let known_crate = !keep.is_empty();

        let inner_rd = match std::fs::read_dir(&crate_dir) {
            Ok(r) => r,
            Err(_) => continue,
        };
        // build script 的「执行单元」目录（含 run/ 子目录，存放 invoked.timestamp、
        // OUT_DIR 产物等）不经 rustc，wrapper 永远无法记录，但它是活跃产物：
        // 删掉会导致 build script 重跑并级联下游重编。因此单独分组，
        // 按 mtime 只保留最新 1 个（每次运行都会更新 mtime，活跃者必最新）。
        let mut run_units: Vec<(std::time::SystemTime, std::path::PathBuf)> = Vec::new();
        for hash_entry in inner_rd.flatten() {
            let hash_name = hash_entry.file_name().to_string_lossy().to_string();
            if !(hash_name.len() == 16 && hash_name.chars().all(|c| c.is_ascii_hexdigit())) {
                continue;
            }
            let path = hash_entry.path();
            if path.join("run").is_dir() {
                report.scanned += 1;
                let mtime =
                    max_self_and_children_mtime(&path).unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                run_units.push((mtime, path));
                continue;
            }
            report.scanned += 1;

            if keep.iter().any(|h| *h == hash_name.as_str()) {
                report.kept += 1;
                continue;
            }
            if !known_crate && !opts.aggressive {
                report.kept += 1;
                continue;
            }
            // 宽限期：最近有写入的目录可能是并行构建中尚未 record 的产物，跳过。
            if dir_recent(&path) {
                report.kept += 1;
                continue;
            }

            if opts.dry_run {
                println!("would remove: {}", path.display());
                report.removed += 1;
                continue;
            }
            let res = std::fs::remove_dir_all(&path);
            match res {
                Ok(_) => report.removed += 1,
                Err(e) => {
                    report.errors += 1;
                    if !is_lock_error(&e) {
                        eprintln!("gc: failed to remove {}: {}", path.display(), e);
                    }
                }
            }
        }
        // run 单元按 mtime 保留最新 1 个，其余删除。
        run_units.sort_by(|a, b| b.0.cmp(&a.0)); // 新 -> 旧
        for (i, (_mtime, path)) in run_units.into_iter().enumerate() {
            if i == 0 {
                report.kept += 1;
                continue;
            }
            if opts.dry_run {
                println!("would remove: {}", path.display());
                report.removed += 1;
                continue;
            }
            match std::fs::remove_dir_all(&path) {
                Ok(_) => report.removed += 1,
                Err(e) => {
                    report.errors += 1;
                    if !is_lock_error(&e) {
                        eprintln!("gc: failed to remove {}: {}", path.display(), e);
                    }
                }
            }
        }
    }
}

/// 清理 `target/<profile>/incremental/<crate>-<seed>/` 会话目录。
///
/// seed 是 rustc 随机生成的会话后缀，无法与 state 关联，因此按 crate 分组、
/// 以目录 mtime 排序，只保留最近 N 个（默认 3，--aggressive 时 1），其余删除。
/// 正在编译中的会话目录 mtime 最新，天然落入保留集，不会被误删。
fn gc_incremental_dir(
    target_dir: &Path,
    profile: &str,
    opts: &GcOptions,
    report: &mut GcReport,
) {
    let dir = target_dir.join(profile).join("incremental");
    let rd = match std::fs::read_dir(&dir) {
        Ok(r) => r,
        Err(_) => return,
    };

    // crate 名 -> (mtime, path) 列表
    let mut groups: std::collections::HashMap<String, Vec<(std::time::SystemTime, std::path::PathBuf)>> =
        std::collections::HashMap::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        // 目录名形如 <crate>-<seed>，crate 名本身不含 '-'（rustc 用下划线）
        // 返回借用切片，不为未使用的 seed 分配 String。
        let Some((crate_name, _seed)) = parse_crate_seed(&name) else {
            continue;
        };
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        groups
            .entry(crate_name.to_string())
            .or_default()
            .push((mtime, path));
    }

    let keep_n = if opts.aggressive {
        KEEP_SESSIONS_AGGRESSIVE
    } else {
        KEEP_SESSIONS
    };

    for (_crate_name, mut sessions) in groups {
        sessions.sort_by(|a, b| b.0.cmp(&a.0)); // 新 -> 旧
        for (i, (_mtime, path)) in sessions.into_iter().enumerate() {
            report.scanned += 1;
            if i < keep_n {
                report.kept += 1;
                continue;
            }
            if opts.dry_run {
                println!("would remove: {}", path.display());
                report.removed += 1;
                continue;
            }
            match std::fs::remove_dir_all(&path) {
                Ok(_) => report.removed += 1,
                Err(e) => {
                    report.errors += 1;
                    if !is_lock_error(&e) {
                        eprintln!("gc: failed to remove {}: {}", path.display(), e);
                    }
                }
            }
        }
    }
}

/// `testproj-069cthkxx5emg` -> ("testproj", "069cthkxx5emg")，借用不分配。
fn parse_crate_seed(name: &str) -> Option<(&str, &str)> {
    let dash = name.rfind('-')?;
    let (c, s) = (&name[..dash], &name[dash + 1..]);
    if c.is_empty() || s.is_empty() {
        return None;
    }
    Some((c, s))
}

/// 目录自身及其直接子项中最大的 mtime 是否落在宽限期内。
fn dir_recent(path: &Path) -> bool {
    let Some(max_mtime) = max_self_and_children_mtime(path) else {
        return true; // 信息拿不到时保守保留
    };
    match SystemTime::now().duration_since(max_mtime) {
        Ok(d) => d < BUILD_GRACE,
        Err(_) => true, // mtime 在未来（时钟回拨）：保守保留
    }
}

fn max_self_and_children_mtime(path: &Path) -> Option<SystemTime> {
    let mut max = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok();
    if let Ok(rd) = std::fs::read_dir(path) {
        for e in rd.flatten() {
            if let Ok(t) = e.metadata().and_then(|m| m.modified()) {
                max = Some(match max {
                    Some(cur) => cur.max(t),
                    None => t,
                });
            }
        }
    }
    max
}

fn is_lock_error(e: &std::io::Error) -> bool {
    // ERROR_SHARING_VIOLATION (32) / ERROR_LOCK_VIOLATION (33) on Windows
    matches!(e.raw_os_error(), Some(32) | Some(33))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_crate_seed_splits_crate_and_seed() {
        let (c, s) = parse_crate_seed("testproj-069cthkxx5emg").unwrap();
        assert_eq!(c, "testproj");
        assert_eq!(s, "069cthkxx5emg");

        let (c, s) = parse_crate_seed("cargo_hashprune-0a189alzwfvp2").unwrap();
        assert_eq!(c, "cargo_hashprune");
        assert_eq!(s, "0a189alzwfvp2");
    }

    #[test]
    fn parse_crate_seed_rejects_degenerate_names() {
        assert!(parse_crate_seed("noseparator").is_none());
        assert!(parse_crate_seed("-seed").is_none());
        assert!(parse_crate_seed("crate-").is_none());
        assert!(parse_crate_seed("").is_none());
    }
}
