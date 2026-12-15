// SPDX-License-Identifier: GPL-3.0-or-later
//! Integration tests for the SigmaOS `comm` port (AAA pattern).
//!
//! Unit-level coverage of the merge engine over in-memory sources,
//! plus binary-level differential tests asserting byte-identical
//! stdout/stderr/exit status vs GNU `comm`.

use sigmaos_comm::os_error_text;
use sigmaos_comm::{
    comm_compare, line_cmp_pub, write_total, CheckOrder, CommConfig, CompareError, Diag,
    SharedStdin,
};
use std::cmp::Ordering;
use std::io::{Cursor, Write};
use std::process::{Command, Output, Stdio};

fn run_comm_bytes(
    a: &[u8],
    b: &[u8],
    cfg: &CommConfig,
) -> (Vec<u8>, Vec<Diag>, [bool; 2], Option<CompareError>) {
    let mut ra = Cursor::new(a.to_vec());
    let mut rb = Cursor::new(b.to_vec());
    let mut out = Vec::new();
    let mut diags = Vec::new();
    let r = comm_compare(&mut ra, &mut rb, cfg, &mut out, &mut |d| diags.push(d));
    match r {
        Ok((_t, warned)) => (out, diags, warned, None),
        Err(e) => (out, diags, [false, false], Some(e)),
    }
}

// ---------------------------------------------------------------------------
// line_cmp (pub re-export for tests via line_cmp_pub)
// ---------------------------------------------------------------------------

#[test]
fn line_cmp_drops_trailing_delimiter_and_tiebreaks_on_length() {
    // Arrange & Act & Assert
    assert_eq!(line_cmp_pub(b"a\n", b"a\n"), Ordering::Equal);
    assert_eq!(line_cmp_pub(b"a\n", b"b\n"), Ordering::Less);
    assert_eq!(line_cmp_pub(b"ab\n", b"a\n"), Ordering::Greater);
    // Unterminated-final-line quirk is handled upstream (delim appended);
    // raw buffers still compare length-1 prefix + full length.
    assert_eq!(line_cmp_pub(b"a", b"a\n"), Ordering::Less);
}

#[test]
fn os_error_text_strips_rust_suffix() {
    // Arrange
    let e = std::io::Error::from_raw_os_error(2);
    // Act & Assert
    assert!(!os_error_text(&e).contains("os error"));
}

// ---------------------------------------------------------------------------
// comm_compare — three-column merge
// ---------------------------------------------------------------------------

#[test]
fn default_three_column_output() {
    // Arrange
    let cfg = CommConfig::default();
    // Act
    let (out, _d, _w, err) = run_comm_bytes(b"a\nb\nc\nd\n", b"b\nc\ne\n", &cfg);
    // Assert
    assert!(err.is_none());
    assert_eq!(out, b"a\n\t\tb\n\t\tc\nd\n\te\n");
}

#[test]
fn suppression_flags_remove_columns() {
    // Arrange & Act & Assert — -1 keeps cols 2+3
    let cfg = CommConfig {
        only_file_1: false,
        ..Default::default()
    };
    let (out, _, _, _) = run_comm_bytes(b"a\nb\n", b"b\nc\n", &cfg);
    assert_eq!(out, b"\tb\nc\n");

    // -2 keeps cols 1+3 (common lines get one leading separator)
    let cfg = CommConfig {
        only_file_2: false,
        ..Default::default()
    };
    let (out, _, _, _) = run_comm_bytes(b"a\nb\n", b"b\nc\n", &cfg);
    assert_eq!(out, b"a\n\tb\n");

    // -3 keeps cols 1+2
    let cfg = CommConfig {
        both: false,
        ..Default::default()
    };
    let (out, _, _, _) = run_comm_bytes(b"a\nb\n", b"b\nc\n", &cfg);
    assert_eq!(out, b"a\n\tc\n");
}

