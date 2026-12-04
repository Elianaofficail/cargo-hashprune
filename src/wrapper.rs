use anyhow::Result;
use fs2::FileExt;
use std::fs::OpenOptions;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime};

use crate::gc::{self, GcOptions};
use crate::state::{StateStore, UnitKey};
use crate::util::{
    extract_pkg_from_out_dir, extract_unit_hash, infer_target_and_profile, parse_rustc_args,
};

/// auto-GC 冷却窗口：距上次 GC 不足 N 秒时跳过（除非本次 record 覆盖了旧 hash，
/// 此时立即 GC 才能把被顶替的旧 hash 删掉）。避免每单元一次全量扫描。
const AUTO_GC_COOLDOWN: Duration = Duration::from_secs(10);

pub fn run(args: &[String]) -> Result<i32> {
    let rustc_path = &args[0];
    let rustc_args = &args[1..];

    let parsed = parse_rustc_args(rustc_args);
    let (target_dir, profile) = infer_target_and_profile(rustc_args);
    // 热路径：环境变量只查一次，后续直接用 bool。
    let dbg = dbg_enabled();

    // 惰性求值：debug 未开启时不构造大字符串（wrapper 是编译热路径）。
    if dbg {
        dbg_log(format!(
            "CWD={:?} rustc={rustc_path}\n  crate_name={:?} metadata={:?} kind={} is_test={} meta_only={}\n  target_dir={:?} profile={:?}",
            std::env::current_dir(),
            parsed.crate_name,
            parsed.metadata_hash,
            parsed.kind.as_str(),
            parsed.is_test,
            parsed.emits_metadata_only,
            target_dir,
            profile,
        ));
    }

    let exit = exec_rustc(rustc_path, rustc_args)?;

    let should_record = exit == 0
        && parsed.crate_name.is_some()
        && parsed.metadata_hash.is_some()
        && profile.is_some();
    if dbg {
        dbg_log(format!("rustc exit={exit} should_record={should_record}"));
    }

    let mut covered = false;
    if should_record
        && let (Some(crate_name), Some(_metadata), Some(profile)) =
            (parsed.crate_name, parsed.metadata_hash, profile)
    {
        let unit_hash = parsed.out_dir.as_deref().and_then(extract_unit_hash);
        if let Some(hash) = unit_hash {
            // build script 编译单元的 --crate-name 全部是 build_script_build，
            // 直接作 key 会互相覆盖、使其他 crate 的 build script 被 GC 误删；
            // 改用 out-dir 中的包名 + 独立 kind，让每个 build script 各占一条记录。
            let mut crate_name = crate_name;
            let mut unit_kind = parsed.kind.as_str().to_string();
            let mut recordable = true;
            if crate_name == "build_script_build" {
                match parsed.out_dir.as_deref().and_then(extract_pkg_from_out_dir) {
                    Some(pkg) => {
                        crate_name = pkg;
                        unit_kind = "custom-build".to_string();
                    }
                    None => {
                        // 包名解析失败：宁可不记录，绝不写互相覆盖的冲突 key。
                        recordable = false;
                        if dbg {
                            dbg_log(format!(
                                "skip recording build_script_build (pkg unknown): out_dir={:?}",
                                parsed.out_dir
                            ));
                        }
                    }
                }
            }
            if recordable {
                let key = UnitKey {
                    profile,
                    crate_name,
                    unit_kind,
                };
                match StateStore::open(&target_dir) {
                    Ok(mut store) => {
                        match store.record(&key, &hash) {
                            Ok(c) => covered = c,
                            Err(e) => {
                                if dbg {
                                    dbg_log(format!("record failed: {e:?}"));
                                }
                            }
                        }
                        if let Err(e) = store.flush() {
                            if dbg {
                                dbg_log(format!("flush failed: {e:?}"));
                            }
                        }
                    }
                    Err(e) => {
                        if dbg {
                            dbg_log(format!(
                                "StateStore::open failed: {e:?} target_dir={target_dir:?}"
                            ));
                        }
                    }
                }
            }
        }
    }

    if auto_gc_enabled() && exit == 0 {
        let _ = auto_gc_try(&target_dir, covered);
    }

    Ok(exit)
}

fn dbg_enabled() -> bool {
    std::env::var("HASHPRUNE_DEBUG")
        .map(|v| v == "1")
        .unwrap_or(false)
}

fn dbg_log(msg: impl AsRef<str>) {
    let path = std::env::var("HASHPRUNE_DEBUG_LOG")
        .unwrap_or_else(|_| "hashprune-debug.log".to_string());
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .truncate(false)
        .open(&path)
    {
        let _ = writeln!(f, "-----\n{}", msg.as_ref());
    }
}

fn auto_gc_enabled() -> bool {
    std::env::var("HASHPRUNE_NO_AUTO_GC")
        .map(|v| v == "0" || v == "false" || v.is_empty())
        .unwrap_or(true)
}

/// covered=true：本次 record 覆盖了旧 hash，有被顶替的旧目录可删，立即 GC；
/// 否则受冷却窗口节流。
fn auto_gc_try(target_dir: &Path, covered: bool) -> Result<()> {
    let dir = target_dir.join(".hashprune");
    if !dir.exists() {
        return Ok(());
    }
    let lock_path = dir.join("gc.lock");
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)?;
    if lock.try_lock_exclusive().is_err() {
        return Ok(());
    }

    if !covered {
        if let Ok(meta) = lock.metadata() {
            if let Ok(mtime) = meta.modified() {
                if let Ok(elapsed) = SystemTime::now().duration_since(mtime) {
                    if elapsed < AUTO_GC_COOLDOWN {
                        let _ = lock.unlock();
                        return Ok(());
                    }
                }
            }
        }
    }

    // 先刷新 gc.lock 的 mtime 再扫描，使并发 wrapper 进程立刻进入冷却。
    let _ = touch_mtime(&lock_path);

    let opts = GcOptions::default();
    let _ = gc::run(target_dir, &opts);
    let _ = lock.unlock();
    Ok(())
}

fn touch_mtime(path: &Path) -> Result<()> {
    let f = std::fs::OpenOptions::new().write(true).open(path)?;
    let now = SystemTime::now();
    let times = std::fs::FileTimes::new().set_modified(now);
    f.set_times(times).map_err(Into::into)
}

fn exec_rustc(rustc: &str, args: &[String]) -> Result<i32> {
    let status = Command::new(rustc)
        .args(args)
        .status()
        .map_err(|e| anyhow::anyhow!("failed to execute rustc '{rustc}': {e}"))?;
    Ok(status.code().unwrap_or(1))
}
