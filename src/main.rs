#![forbid(unsafe_code)]
use sigmaos_comm::{comm_lines, split_lines, CommOpts};
use std::env;
use std::fs;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "--version") {
        println!("Usage: comm [OPTION]... FILE1 FILE2\n\nCompare two sorted files line by line.\n\n  -1            suppress lines unique to FILE1\n  -2            suppress lines unique to FILE2\n  -3            suppress lines that appear in both\n      --help        display this help and exit\n      --version     output version information and exit");
        return ExitCode::SUCCESS;
    }
    let mut o = CommOpts::default();
    let mut files: Vec<String> = Vec::new();
    for a in &args {
        match a.as_str() {
            "-1" => o.suppress_col1 = true,
            "-2" => o.suppress_col2 = true,
            "-3" => o.suppress_col3 = true,
            s if s.starts_with('-') && s.len() > 1 => {
                for c in s[1..].chars() {
                    match c {
                        '1' => o.suppress_col1 = true,
                        '2' => o.suppress_col2 = true,
                        '3' => o.suppress_col3 = true,
                        _ => {
                            eprintln!("comm: invalid option -- '{c}'");
                            eprintln!("Try 'comm --help' for more information.");
                            return ExitCode::from(1);
                        }
                    }
                }
            }
            _ => files.push(a.clone()),
        }
    }
    if files.len() != 2 {
        eprintln!("comm: missing operand");
        eprintln!("Try 'comm --help' for more information.");
        return ExitCode::from(1);
    }
    let read = |f: &str| -> Result<Vec<String>, String> {
        let data = fs::read(f).map_err(|e| format!("{f}: {e}"))?;
        Ok(split_lines(&data))
    };
    let (a, b) = match (read(&files[0]), read(&files[1])) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("comm: {e}");
            return ExitCode::from(1);
        }
    };
    for row in comm_lines(&a, &b, &o) {
        println!("{row}");
    }
    ExitCode::SUCCESS
}
