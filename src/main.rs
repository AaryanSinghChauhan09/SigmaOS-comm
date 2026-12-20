// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]
//! CLI for the SigmaOS `comm` port — faithful to GNU coreutils comm:
//! getopt_long emulation (`123z` + long options, permuting),
//! `--output-delimiter`, `--total`, `--check-order`/`--nocheck-order`,
//! `-z`, `-` shared standard input, and GNU-identical diagnostics.

use sigmaos_comm::{
    comm_compare, os_error_text, quotef, write_total, CheckOrder, CommConfig, CompareError, Diag,
    LineSource, SharedStdin, StdinHandle,
};
use std::env;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufReader, Write};
use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;

const VERSION: &str = "comm (GNU coreutils) 9.4\n\
Copyright (C) 2023 Free Software Foundation, Inc.\n\
License GPLv3+: GNU GPL version 3 or later <https://gnu.org/licenses/gpl.html>.\n\
This is free software: you are free to change and redistribute it.\n\
There is NO WARRANTY, to the extent permitted by law.\n\
\n\
Written by Richard M. Stallman and David MacKenzie.\n";

const HELP_TEMPLATE: &str = r#"Usage: {prog} [OPTION]... FILE1 FILE2
Compare sorted files FILE1 and FILE2 line by line.

When FILE1 or FILE2 (not both) is -, read standard input.

With no options, produce three-column output.  Column one contains
lines unique to FILE1, column two contains lines unique to FILE2,
and column three contains lines common to both files.

  -1                      suppress column 1 (lines unique to FILE1)
  -2                      suppress column 2 (lines unique to FILE2)
  -3                      suppress column 3 (lines that appear in both files)

      --check-order       check that the input is correctly sorted, even
                            if all input lines are pairable
      --nocheck-order     do not check that the input is correctly sorted
      --output-delimiter=STR  separate columns with STR
      --total             output a summary
  -z, --zero-terminated   line delimiter is NUL, not newline
      --help        display this help and exit
      --version     output version information and exit

Note, comparisons honor the rules specified by 'LC_COLLATE'.

Examples:
  comm -12 file1 file2  Print only lines present in both file1 and file2.
  comm -3 file1 file2  Print lines in file1 not in file2, and vice versa.

GNU coreutils online help: <https://www.gnu.org/software/coreutils/>
Full documentation <https://www.gnu.org/software/coreutils/comm>
or available locally via: info '(coreutils) comm invocation'
"#;

fn help_text() -> String {
    with_translation_line(&HELP_TEMPLATE.replace("{prog}", &prog()))
}

fn prog() -> String {
    env::args_os()
        .next()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "comm".into())
}

/// quote(): locale quoting style — ‘…’ in UTF-8 locales, '…' otherwise.
fn lquote(name: &[u8]) -> Vec<u8> {
    sigmaos_comm::quote_locale(name)
}

fn try_help() -> ! {
    eprintln!("Try '{} --help' for more information.", prog());
    std::process::exit(1);
}

fn fatal(msg: &str) -> ! {
    eprintln!("{}: {}", prog(), msg);
    std::process::exit(1);
}

// ---- getopt_long emulation ("123z", permuting) ----

#[derive(Clone, Copy, PartialEq, Eq)]
enum LongKind {
    CheckOrder,
    NoCheckOrder,
    OutputDelimiter,
    Total,
    ZeroTerminated,
    Help,
    Version,
}

const LONGOPTS: &[(&str, LongKind, bool)] = &[
    ("check-order", LongKind::CheckOrder, false),
    ("nocheck-order", LongKind::NoCheckOrder, false),
    ("output-delimiter", LongKind::OutputDelimiter, true),
    ("total", LongKind::Total, false),
    ("zero-terminated", LongKind::ZeroTerminated, false),
    ("help", LongKind::Help, false),
    ("version", LongKind::Version, false),
];

