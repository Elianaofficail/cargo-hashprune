# cargo-hashprune

一个 `rustc-wrapper` 工具：**每种编译单元只保留一份最新产物**。依赖/配置变化产生的旧
hash 目录、改代码反复构建堆积的 incremental 会话目录，都会被自动清掉，同时完全不影响
Cargo 的增量编译（改代码只重编本项目，产物原地覆盖）。

灵感来自 [cargo-autoprune](https://github.com/huacnlee/cargo-autoprune)，但 GC 目标不同：
autoprune 只清「崩溃残留」，本工具按「同 crate 各 unit_kind 只留最新」清理。

## 针对 Cargo 1.100+ 新 target 布局

旧文档/旧工具假设的 `target/debug/deps/`、`build/<pkg>-<hash>/` 布局已不存在。
Cargo 1.100（2026-11）起的真实布局是：

```
target/debug/
  build/<crate>/<unit_hash>/out/    # rlib/rmeta/dll 产物（文件名 hash == 目录名 == -C extra-filename）
  build/<crate>/<unit_hash>/{run,fingerprint}/
  incremental/<crate>-<seed>/       # rustc 增量会话（改代码就新开一个）
  testproj.exe, testproj.d          # bin 产物直接放 profile 根
```

关键事实（均已实测）：

- **改源码不会产生新 hash 目录**：unit hash 由依赖树/版本/feature/编译选项决定，
  改代码后 rustc 在同一个 hash 目录内原地覆盖产物。增量编译由 Cargo+rustc 天然保证。
- 新 hash 目录只在**改依赖、改版本号、改 feature、改编译选项**时产生，旧的会残留堆积。
- **改代码真正堆积的是 `incremental/<crate>-<seed>/`**：每次源码变化 rustc 新开一个会话目录。
- `-C metadata` 的值与产物文件名 hash **不是同一个数**；产物 hash 唯一可靠来源是
  `--out-dir`（或 `-C extra-filename`）里的 unit hash。

## 清理规则

### `build/<crate>/<hash>/`（依赖/配置变化产生的旧 hash）

目录分两类处理：

- **rustc 编译单元**（lib/bin/test/check/custom-build）：crate 被 wrapper 记录过时，保留该
  crate **全部 unit_kind 的最新 hash**（lib/bin/test/check/custom-build 各自独立记录），
  其余删除；crate 从未被记录（cargo fresh 复用的依赖、启用前的存量）默认保留，
  `--aggressive` 才删。build script 的编译单元 `--crate-name` 全部是
  `build_script_build`，状态表改用 out-dir 中的包名 + 独立 kind `custom-build` 记录，
  避免互相覆盖。
- **build script 执行单元**（目录含 `run/` 子目录，存放 invoked.timestamp 与 OUT_DIR
  产物）：不经 rustc、wrapper 永远见不到，但它是活跃产物。按 crate 分组、mtime 只保留
  最新 1 个。误删的后果仅是 build script 重跑一次后自恢复（实测验证）。

**构建宽限期（600 秒）**：hash 目录在最近 10 分钟内有写入时一律保留。并行构建中，
同 crate 其他单元可能已产出但尚未 record，宽限期保证它们不被中途 GC 误删；被顶替的
旧 hash 会在 10 分钟后的下一次构建/手动 GC 中自然清掉。

**首次启用建议先 `cargo clean` 再全量构建一次**，让所有活跃 hash 进入记录。

### `incremental/<crate>-<seed>/`（改代码堆积的会话目录）

seed 是 rustc 的随机会话后缀，无法与状态表关联，因此按 crate 分组、按 mtime 只保留
最近 **3** 个（lib/bin/test/check 各是一个独立会话；正在编译中的会话 mtime 最新，
天然在保留集内），其余自动删除。`--aggressive` 时只保留 1 个。

## 安装 / 启用

```bash
cargo build --release
copy target\release\cargo-hashprune.exe %USERPROFILE%\.cargo\bin\
```

在 `~/.cargo/config.toml`（全局）或项目 `.cargo/config.toml` 写入：

```toml
[build]
rustc-wrapper = "cargo-hashprune"
```

推荐首次启用流程：

1. `cargo clean`（清空旧产物，避免「wrapper 没见过」的残留清不掉）
2. `cargo build`（全量构建一次，所有活跃 hash 进入记录）
 3. VSCode 设置 `"rust-analyzer.cargo.targetDir": true`，把 RA 的 check 产物隔离到
    `target/rust-analyzer`，避免 RA 会话挤占主 target 的 incremental 保留名额。隔离后
    RA 目录会被本工具当作第二个独立 target 根用同一套规则清理（keep + 宽限期 +
    incremental 收敛），两个根各自维护自己的状态表，互不干扰。

## 在 Linux（Debian）上使用

代码只依赖 Rust std + serde/serde_json/fs2/anyhow，无任何平台特定代码，可直接在
Linux 上编译运行。要求：

- **rustc 1.85+**（edition 2024；实测推荐 rustup 安装与开发机一致的 1.100+）
- **必须搭配新版 target 布局的 Cargo（1.100+）**。本工具按 `build/<crate>/<hash>/out/`
  新布局清理；旧版布局（有 `deps/` 目录）下扫描不到目标，工具无害但无效。
  **不要用 apt 安装的旧版 rustc**，用 rustup 装新版 stable。

步骤（Linux 侧）：

```bash
# 1. 装 rustup（国内走中科大镜像）
export RUSTUP_DIST_SERVER=https://mirrors.ustc.edu.cn/rust-static
export RUSTUP_UPDATE_ROOT=https://mirrors.ustc.edu.cn/rust-static/rustup
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
rustup install stable    # 确认 >= 1.100

# 2. 编译安装本工具（项目目录下）
cargo build --release
install -m755 target/release/cargo-hashprune ~/.cargo/bin/
# 或者把 Windows 上交叉编译好的 musl 静态二进制直接拷过来：
# install -m755 cargo-hashprune ~/.cargo/bin/

#    体积优化（strip/LTO 等）写在 Cargo.toml 的 [profile.release] 里，
#    随源码走，cargo build --release 自动生效，无需额外操作。
#    编译比默认慢（约 20-30 秒，LTO 单块优化），一次性成本，正常现象。
#    编完可校验优化已生效：
ls -lh target/release/cargo-hashprune   # 约 650KB；若 900KB+ 说明 Cargo.toml 没拷全
file target/release/cargo-hashprune     # 应显示 "stripped"

# 3. 启用（写入 ~/.cargo/config.toml）
mkdir -p ~/.cargo && cat >> ~/.cargo/config.toml <<'EOF'
[build]
rustc-wrapper = "cargo-hashprune"
EOF

# 4. 对要管理的项目做首次初始化（每个项目一次）
cd your-project
cargo clean && cargo build

# 5. 验证
cargo hashprune status          # 应列出该项目的 lib/bin/test/custom-build 记录
cargo hashprune gc --dry-run    # 预览将清理的内容
```

启用后日常无需任何操作：改代码正常增量编译，产物原地覆盖；依赖/版本/feature 变化
产生的旧 hash 在 600 秒宽限期后的下一次构建中自动清掉；incremental 会话自动收敛
到每 crate 最近 3 个。Linux 下删除被进程打开的文件会直接成功，不会出现 Windows
式的占用跳过。

## 使用

```bash
cargo build              # 自动记录 + 自动 GC（10 秒冷却；hash 被顶替时立即 GC）
cargo hashprune gc        # 手动全量 GC
cargo hashprune gc --dry-run
cargo hashprune gc --aggressive   # 连从未记录过的 crate 也清；增量会话只留 1 个
cargo hashprune status    # 查看记录的 (profile, crate, unit_kind) -> 最新 unit hash
set HASHPRUNE_NO_AUTO_GC=1      # 关闭自动 GC
set HASHPRUNE_DEBUG=1           # 调试日志写入 hashprune-debug.log
```

## 工作原理

1. Cargo 以 `rustc-wrapper` 模式调用本工具：`cargo-hashprune <rustc> <args>`。
2. 从参数解析：`--crate-name`、`-C metadata`（仅作单元有效性信号）、`--out-dir`
   （提取 unit hash）、`--test`/`--emit`/`--crate-type`（判定 unit_kind）；
   target/profile 从 `-C incremental=<target>/<profile>/incremental` 推断。
3. rustc 成功（exit 0）后把 `(profile, crate_name, unit_kind) → unit_hash` 写入
   `target/.hashprune/state.json`（文件锁 + 原子 rename，并行编译安全；内容无变化时跳过写盘）。
4. GC：`build/` 按状态表保留各 kind 最新 hash；`incremental/` 按 mtime 保留最近 N 个会话。
5. 若本次记录覆盖了旧 hash（= 产生了新变体），立即 GC；否则受 10 秒冷却节流，
   并发 wrapper 用非阻塞 `gc.lock` 互斥。

## 安全设计

- 只在 rustc 成功后记录；解析失败/无 hash 的单元不记录（不影响透传）
- wrapper 自身任何错误都不影响 rustc 执行
- 未记录过的 crate 默认不动（避免误删 cargo fresh 复用的活跃依赖）
- 600 秒构建宽限期：并行构建中「已产出尚未记录」的产物不会被中途删掉
- Windows 文件占用（共享冲突）静默跳过，不中断构建
- 实测容错：即使产物目录被误删，Cargo 会自动重编/重跑补齐，不出现构建失败

## 已知限制

- 同一 crate 因 feature 差异同时存在多个活跃变体时（build-deps 与 normal-deps 用不同
  feature），状态表 key 不含 feature，旧变体会被清掉；Cargo 会在需要时自动重编，不报错。
- 包名与 crate 名不一致的包（`lib.name != package.name`），build/ 目录名对不上状态表，
  会被当作「未记录」保留——宁可不删也不错删。
- RA 不开 targetDir 隔离时，RA 的 check 单元/会话混在主 target，可能挤占保留名额；
  开隔离后 RA 目录（target/rust-analyzer）同样被自动清理，但同 crate 多 feature 的
  check 变体只保留各 kind 最新一份，非最新的旧 check 变体会被清掉，RA 重新 check
  该变体时需要重编（几秒级 IDE 延迟，不报错）。
- fs2 已停止维护，本项目已改用其维护中的 fork fs4（API 兼容）。

# 1. Rust 工具链（必须 rustup 装 1.100+，别用 apt 的旧版 rustc）
rustup install stable

## 查看 rustup 管理器版本
rustup --version

## 查看当前激活工具链、已安装全部工具链、rustc/cargo 版本（最推荐）
rustup show

## 更新
RUSTUP_DIST_SERVER=https://mirrors.tuna.tsinghua.edu.cn/rustup rustup update stable

# 2. 编译安装工具（项目目录下）
cargo build --release
install -m755 target/release/cargo-hashprune ~/.cargo/bin/
#    或者直接用交叉编译好的静态版拷过去
#    install -m755 cargo-hashprune ~/.cargo/bin/

# 3. 启用（~/.cargo/config.toml 追加）
[build]
rustc-wrapper = "cargo-hashprune"

# 4. 每个项目首次启用时做一次
cargo clean && cargo build

# 5. 验证
cargo hashprune status        # 应列出 lib/bin/test/custom-build 记录
cargo hashprune gc --dry-run  # 预览清理


# 6. ~/.config/zed/settings.json
{
  "lsp": {
    "rust-analyzer": {
      "initialization_options": {
        "cargo": {
          "targetDir": true
        }
      }
    }
  }
}

# 7. other

https://wsafight.github.io/personBlog/posts/rust-bin-perf/

单项目配置该项目的 .cargo/config.toml	
[profile.dev]
debug = 2
~/.cargo/config.toml	
[build]
rustc-wrapper = "cargo-hashprune"

[profile.dev]
debug = "line-tables-only"

[profile.dev.package."*"]
debug = 0

[profile.release]
strip = true