#[test]
fn all_columns_suppressed_produces_no_output_but_counts() {
    // Arrange
    let cfg = CommConfig {
        only_file_1: false,
        only_file_2: false,
        both: false,
        total: true,
        ..Default::default()
    };
    // Act
    let (mut out, _, _, err) = run_comm_bytes(b"a\nb\n", b"b\nc\n", &cfg);
    // Assert — merge emits nothing; the summary is written by the
    // caller after the fclose checks (write_total).
    assert!(err.is_none());
    assert_eq!(out, b"");
    write_total(
        &mut out,
        &cfg,
        &sigmaos_comm::Totals {
            col1: 1,
            col2: 1,
            both: 1,
        },
    )
    .unwrap();
    assert_eq!(out, b"1\t1\t1\ttotal\n");
}

#[test]
fn output_delimiter_multi_byte_and_nul() {
    // Arrange
    let cfg = CommConfig {
        col_sep: b"::".to_vec(),
        ..Default::default()
    };
    // Act
    let (out, _, _, _) = run_comm_bytes(b"a\nb\n", b"b\nc\n", &cfg);
    // Assert
    assert_eq!(out, b"a\n::::b\n::c\n");

    // empty delimiter → single NUL byte
    let cfg = CommConfig {
        col_sep: vec![0],
        ..Default::default()
    };
    let (out, _, _, _) = run_comm_bytes(b"a\nb\n", b"c\n", &cfg);
    assert_eq!(out, b"a\nb\n\0c\n");
}

#[test]
fn total_summary_counts_all_classes() {
    // Arrange
    let cfg = CommConfig {
        total: true,
        col_sep: b"|".to_vec(),
        ..Default::default()
    };
    // Act
    let (mut out, _, _, _) = run_comm_bytes(b"a\nb\nc\n", b"b\nc\nd\n", &cfg);
    // Assert — body uses col_sep "|" as the column separator
    assert_eq!(out, b"a\n||b\n||c\n|d\n");
    write_total(
        &mut out,
        &cfg,
        &sigmaos_comm::Totals {
            col1: 1,
            col2: 1,
            both: 2,
        },
    )
    .unwrap();
    assert_eq!(out, b"a\n||b\n||c\n|d\n1|1|2|total\n");
}

#[test]
fn zero_terminated_mode() {
    // Arrange
    let cfg = CommConfig {
        delim: 0,
        ..Default::default()
    };
    // Act
    let (out, _, _, _) = run_comm_bytes(b"a\0b\0", b"b\0c\0", &cfg);
    // Assert
    assert_eq!(out, b"a\0\t\tb\0\tc\0");
}

#[test]
fn unterminated_final_line_gets_delimiter_appended() {
    // Arrange — gnulib readlinebuffer appends the delimiter at EOF
    let cfg = CommConfig::default();
    // Act
    let (out, _, _, _) = run_comm_bytes(b"a", b"b\n", &cfg);
    // Assert — "a" stored as "a\n"; lines differ → col1 + col2
    assert_eq!(out, b"a\n\tb\n");
}

#[test]
fn empty_files_produce_no_output() {
    // Arrange & Act & Assert
    let (out, _, _, err) = run_comm_bytes(b"", b"", &CommConfig::default());
    assert!(err.is_none());
    assert_eq!(out, b"");
}

#[test]
fn duplicate_lines_pair_up() {
    // Arrange & Act & Assert
    let (out, _, _, _) = run_comm_bytes(b"a\na\nb\n", b"a\nb\nb\n", &CommConfig::default());
    assert_eq!(out, b"\t\ta\na\n\t\tb\n\tb\n");
}

#[test]
fn shared_stdin_handles_interleave() {
    // Arrange — two "-" operands share one stream
    let shared = SharedStdin::new(&b"s1\ns2\ns3\n"[..]);
    let mut h1 = shared.handle();
    let mut h2 = shared.handle();
    let cfg = CommConfig::default();
    let mut out = Vec::new();
    let mut diags = Vec::new();
    // Act
    let r = comm_compare(&mut h1, &mut h2, &cfg, &mut out, &mut |d| diags.push(d));
    // Assert — alternating lines from the single stream merge as
    // file1={s1,s3}, file2={s2}: s1 col1, s2 col2, s3 col1
    assert!(r.is_ok());
    assert_eq!(out, b"s1\n\ts2\ns3\n");
}

// ---------------------------------------------------------------------------
// Disorder checking
// ---------------------------------------------------------------------------

