use std::env;
use std::path::{Component, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UnitKind {
    Lib,
    Bin,
    Test,
    Check,
    Example,
    #[default]
    Unknown,
}

impl UnitKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            UnitKind::Lib => "lib",
            UnitKind::Bin => "bin",
            UnitKind::Test => "test",
            UnitKind::Check => "check",
            UnitKind::Example => "example",
            UnitKind::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Default)]
pub struct ParsedArgs {
    pub crate_name: Option<String>,
    pub metadata_hash: Option<String>,
    pub out_dir: Option<String>,
    pub kind: UnitKind,
    pub is_test: bool,
    pub emits_metadata_only: bool,
    pub crate_types: Vec<String>,
}

pub fn parse_rustc_args(args: &[String]) -> ParsedArgs {
    let mut out = ParsedArgs::default();

    let mut emit_value: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "--crate-name" => {
                if i + 1 < args.len() {
                    out.crate_name = Some(args[i + 1].clone());
                    i += 2;
                    continue;
                }
            }
            "--crate-type" => {
                if i + 1 < args.len() {
                    out.crate_types.push(args[i + 1].clone());
                    i += 2;
                    continue;
                }
            }
            "--out-dir" => {
                if i + 1 < args.len() {
                    out.out_dir = Some(args[i + 1].clone());
                    i += 2;
                    continue;
                }
            }
            "--test" => out.is_test = true,
            "-C" => {
                if i + 1 < args.len() {
                    let val = &args[i + 1];
                    if let Some(v) = val.strip_prefix("metadata=") {
                        out.metadata_hash = Some(v.to_string());
                    }
                    i += 2;
                    continue;
                }
            }
            "--emit" => {
                if i + 1 < args.len() {
                    emit_value = Some(args[i + 1].clone());
                }
            }
            _ => {
                if let Some(v) = a.strip_prefix("--crate-name=") {
                    out.crate_name = Some(v.to_string());
                } else if let Some(v) = a.strip_prefix("-Cmetadata=") {
                    out.metadata_hash = Some(v.to_string());
                } else if let Some(v) = a.strip_prefix("--out-dir=") {
                    out.out_dir = Some(v.to_string());
                } else if let Some(v) = a.strip_prefix("--emit=") {
                    emit_value = Some(v.to_string());
                } else if let Some(v) = a.strip_prefix("--crate-type=") {
                    out.crate_types.push(v.to_string());
                }
            }
        }
        i += 1;
    }

    let emits_link = emit_value
        .as_deref()
        .map(|v| v.split(',').any(|p| p == "link" || p == "obj"))
        .unwrap_or(false);
    let emits_metadata = emit_value
        .as_deref()
        .map(|v| v.split(',').any(|p| p == "metadata"))
        .unwrap_or(false);
    out.emits_metadata_only = emits_metadata && !emits_link;

    out.kind = classify(out.is_test, out.emits_metadata_only, &out.crate_types);
    out
}

fn classify(is_test: bool, metadata_only: bool, crate_types: &[String]) -> UnitKind {
    if is_test {
        return UnitKind::Test;
    }
    if metadata_only {
        return UnitKind::Check;
    }
    if crate_types.iter().any(|t| t == "bin") {
        return UnitKind::Bin;
    }
    if crate_types.iter().any(|t| t == "example") {
        return UnitKind::Example;
    }
    if crate_types
        .iter()
        .any(|t| matches!(t.as_str(), "lib" | "rlib" | "dylib" | "cdylib" | "staticlib" | "proc-macro"))
    {
        return UnitKind::Lib;
    }
    UnitKind::Lib
}

pub fn infer_target_and_profile(args: &[String]) -> (PathBuf, Option<String>) {
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        let inc_val: Option<&str> = if a == "-C" {
            if i + 1 < args.len() {
                args[i + 1].strip_prefix("incremental=")
            } else {
                None
            }
        } else {
            a.strip_prefix("-C incremental=")
                .or_else(|| a.strip_prefix("-Cincremental="))
        };
        if let Some(v) = inc_val
            && let Some((td, prof)) = split_at_segment(v, "incremental")
        {
            return (td, Some(prof));
        }
        i += 1;
    }
    if let Ok(out_dir) = env::var("OUT_DIR")
        && let Some((td, prof)) = split_at_segment(&out_dir, "build")
    {
        return (td, Some(prof));
    }
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        let od_val: Option<&str> = if a == "--out-dir" {
            if i + 1 < args.len() {
                Some(args[i + 1].as_str())
            } else {
                None
            }
        } else {
            a.strip_prefix("--out-dir=")
        };
        if let Some(v) = od_val
            && let Some((td, prof)) = split_at_segment(v, "build")
        {
            return (td, Some(prof));
        }
        i += 1;
    }
    let profile = default_profile_from_args(args);
    let target_dir = env::var("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("target"));
    (target_dir, Some(profile))
}