fn canonical_name(k: LongKind) -> &'static str {
    match k {
        LongKind::CheckOrder => "check-order",
        LongKind::NoCheckOrder => "nocheck-order",
        LongKind::OutputDelimiter => "output-delimiter",
        LongKind::Total => "total",
        LongKind::ZeroTerminated => "zero-terminated",
        LongKind::Help => "help",
        LongKind::Version => "version",
    }
}

fn resolve_long(name: &[u8], disp: &[u8]) -> Result<(LongKind, bool), String> {
    let n = String::from_utf8_lossy(name);
    let matches: Vec<(LongKind, bool)> = LONGOPTS
        .iter()
        .filter(|(lname, _, _)| lname.starts_with(n.as_ref()))
        .map(|(_, k, a)| (*k, *a))
        .collect();
    let names: Vec<&str> = LONGOPTS
        .iter()
        .filter(|(lname, _, _)| lname.starts_with(n.as_ref()))
        .map(|(lname, _, _)| *lname)
        .collect();
    match names.len() {
        0 => Err(format!(
            "unrecognized option '--{}'",
            String::from_utf8_lossy(disp)
        )),
        1 => Ok(matches[0]),
        _ => {
            let poss: Vec<String> = names.iter().map(|s| format!("'--{}'", s)).collect();
            Err(format!(
                "option '--{}' is ambiguous; possibilities: {}",
                String::from_utf8_lossy(disp),
                poss.join(" ")
            ))
        }
    }
}

struct Opts {
    cfg: CommConfig,
    delim_arg: Option<Vec<u8>>,
    files: Vec<Vec<u8>>,
    help: bool,
    version: bool,
}

fn getopt_error(msg: String) -> ! {
    eprintln!("{}: {}", prog(), msg);
    try_help();
}

fn apply(o: &mut Opts, kind: LongKind, arg: Option<&[u8]>) {
    match kind {
        LongKind::CheckOrder => o.cfg.check_order = CheckOrder::Enabled,
        LongKind::NoCheckOrder => o.cfg.check_order = CheckOrder::Disabled,
        LongKind::Total => o.cfg.total = true,
        LongKind::ZeroTerminated => o.cfg.delim = 0,
        LongKind::Help => o.help = true,
        LongKind::Version => o.version = true,
        LongKind::OutputDelimiter => {
            let a = arg.unwrap_or(b"");
            // GNU: col_sep_len = *optarg ? strlen(optarg) : 1 — an
            // empty argument yields a single NUL separator byte.
            let new_sep: Vec<u8> = if a.is_empty() { vec![0] } else { a.to_vec() };
            if o.delim_arg.is_some() && o.delim_arg.as_deref() != Some(&new_sep[..]) {
                fatal("multiple output delimiters specified");
            }
            o.delim_arg = Some(new_sep);
        }
    }
}

fn parse_args(args: &[OsString]) -> Opts {
    let mut o = Opts {
        cfg: CommConfig::default(),
        delim_arg: None,
        files: Vec::new(),
        help: false,
        version: false,
    };
    let raw: Vec<&[u8]> = args.iter().map(|a| a.as_bytes()).collect();

    // GNU getopt permutes: options may follow operands.
    let mut i = 1usize;
    let mut end_opts = false;
    while i < raw.len() {
        let a = raw[i];
        if !end_opts && a.len() > 1 && a[0] == b'-' {
            if a == b"--" {
                end_opts = true;
                i += 1;
                continue;
            }
            if a.starts_with(b"--") {
                let body = &a[2..];
                let eq = body.iter().position(|&b| b == b'=');
                let (name, inline) = match eq {
                    Some(pos) => (&body[..pos], Some(&body[pos + 1..])),
                    None => (body, None),
                };
                let (kind, has_arg) = match resolve_long(name, body) {
                    Ok(k) => k,
                    Err(mut e) => {
                        if e.starts_with("unrecognized option") {
                            e = format!(
                                "unrecognized option '--{}'",
                                String::from_utf8_lossy(body)
                            );
                        }
                        getopt_error(e);
                    }
                };
                let val: Option<Vec<u8>> = if has_arg {
                    match inline {
                        Some(v) => Some(v.to_vec()),
                        None => {
                            if i + 1 < raw.len() {
                                i += 1;
                                Some(raw[i].to_vec())
                            } else {
                                getopt_error(format!(
                                    "option '--{}' requires an argument",
                                    canonical_name(kind)
                                ));
                            }
                        }
                    }
                } else {
                    if inline.is_some() {
                        getopt_error(format!(
                            "option '--{}' doesn't allow an argument",
                            canonical_name(kind)
                        ));
                    }
                    None
                };
                apply(&mut o, kind, val.as_deref());
            } else {
                // short cluster: only '1' '2' '3' 'z'
                for &c in &a[1..] {
                    match c {
                        b'1' => o.cfg.only_file_1 = false,
                        b'2' => o.cfg.only_file_2 = false,
                        b'3' => o.cfg.both = false,
                        b'z' => o.cfg.delim = 0,
                        _ => getopt_error(format!("invalid option -- '{}'", c as char)),
                    }
                }
            }
            i += 1;
            continue;
        }
        o.files.push(a.to_vec());
        i += 1;
    }
    o
}

