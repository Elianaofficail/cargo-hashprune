use anyhow::Result;
use std::path::PathBuf;
use std::process::ExitCode;

use crate::gc::{self, GcOptions};
use crate::state::StateFile;

pub fn run(args: &[String]) -> Result<ExitCode> {
    if args.is_empty() {
        print_help();
        return Ok(ExitCode::from(0));
    }
    match args[0].as_str() {
        "help" | "--help" | "-h" => {
            print_help();
            Ok(ExitCode::from(0))
        }
        "-V" | "--version" => {
            println!("cargo-hashprune {}", env!("CARGO_PKG_VERSION"));
            Ok(ExitCode::from(0))
        }
        "gc" => gc_cmd(&args[1..]),
        "status" => status_cmd(&args[1..]),
        "install" => install_cmd(&args[1..]),
        other => {
            eprintln!("unknown subcommand: {other}");
            print_help();
            Ok(ExitCode::from(2))
        }
    }
}

fn gc_cmd(args: &[String]) -> Result<ExitCode> {
    let mut opts = GcOptions::default();
    let mut target_dir = std::env::var("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| find_target_dir());

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dry-run" => opts.dry_run = true,
            "--aggressive" => opts.aggressive = true,
            "--target-dir" => {
                if i + 1 < args.len() {
                    target_dir = PathBuf::from(&args[i + 1]);
                    i += 1;
                }
            }
            s if s.starts_with("--target-dir=") => {
                target_dir = PathBuf::from(&s["--target-dir=".len()..]);
            }
            other => {
                if !other.is_empty() {
                    eprintln!("warning: unknown gc option: {other}");
                }
            }
        }
        i += 1;
    }

    let report = gc::run(&target_dir, &opts)?;
    println!(
        "gc: scanned={}, removed={}, kept={}, errors={}",
        report.scanned, report.removed, report.kept, report.errors
    );
    if opts.dry_run {
        println!("(dry-run: no files were actually deleted)");
    }
    Ok(ExitCode::from(if report.errors > 0 { 1 } else { 0 }))
}

fn status_cmd(args: &[String]) -> Result<ExitCode> {
    let target_dir = args
        .iter()
        .find_map(|a| a.strip_prefix("--target-dir=").map(str::to_string))
        .map(PathBuf::from)
        .unwrap_or_else(find_target_dir);

    let state = StateFile::load(&target_dir)?;
    println!("target_dir: {}", target_dir.display());
    println!("latest unit hash entries: {}", state.latest_unit.len());
    let mut keys: Vec<(&String, &String)> = state.latest_unit.iter().collect();
    keys.sort();
    for (k, v) in keys {
        println!("  {k} -> {v}");
    }
    Ok(ExitCode::from(0))
}

fn install_cmd(_args: &[String]) -> Result<ExitCode> {
    println!("Add the following to ~/.cargo/config.toml (or .cargo/config.toml in your project):");
    println!();
    println!("  [build]");
    println!("  rustc-wrapper = \"cargo-hashprune\"");
    println!();
    println!("Recommended first-time setup:");
    println!("  1. cargo clean   (so the wrapper records every active artifact)");
    println!("  2. build your project once");
    println!("  3. set rust-analyzer.cargo.targetDir = true in VSCode so RA check");
    println!("     artifacts stay out of the main target directory.");
    println!();
    println!("By default the wrapper runs GC after each successful rustc call with a");
    println!("10s cooldown; when a unit hash is superseded, GC runs immediately.");
    println!("Set HASHPRUNE_NO_AUTO_GC=1 to disable auto-GC.");
    Ok(ExitCode::from(0))
}

fn find_target_dir() -> PathBuf {
    let mut cur = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    loop {
        let candidate = cur.join("target");
        if candidate.is_dir() {
            return candidate;
        }
        if !cur.pop() {
            return PathBuf::from("target");
        }
    }
}

pub fn print_help() {
    println!("cargo-hashprune {}", env!("CARGO_PKG_VERSION"));
    println!();
    println!("A rustc-wrapper that keeps exactly one copy of build artifacts per unit:");
    println!("old per-hash dirs from dependency/config changes and stale incremental");
    println!("sessions are pruned automatically, without breaking incremental builds.");
    println!();
    println!("USAGE (wrapper mode, called by Cargo automatically):");
    println!("  cargo-hashprune <rustc> <rustc-args...>");
    println!();
    println!("USAGE (subcommand mode):");
    println!("  cargo hashprune gc [--dry-run] [--aggressive] [--target-dir DIR]");
    println!("  cargo hashprune status [--target-dir DIR]");
    println!("  cargo hashprune install");
    println!("  cargo hashprune help");
    println!();
    println!("OPTIONS:");
    println!("  --dry-run      only print what would be removed");
    println!("  --aggressive   also prune crates the wrapper has never recorded, and keep");
    println!("                 only 1 incremental session per crate (default 3).");
    println!("                 WARNING: may delete fresh-reused deps -> full rebuild once.");
    println!();
    println!("ENV:");
    println!("  HASHPRUNE_NO_AUTO_GC=1  disable the wrapper's auto-GC");
    println!("  HASHPRUNE_DEBUG=1       enable debug log (hashprune-debug.log)");
}