fn default_profile_from_args(args: &[String]) -> String {
    for a in args {
        if a == "-O" {
            return "release".to_string();
        }
        if let Some(v) = a.strip_prefix("-C opt-level=")
            && !v.is_empty() && v != "0"
        {
            return "release".to_string();
        }
    }
    if let Ok(v) = env::var("PROFILE") {
        return v;
    }
    "debug".to_string()
}

fn split_at_segment(path: &str, segment: &str) -> Option<(PathBuf, String)> {
    let p = PathBuf::from(path);
    let comps: Vec<Component> = p.components().collect();
    let pos = comps.iter().position(|c| c.as_os_str() == segment)?;
    if pos == 0 {
        return None;
    }
    let profile = comps.get(pos - 1)?;
    let profile_str = profile.as_os_str().to_string_lossy().to_string();
    let td: PathBuf = comps[..pos - 1].iter().map(|c| c.as_os_str()).collect();
    Some((td, profile_str))
}

pub fn is_hex16(s: &str) -> bool {
    s.len() == 16 && s.chars().all(|c| c.is_ascii_hexdigit())
}

pub fn parse_name_hash(name: &str, strip_ext: bool) -> Option<(String, String)> {
    let stem = if strip_ext {
        match name.rfind('.') {
            Some(p) => &name[..p],
            None => name,
        }
    } else {
        name
    };
    let dash = stem.rfind('-')?;
    let h = &stem[dash + 1..];
    if is_hex16(h) {
        let c = &stem[..dash];
        if !c.is_empty() {
            return Some((c.to_string(), h.to_string()));
        }
    }
    None
}

pub fn extract_unit_hash(out_dir: &str) -> Option<String> {
    let p = PathBuf::from(out_dir);
    let comps: Vec<Component> = p.components().collect();
    let pos = comps.iter().position(|c| c.as_os_str() == "build")?;
    let after = &comps[pos + 1..];
    if after.is_empty() {
        return None;
    }
    let first = after[0].as_os_str().to_string_lossy().to_string();
    if let Some((_, h)) = parse_name_hash(&first, false) {
        return Some(h);
    }
    if after.len() >= 2 {
        let maybe = after[1].as_os_str().to_string_lossy().to_string();
        if is_hex16(&maybe) {
            return Some(maybe);
        }
    }
    None
}

