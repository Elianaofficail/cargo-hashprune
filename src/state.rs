use anyhow::Result;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

/// 新版 Cargo 布局（1.100+）中产物目录/文件名的 hash 是 rustc 单元 hash
/// （`-C extra-filename`，等于 `--out-dir` 中的 hash），`-C metadata` 是另一个值，
/// 因此只记录 unit hash 一条链。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnitKey {
    pub profile: String,
    pub crate_name: String,
    pub unit_kind: String,
}

/// 旧版本 state.json 含 latest / seen / seen_unit 等基于 metadata hash 的表，
/// 新版 Cargo 布局下它们没有对应的磁盘实体；serde 默认忽略未知字段，可无损降级。
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct StateFile {
    #[serde(default)]
    pub latest_unit: HashMap<String, String>,
}

impl StateFile {
    fn key_str(k: &UnitKey) -> String {
        format!("{}|{}|{}", k.profile, k.crate_name, k.unit_kind)
    }

    pub fn load(target_dir: &Path) -> Result<StateFile> {
        let path = target_dir.join(".hashprune").join("state.json");
        if path.exists() {
            let data = fs::read(&path)?;
            if data.is_empty() {
                Ok(StateFile::default())
            } else {
                Ok(serde_json::from_slice(&data).unwrap_or_default())
            }
        } else {
            Ok(StateFile::default())
        }
    }
}

pub struct StateStore {
    dir: PathBuf,
    path: PathBuf,
    lock_path: PathBuf,
    state: StateFile,
    dirty: bool,
}

impl StateStore {
    pub fn open(target_dir: &Path) -> Result<StateStore> {
        let dir = target_dir.join(".hashprune");
        let path = dir.join("state.json");
        let lock_path = dir.join("state.lock");
        let state = StateFile::load(target_dir).unwrap_or_default();
        // 不在 open 时 create_dir_all：目录已存在时白付一次目录探测，
        // 推迟到 flush 真正需要写盘时再建。
        Ok(StateStore {
            dir,
            path,
            lock_path,
            state,
            dirty: false,
        })
    }

    /// 记录 (profile, crate, unit_kind) 的最新 unit hash。
    /// 返回值表示本次记录是否覆盖了一个不同的旧值（= 该单元产生了新变体，
    /// 是 auto-GC 有旧 hash 可删的信号）。
    /// 同值短路：写入值与当前记录相同（改码场景 hash 不变时几乎总是如此）
    /// 则不标脏、直接返回，flush 全部开销（锁/重读/序列化/fsync/rename）。
    pub fn record(&mut self, key: &UnitKey, unit_hash: &str) -> Result<bool> {
        let k = StateFile::key_str(key);
        if let Some(existing) = self.state.latest_unit.get(&k) {
            if existing == unit_hash {
                return Ok(false);
            }
        }
        let covered = self.state.latest_unit.get(&k).is_some();
        self.state.latest_unit.insert(k, unit_hash.to_string());
        self.dirty = true;
        Ok(covered)
    }

    pub fn flush(&mut self) -> Result<()> {
        if !self.dirty {
            return Ok(());
        }

        std::fs::create_dir_all(&self.dir)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&self.lock_path)?;
        lock.lock_exclusive()?;

        // 拿到锁后重读磁盘，与内存合并，避免并行 rustc 进程互相覆盖。
        // 本进程的记录用 move 合入，避免逐条 String clone。
        let (disk_raw, mut merged) = Self::load_disk_state(&self.path);
        let mine = std::mem::take(&mut self.state.latest_unit);
        for (k, v) in mine {
            merged.latest_unit.insert(k, v);
        }

        // 紧凑格式：体积比 pretty 小 30%+，读盘/写盘/字节比较都更快。
        let json = serde_json::to_vec(&merged)?;
        // 与磁盘内容完全一致时跳过写盘（重复编译同 hash 的常见场景）。
        if let Some(raw) = &disk_raw {
            if *raw == json {
                lock.unlock()?;
                self.state = merged;
                self.dirty = false;
                return Ok(());
            }
        }

        let tmp = self.dir.join("state.json.tmp");
        {
            let mut f = File::create(&tmp)?;
            f.write_all(&json)?;
            // 不 fsync：这是可重建的缓存状态，进程崩溃不会丢（rename 已完成），
            // 只有系统掉电才可能丢最近几条——丢了则对应产物退化为「未知」
            // 保守保留，无害。省掉 Windows 上 1-10ms/次的强制刷盘。
        }
        fs::rename(&tmp, &self.path)?;

        lock.unlock()?;
        self.state = merged;
        self.dirty = false;
        Ok(())
    }

    fn load_disk_state(path: &Path) -> (Option<Vec<u8>>, StateFile) {
        match fs::read(path) {
            Ok(d) if !d.is_empty() => {
                let st = serde_json::from_slice(&d).unwrap_or_default();
                (Some(d), st)
            }
            _ => (None, StateFile::default()),
        }
    }
}
