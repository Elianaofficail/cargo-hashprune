use std::env;
use std::process::ExitCode;

mod cli;
mod gc;
mod state;
mod util;
mod wrapper;

fn main() -> ExitCode {
    // wrapper 是编译热路径：参数只在栈上切引用，避免整表复制（rustc 参数含
    // 大量长路径，每次调用拷贝几 KB 没有意义）。
    let args: Vec<String> = env::args().collect();
    let mut rest: &[String] = &args[1..];

    // cargo invokes custom subcommands as `cargo-hashprune hashprune <args>`.
    // strip the leading "hashprune" so both `cargo hashprune gc` and
    // `cargo-hashprune gc` work identically.
    if rest.first().map(|s| s == "hashprune").unwrap_or(false) {
        rest = &rest[1..];
    }

    if rest.is_empty() {
        cli::print_help();
        return ExitCode::from(0);
    }

    let first = &rest[0];
    let is_subcommand = matches!(
        first.as_str(),
        "gc" | "status" | "install" | "help" | "--help" | "-h" | "-V" | "--version"
    );

    if is_subcommand {
        match cli::run(rest) {
            Ok(code) => code,
            Err(e) => {
                eprintln!("cargo-hashprune: {e:#}");
                ExitCode::from(1)
            }
        }
    } else {
        match wrapper::run(rest) {
            Ok(code) => ExitCode::from(code as u8),
            Err(e) => {
                eprintln!("cargo-hashprune wrapper error: {e:#}");
                ExitCode::from(1)
            }
        }
    }
}