/// 提取 out-dir 中 build/ 下的包名段（`build/<pkg>/<hash>/out` 或老式
/// `build/<pkg>-<hash>`）。用于 build script 编译单元：它们的 `--crate-name`
/// 全部是 `build_script_build`，直接作状态表 key 会互相覆盖导致 GC 误删，
/// 因此改用包名 + 独立 kind `custom-build` 记录。
pub fn extract_pkg_from_out_dir(out_dir: &str) -> Option<String> {
    let p = PathBuf::from(out_dir);
    let comps: Vec<Component> = p.components().collect();
    let pos = comps.iter().position(|c| c.as_os_str() == "build")?;
    let after = &comps[pos + 1..];
    let first = after.first()?.as_os_str().to_string_lossy().to_string();
    if first.is_empty() {
        return None;
    }
    // 老式单层布局 build/<pkg>-<hash16>，去掉 hash 尾巴
    if let Some((pkg, _)) = parse_name_hash(&first, false) {
        return Some(pkg);
    }
    Some(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_hex16_validates_length_and_hex() {
        assert!(is_hex16("abcdef1234567890"));
        assert!(is_hex16("ABCDEF1234567890"));
        assert!(!is_hex16("abcdef123456789")); // 15 chars
        assert!(!is_hex16("abcdef12345678901")); // 17 chars
        assert!(!is_hex16(&"g".repeat(16)));
        assert!(!is_hex16(""));
    }

    #[test]
    fn parse_name_hash_strips_extension() {
        let (name, hash) = parse_name_hash("my_crate-abcdef1234567890.rlib", true).unwrap();
        assert_eq!(name, "my_crate");
        assert_eq!(hash, "abcdef1234567890");
    }

    #[test]
    fn parse_name_hash_no_extension() {
        let (name, hash) = parse_name_hash("my_crate-abcdef1234567890", false).unwrap();
        assert_eq!(name, "my_crate");
        assert_eq!(hash, "abcdef1234567890");
    }

    #[test]
    fn parse_name_hash_rejects_non_hex() {
        assert!(parse_name_hash("my_crate-xyzghijklmnopqrst", false).is_none());
        assert!(parse_name_hash("nohash", false).is_none());
        assert!(parse_name_hash("-abcdef1234567890", false).is_none());
    }

    #[test]
    fn parse_rustc_args_extracts_crate_name_two_forms() {
        let args: Vec<String> = vec!["--crate-name", "foo"]
            .into_iter().map(String::from).collect();
        let parsed = parse_rustc_args(&args);
        assert_eq!(parsed.crate_name.as_deref(), Some("foo"));

        let args: Vec<String> = vec!["--crate-name=bar"]
            .into_iter().map(String::from).collect();
        let parsed = parse_rustc_args(&args);
        assert_eq!(parsed.crate_name.as_deref(), Some("bar"));
    }

    #[test]
    fn parse_rustc_args_extracts_metadata_two_param() {
        let args: Vec<String> = vec!["-C", "metadata=abcdef1234567890"]
            .into_iter().map(String::from).collect();
        let parsed = parse_rustc_args(&args);
        assert_eq!(parsed.metadata_hash.as_deref(), Some("abcdef1234567890"));
    }

    #[test]
    fn parse_rustc_args_extracts_metadata_single_param() {
        let args: Vec<String> = vec!["-Cmetadata=abcdef1234567890"]
            .into_iter().map(String::from).collect();
        let parsed = parse_rustc_args(&args);
        assert_eq!(parsed.metadata_hash.as_deref(), Some("abcdef1234567890"));
    }

    #[test]
    fn parse_rustc_args_extracts_out_dir_two_forms() {
        let args: Vec<String> = vec!["--out-dir", "/tmp/target/debug/build/foo-abc"]
            .into_iter().map(String::from).collect();
        let parsed = parse_rustc_args(&args);
        assert_eq!(parsed.out_dir.as_deref(), Some("/tmp/target/debug/build/foo-abc"));

        let args: Vec<String> = vec!["--out-dir=/tmp/target/debug/build/bar-def"]
            .into_iter().map(String::from).collect();
        let parsed = parse_rustc_args(&args);
        assert_eq!(parsed.out_dir.as_deref(), Some("/tmp/target/debug/build/bar-def"));
    }

    #[test]
    fn parse_rustc_args_classifies_bin() {
        let args: Vec<String> = vec![
            "--crate-name", "mybin",
            "--crate-type", "bin",
            "-C", "metadata=abc",
        ].into_iter().map(String::from).collect();
        let parsed = parse_rustc_args(&args);
        assert_eq!(parsed.kind, UnitKind::Bin);
    }

    #[test]
    fn parse_rustc_args_classifies_test() {
        let args: Vec<String> = vec![
            "--crate-name", "mytest",
            "--test",
            "-C", "metadata=abc",
        ].into_iter().map(String::from).collect();
        let parsed = parse_rustc_args(&args);
        assert!(parsed.is_test);
        assert_eq!(parsed.kind, UnitKind::Test);
    }

    #[test]
    fn parse_rustc_args_classifies_check_when_metadata_only() {
        let args: Vec<String> = vec![
            "--crate-name", "mylib",
            "--crate-type", "lib",
            "--emit", "metadata",
            "-C", "metadata=abc",
        ].into_iter().map(String::from).collect();
        let parsed = parse_rustc_args(&args);
        assert!(parsed.emits_metadata_only);
        assert_eq!(parsed.kind, UnitKind::Check);
    }

    #[test]
    fn parse_rustc_args_classifies_lib_default() {
        let args: Vec<String> = vec![
            "--crate-name", "mylib",
            "--crate-type", "lib",
            "-C", "metadata=abc",
        ].into_iter().map(String::from).collect();
        let parsed = parse_rustc_args(&args);
        assert_eq!(parsed.kind, UnitKind::Lib);
    }

    #[test]
    fn extract_unit_hash_from_two_level_build_dir() {
        let out_dir = "/home/user/project/target/debug/build/my_crate/abcdef1234567890";
        assert_eq!(
            extract_unit_hash(out_dir).as_deref(),
            Some("abcdef1234567890")
        );
    }

    #[test]
    fn extract_unit_hash_from_single_level_build_dir() {
        let out_dir = "/home/user/project/target/debug/build/my_crate-abcdef1234567890";
        assert_eq!(
            extract_unit_hash(out_dir).as_deref(),
            Some("abcdef1234567890")
        );
    }

    #[test]
    fn extract_unit_hash_returns_none_without_build_segment() {
        let out_dir = "/home/user/project/target/debug/deps/my_crate-abcdef1234567890";
        assert!(extract_unit_hash(out_dir).is_none());
    }

    #[test]
    fn extract_unit_hash_returns_none_for_empty_after_build() {
        let out_dir = "/home/user/project/target/debug/build";
        assert!(extract_unit_hash(out_dir).is_none());
    }

    #[test]
    fn extract_pkg_from_out_dir_two_level() {
        let out_dir = "C:/proj/target/debug/build/serde_derive/5d5feb1974a5ac3a/out";
        assert_eq!(
            extract_pkg_from_out_dir(out_dir).as_deref(),
            Some("serde_derive")
        );
    }

    #[test]
    fn extract_pkg_from_out_dir_single_level_with_hash_suffix() {
        // 老式单层布局 build/<pkg>-<hash16>
        let out_dir = "/home/user/project/target/debug/build/serde_derive-5d5feb1974a5ac3a";
        assert_eq!(
            extract_pkg_from_out_dir(out_dir).as_deref(),
            Some("serde_derive")
        );
    }

    #[test]
    fn extract_pkg_from_out_dir_returns_none_without_build_segment() {
        let out_dir = "/home/user/project/target/debug/deps/foo-abcdef1234567890";
        assert!(extract_pkg_from_out_dir(out_dir).is_none());
    }
}