/// One opened input: either a real file or a shared-stdin handle.
enum Input {
    File(BufReader<File>),
    Stdin(StdinHandle<io::Stdin>),
}

impl LineSource for Input {
    fn read_record(&mut self, delim: u8, buf: &mut Vec<u8>) -> io::Result<bool> {
        match self {
            Input::File(r) => r.read_record(delim, buf),
            Input::Stdin(h) => h.read_record(delim, buf),
        }
    }
}

fn open_input(name: &[u8], shared: &SharedStdin<io::Stdin>) -> io::Result<Input> {
    if name == b"-" {
        Ok(Input::Stdin(shared.handle()))
    } else {
        File::open(std::ffi::OsStr::from_bytes(name)).map(|f| Input::File(BufReader::new(f)))
    }
}

/// Whether the resolved LC_MESSAGES locale name starts with "en_", which
/// suppresses the translation-bugs line in GNU --help output
/// (coreutils emit_ancillary_info). LC_ALL > LC_MESSAGES > LANG; an
/// "en_*" locale that is not installed resolves to "C" instead.
fn lc_messages_is_en() -> bool {
    let candidate = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(std::env::var_os)
        .find(|v| !v.is_empty())
        .map(|v| v.to_string_lossy().into_owned())
        .unwrap_or_else(|| "C".to_string());
    candidate.starts_with("en_") && locale_installed(&candidate)
}

fn locale_installed(name: &str) -> bool {
    use std::sync::OnceLock;
    static LIST: OnceLock<Vec<String>> = OnceLock::new();
    let list = LIST.get_or_init(|| {
        std::process::Command::new("locale")
            .arg("-a")
            .output()
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    });
    let want = split_locale(name);
    list.iter()
        .map(|e| split_locale(e.trim()))
        .any(|(l, c)| l == want.0 && c == want.1)
}

fn split_locale(name: &str) -> (String, String) {
    match name.split_once('.') {
        Some((l, c)) => (l.to_string(), normalize_codeset(c)),
        None => (name.to_string(), String::new()),
    }
}