#[test]
fn default_mode_warns_only_after_unpairable_line() {
    // Arrange — file1 is disordered but fully pairable → no warning.
    // file2 has an unpairable line → warning enabled for subsequent
    // disorder detection.
    let cfg = CommConfig {
        check_order: CheckOrder::Default,
        ..Default::default()
    };
    // file1: "b\na\n" disordered; file2: "a\n" pairable with "a"? lines
    // differ so unpairable exists → disorder should warn once.
    let (out, diags, warned, err) = run_comm_bytes(b"b\na\n", b"a\n", &cfg);
    assert!(err.is_none());
    // GNU: disorder in file1 detected during refill after unpairable
    // 'b' line seen → one warning, exit-status flag set.
    assert_eq!(diags, vec![Diag::DisorderWarning { file: 1 }]);
    assert_eq!(warned, [true, false]);
    let _ = out;
}

#[test]
fn check_order_enabled_is_fatal_on_disorder() {
    // Arrange
    let cfg = CommConfig {
        check_order: CheckOrder::Enabled,
        ..Default::default()
    };
    // Act
    let (_out, _d, _w, err) = run_comm_bytes(b"b\na\n", b"z\n", &cfg);
    // Assert
    assert!(matches!(err, Some(CompareError::FatalDisorder { file: 1 })));
}

#[test]
fn check_order_disabled_never_warns() {
    // Arrange
    let cfg = CommConfig {
        check_order: CheckOrder::Disabled,
        ..Default::default()
    };
    // Act
    let (_out, diags, warned, err) = run_comm_bytes(b"b\na\n", b"z\n", &cfg);
    // Assert
    assert!(err.is_none());
    assert!(diags.is_empty());
    assert_eq!(warned, [false, false]);
}

#[test]
fn sorted_input_never_warns_even_with_check_order() {
    // Arrange
    let cfg = CommConfig {
        check_order: CheckOrder::Enabled,
        ..Default::default()
    };
    // Act
    let (_out, diags, warned, err) = run_comm_bytes(b"a\nb\n", b"b\nc\n", &cfg);
    // Assert
    assert!(err.is_none());
    assert!(diags.is_empty());
    assert_eq!(warned, [false, false]);
}

// ---------------------------------------------------------------------------
// Binary-level differential tests vs GNU comm
// ---------------------------------------------------------------------------

