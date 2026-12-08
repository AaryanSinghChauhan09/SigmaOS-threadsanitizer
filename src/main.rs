//! threadsanitizer — multicall CLI over system backend(s).
use std::env;
use std::ffi::OsString;
use std::process::ExitCode;

const B0: &[&str] = &["clang", "clang++"];
const B1: &[&str] = &["llvm-symbolizer", "llvm-addr2line"];
const B2: &[&str] = &["clang", "clang++", "llvm-symbolizer"];
const MAP: &[(&str, &[&str])] = &[("build", B0), ("symbolize", B1), ("*", B2)];

fn try_run(backends: &[&str], args: &[OsString]) -> ExitCode {
    for b in backends {
        match threadsanitizer::run_backend(b, args) {
            Ok(Some(st)) => return ExitCode::from(if st.success() { 0 } else { 1 }),
            Ok(None) => continue,
            Err(e) => {
                eprintln!("threadsanitizer: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    eprintln!(
        "threadsanitizer: no backend found (tried: {})",
        backends.join(", ")
    );
    ExitCode::FAILURE
}

fn main() -> ExitCode {
    let argv0 = env::args().next().unwrap_or_default();
    let base = std::path::Path::new(&argv0)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let mut args: Vec<OsString> = env::args_os().skip(1).collect();
    if MAP.iter().any(|(c, _)| *c == base) {
        let backends: &[&str] = MAP
            .iter()
            .find(|(c, _)| *c == base)
            .map(|(_, b)| *b)
            .unwrap_or(&[]);
        return try_run(backends, &args);
    }
    if !args.is_empty() {
        let first = args[0].to_string_lossy().to_string();
        if let Some((_, backends)) = MAP.iter().find(|(c, _)| *c == first) {
            args.remove(0);
            return try_run(backends, &args);
        }
    }
    let backends: &[&str] = MAP
        .iter()
        .find(|(c, _)| *c == "*")
        .map(|(_, b)| *b)
        .unwrap_or(&[]);
    if backends.is_empty() {
        eprintln!("usage: threadsanitizer <command> [args]");
        return ExitCode::from(2);
    }
    try_run(backends, &args)
}