fn normalize_codeset(codeset: &str) -> String {
    codeset
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Insert the translation-bugs line after the online-help footer when
/// the locale calls for it, mirroring coreutils emit_ancillary_info().
fn with_translation_line(help: &str) -> String {
    if lc_messages_is_en() {
        return help.to_string();
    }
    const ANCHOR: &str = "GNU coreutils online help: <https://www.gnu.org/software/coreutils/>\n";
    help.replacen(
        ANCHOR,
        &format!("{ANCHOR}Report any translation bugs to <https://translationproject.org/team/>\n"),
        1,
    )
}

fn main() -> ExitCode {
    let args: Vec<OsString> = env::args_os().collect();
    let mut o = parse_args(&args);

    if o.help {
        print!("{}", help_text());
        return ExitCode::SUCCESS;
    }
    if o.version {
        print!("{}", VERSION);
        return ExitCode::SUCCESS;
    }

    // Operand count checks, GNU order: missing → missing-after → extra.
    if o.files.len() < 2 {
        if o.files.is_empty() {
            eprintln!("{}: missing operand", prog());
        } else {
            let mut m = prog().into_bytes();
            m.extend_from_slice(b": missing operand after ");
            m.extend_from_slice(&lquote(&o.files[o.files.len() - 1]));
            m.push(b'\n');
            let _ = io::stderr().write_all(&m);
        }
        try_help();
    }
    if o.files.len() > 2 {
        let mut m = prog().into_bytes();
        m.extend_from_slice(b": extra operand ");
        m.extend_from_slice(&lquote(&o.files[2]));
        m.push(b'\n');
        let _ = io::stderr().write_all(&m);
        try_help();
    }

    if let Some(sep) = o.delim_arg.take() {
        o.cfg.col_sep = sep;
    }

    // Open both inputs. GNU primes file1's first line *before* opening
    // file2, but open errors dominate observably identical diagnostics.
    let shared = SharedStdin::new(io::stdin());
    let mut inputs = Vec::with_capacity(2);
    for n in &o.files {
        match open_input(n, &shared) {
            Ok(inp) => inputs.push((n.clone(), inp)),
            Err(e) => {
                // find which name failed
                let idx = inputs.len();
                let mut msg = prog().into_bytes();
                msg.extend_from_slice(b": ");
                msg.extend_from_slice(&quotef(&o.files[idx]));
                msg.extend_from_slice(b": ");
                msg.extend_from_slice(os_error_text(&e).as_bytes());
                msg.push(b'\n');
                let _ = io::stderr().write_all(&msg);
                std::process::exit(1);
            }
        }
    }

    let dash_count = o.files.iter().filter(|n| n.as_slice() == b"-").count();
    let (name0, mut in0) = inputs.remove(0);
    let (name1, mut in1) = inputs.remove(0);
    let names = [name0, name1];

    let mut out = io::stdout().lock();
    let mut code = 0u8;
    let mut se = io::stderr().lock();

    let result = comm_compare(&mut in0, &mut in1, &o.cfg, &mut out, &mut |d| match d {
        Diag::DisorderWarning { file } => {
            let _ = writeln!(se, "{}: file {} is not in sorted order", prog(), file);
        }
    });
    let _ = out.flush();

    match result {
        Ok((totals, warned)) => {
            // GNU fcloses both streams before the summary; a second
            // fclose of stdin ("- -") fails with EBADF and preempts
            // both --total output and the disorder exit.
            if dash_count == 2 {
                let _ = writeln!(se, "{}: -: Bad file descriptor", prog());
                code = 1;
            } else {
                if o.cfg.total && write_total(&mut out, &o.cfg, &totals).is_err() {
                    let _ = writeln!(se, "{}: write error", prog());
                    code = 1;
                }
                let _ = out.flush();
                if warned[0] || warned[1] {
                    let _ = writeln!(se, "{}: input is not in sorted order", prog());
                    code = 1;
                }
            }
        }
        Err(CompareError::Read { file, msg }) => {
            {
                let mut m = prog().into_bytes();
                m.extend_from_slice(b": ");
                m.extend_from_slice(&quotef(&names[file - 1]));
                m.extend_from_slice(b": ");
                m.extend_from_slice(msg.as_bytes());
                m.push(b'\n');
                let _ = se.write_all(&m);
            }
            code = 1;
        }
        Err(CompareError::Write) => {
            let _ = writeln!(se, "{}: write error", prog());
            code = 1;
        }
        Err(CompareError::FatalDisorder { file }) => {
            let _ = writeln!(se, "{}: file {} is not in sorted order", prog(), file);
            code = 1;
        }
    }
    ExitCode::from(code)
}