fn comm_shim_dir(gnu: bool) -> std::path::PathBuf {
    static OURS: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    static GNU: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    let slot = if gnu { &GNU } else { &OURS };
    slot.get_or_init(|| {
        let tag = if gnu { "gnu" } else { "sigmaos" };
        let dir =
            std::env::temp_dir().join(format!("sigmaos-comm-{tag}-shim-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let link = dir.join("comm");
        let _ = std::fs::remove_file(&link);
        let target = if gnu {
            "/usr/bin/comm"
        } else {
            env!("CARGO_BIN_EXE_comm")
        };
        std::os::unix::fs::symlink(target, &link).unwrap();
        dir
    })
    .clone()
}

fn run_comm(
    prog_path: &std::path::Path,
    args: &[&str],
    cwd: &std::path::Path,
    input: &[u8],
) -> Output {
    let mut child = Command::new("comm")
        .args(args)
        .current_dir(cwd)
        .env("PATH", format!("{}:/usr/bin:/bin", prog_path.display()))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

fn assert_same(args: &[&str], dir: &std::path::Path, input: &[u8]) {
    let gnu = run_comm(&comm_shim_dir(true), args, dir, input);
    let ours = run_comm(&comm_shim_dir(false), args, dir, input);
    assert_eq!(
        ours.status.code(),
        gnu.status.code(),
        "exit code differs for {args:?}: ours={:?} gnu={:?}",
        ours.status.code(),
        gnu.status.code()
    );
    assert_eq!(
        ours.stdout,
        gnu.stdout,
        "stdout differs for {args:?}\ngnu: {:?}\nours: {:?}",
        String::from_utf8_lossy(&gnu.stdout),
        String::from_utf8_lossy(&ours.stdout)
    );
    assert_eq!(
        ours.stderr,
        gnu.stderr,
        "stderr differs for {args:?}\ngnu: {:?}\nours: {:?}",
        String::from_utf8_lossy(&gnu.stderr),
        String::from_utf8_lossy(&ours.stderr)
    );
}

#[test]
fn binary_matches_gnu_matrix() {
    // Arrange — fixture files
    let dir = std::env::temp_dir().join(format!("sigmaos-comm-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("f1"), "a\nb\nc\nd\n").unwrap();
    std::fs::write(dir.join("f2"), "b\nc\ne\n").unwrap();
    std::fs::write(dir.join("f3"), "a\nc\n").unwrap();
    std::fs::write(dir.join("dup1"), "a\na\nb\n").unwrap();
    std::fs::write(dir.join("dup2"), "a\nb\nb\n").unwrap();
    std::fs::write(dir.join("dis1"), "m\nz\na\n").unwrap();
    std::fs::write(dir.join("dis2"), "q\n").unwrap();
    std::fs::write(dir.join("dis3"), "b\na\n").unwrap();
    std::fs::write(dir.join("srt"), "a\nb\nc\n").unwrap();
    std::fs::write(dir.join("srt2"), "d\ne\nf\n").unwrap();
    std::fs::write(dir.join("ne1"), "noeol1").unwrap();
    std::fs::write(dir.join("ne2"), "noeol2\n").unwrap();
    std::fs::write(dir.join("empty"), "").unwrap();
    std::fs::write(dir.join("nl"), "\n").unwrap();
    std::fs::write(dir.join("z1"), b"p\0q\0").unwrap();
    std::fs::write(dir.join("z2"), b"q\0r\0").unwrap();

    let cases: &[&[&str]] = &[
        &["f1", "f2"],
        &["-1", "f1", "f2"],
        &["-2", "f1", "f2"],
        &["-3", "f1", "f2"],
        &["-12", "f1", "f2"],
        &["-13", "f1", "f2"],
        &["-23", "f1", "f2"],
        &["-123", "f1", "f2"],
        &["-1", "-2", "-3", "f1", "f2"],
        &["--output-delimiter=X", "f1", "f2"],
        &["--output-delimiter=::", "f1", "f2"],
        &["--output-delimiter=", "f1", "f2"],
        &["--output-delimiter", "X", "f1", "f2"],
        &["--output-delimiter=X", "--output-delimiter=X", "f1", "f2"],
        &["--output-delimiter=X", "--output-delimiter=Y", "f1", "f2"],
        &["--total", "f1", "f2"],
        &["--total", "-3", "dup1", "dup2"],
        &["-z", "z1", "z2"],
        &["-z", "--total", "z1", "z2"],
        &["-z", "-1", "z1", "z2"],
        &["dup1", "dup2"],
        &["-3", "dup1", "dup2"],
        &["dis1", "dis2"],
        &["--check-order", "dis1", "dis2"],
        &["--nocheck-order", "dis1", "dis2"],
        &["--check-order", "srt", "srt2"],
        &["dis3", "f3"],
        &["--check-order", "dis3", "f3"],
        &["ne1", "ne2"],
        &["-3", "ne1", "ne2"],
        &["empty", "empty"],
        &["empty", "nl"],
        &["nl", "f1"],
        &["f1"],
        &["f1", "f2", "f3"],
        &["nonexistent", "f2"],
        &["f1", "nonexistent"],
        &["nonexistent", "alsono"],
        &[],
        &["-x", "f1", "f2"],
        &["--bogus", "f1", "f2"],
        &["--output-delimiter"],
        &["--check-order=1", "f1", "f2"],
        &["--total=1", "f1", "f2"],
        &["--", "f1", "f2"],
        &["f1", "-2", "f2"], // permuted option
        &["f1", "f2", "-3"],
        &["--out=X", "f1", "f2"], // unambiguous abbreviation
        &["--help"],
        &["--version"],
    ];
    for args in cases {
        assert_same(args, &dir, b"");
    }

    // stdin cases
    let stdin_cases: &[&[&str]] = &[
        &["-", "f2"],
        &["f1", "-"],
        &["-", "-"],
        &["-1", "-", "f2"],
        &["--total", "-", "-"],
    ];
    for args in stdin_cases {
        assert_same(args, &dir, b"a\nb\nc\nd\n");
    }

    let _ = std::fs::remove_dir_all(&dir);
}
