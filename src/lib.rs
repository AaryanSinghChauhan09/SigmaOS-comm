// SPDX-License-Identifier: GPL-3.0-or-later
//! comm — compare two sorted files line by line.
//!
//! Faithful port of GNU coreutils `comm.c`: three-column merge output
//! with `-1`/`-2`/`-3` suppression, `--output-delimiter`, `--total`,
//! `-z` NUL line delimiters, `--check-order`/`--nocheck-order` disorder
//! diagnostics (default: warn only after an unpairable line is seen),
//! and `-` operands sharing one standard-input stream.
//!
//! Lines are kept as raw bytes including the trailing delimiter, exactly
//! like gnulib `linebuffer`; comparisons use the `length - 1` prefix
//! (the C quirk that drops the last byte of an unterminated final
//! line) followed by a full-length tiebreak.
#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::io::{self, BufRead, Write};
use std::sync::OnceLock;

/// Which output columns are enabled (true = print that column).
#[derive(Debug, Clone)]
pub struct CommConfig {
    /// Column 1: lines unique to file 1 (`-1` clears this).
    pub only_file_1: bool,
    /// Column 2: lines unique to file 2 (`-2` clears this).
    pub only_file_2: bool,
    /// Column 3: lines present in both files (`-3` clears this).
    pub both: bool,
    /// Column separator bytes (`--output-delimiter`; "" maps to NUL).
    pub col_sep: Vec<u8>,
    /// Line delimiter for input records and the summary (`-z` → NUL).
    pub delim: u8,
    /// Print the `--total` summary line.
    pub total: bool,
    /// Input-order checking mode.
    pub check_order: CheckOrder,
}

impl Default for CommConfig {
    fn default() -> Self {
        Self {
            only_file_1: true,
            only_file_2: true,
            both: true,
            col_sep: b"\t".to_vec(),
            delim: b'\n',
            total: false,
            check_order: CheckOrder::Default,
        }
    }
}

/// `--check-order` / `--nocheck-order` / default tri-state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckOrder {
    /// Warn about disorder only after an unpairable line was seen.
    Default,
    /// Always check; disorder is fatal.
    Enabled,
    /// Never check.
    Disabled,
}

/// A byte source that can vend one delimiter-terminated record at a
/// time. Blanket-implemented for every `BufRead`; shared-stdin handles
/// implement it via interior mutability.
pub trait LineSource {
    /// Store the next record (including `delim` when present) in `buf`.
    /// Returns `Ok(true)` when at least one byte was read, `Ok(false)`
    /// at end of input.
    fn read_record(&mut self, delim: u8, buf: &mut Vec<u8>) -> io::Result<bool>;
}

impl<T: BufRead> LineSource for T {
    fn read_record(&mut self, delim: u8, buf: &mut Vec<u8>) -> io::Result<bool> {
        buf.clear();
        let n = self.read_until(delim, buf)?;
        if n == 0 {
            return Ok(false);
        }
        // gnulib readlinebuffer_delim appends the delimiter when the
        // final line at EOF lacks it, so every stored line ends with
        // `delim` and `length - 1` always strips exactly that byte.
        if buf.last() != Some(&delim) {
            buf.push(delim);
        }
        Ok(true)
    }
}

/// Shared standard input: every `-` operand reads from the same
/// buffered stream, like repeated `stdin` FILE* uses in C.
pub struct SharedStdin<S> {
    inner: std::rc::Rc<std::cell::RefCell<io::BufReader<S>>>,
}

/// A handle into shared stdin; implements [`LineSource`].
pub struct StdinHandle<S> {
    inner: std::rc::Rc<std::cell::RefCell<io::BufReader<S>>>,
}

impl<S: io::Read> SharedStdin<S> {
    pub fn new(inner: S) -> Self {
        Self {
            inner: std::rc::Rc::new(std::cell::RefCell::new(io::BufReader::new(inner))),
        }
    }

    pub fn handle(&self) -> StdinHandle<S> {
        StdinHandle {
            inner: std::rc::Rc::clone(&self.inner),
        }
    }
}

impl<S: io::Read> LineSource for StdinHandle<S> {
    fn read_record(&mut self, delim: u8, buf: &mut Vec<u8>) -> io::Result<bool> {
        let mut r = self.inner.borrow_mut();
        r.read_record(delim, buf)
    }
}

/// Strip Rust's " (os error N)" suffix, like the other ports.
pub fn os_error_text(e: &io::Error) -> String {
    let s = e.to_string();
    match s.rfind(" (os error ") {
        Some(p) if s.ends_with(')') => s[..p].to_string(),
        _ => s,
    }
}

/// One of the four rotating line buffers per input file (gnulib
/// `linebuffer` analogue). `valid` mirrors `buffer->buffer != NULL`:
/// once a slot has held a line it stays "allocated" forever, so the
/// end-of-file order re-check can still see old contents.
struct Slot {
    buf: Vec<u8>,
    valid: bool,
}

/// Per-file merge state: 4 rotating slots + the alt[3] rotation
/// indices + the current-line slot index (`None` at EOF) + the
/// once-per-file disorder warning flag.
struct FileState<'a> {
    src: &'a mut dyn LineSource,
    slots: [Slot; 4],
    alt: [usize; 3],
    thisline: Option<usize>,
    warned: bool,
}

impl<'a> FileState<'a> {
    fn new(src: &'a mut dyn LineSource) -> Self {
        Self {
            src,
            slots: [
                Slot {
                    buf: Vec::new(),
                    valid: false,
                },
                Slot {
                    buf: Vec::new(),
                    valid: false,
                },
                Slot {
                    buf: Vec::new(),
                    valid: false,
                },
                Slot {
                    buf: Vec::new(),
                    valid: false,
                },
            ],
            alt: [0, 0, 0],
            thisline: None,
            warned: false,
        }
    }

    /// Prime: first read goes straight into slot alt[0] == 0.
    fn prime(&mut self, delim: u8) -> io::Result<()> {
        let mut tmp = Vec::new();
        if self.src.read_record(delim, &mut tmp)? {
            self.slots[0].buf = tmp;
            self.slots[0].valid = true;
            self.thisline = Some(0);
        }
        Ok(())
    }

    /// Rotate buffers and read the next line, exactly like the C
    /// `fill_up` block. On EOF `thisline` becomes `None` while slot
    /// contents stay intact for the re-check.
    fn advance(&mut self, delim: u8) -> io::Result<()> {
        self.alt[2] = self.alt[1];
        self.alt[1] = self.alt[0];
        self.alt[0] = (self.alt[0] + 1) & 0x03;
        let idx = self.alt[0];
        let mut tmp = Vec::new();
        if self.src.read_record(delim, &mut tmp)? {
            self.slots[idx].buf = tmp;
            self.slots[idx].valid = true;
            self.thisline = Some(idx);
        } else {
            self.thisline = None;
        }
        Ok(())
    }

    /// After `advance`: if a line was read, `check_order` compares the
    /// previous line (slot alt[1]) with the new current (slot alt[0]);
    /// on EOF it re-checks the last two lines (alt[2] vs alt[1]) when
    /// the two-back slot was ever filled.
    fn post_advance_check(
        &mut self,
        mode: CheckOrder,
        seen_unpairable: bool,
    ) -> Option<OrderEvent> {
        if mode == CheckOrder::Disabled || (mode == CheckOrder::Default && !seen_unpairable) {
            return None;
        }
        if self.warned {
            return None;
        }
        let (prev_idx, cur_idx) = if self.thisline.is_some() {
            (self.alt[1], self.alt[0])
        } else {
            // EOF: only when the two-back slot holds a line.
            if !self.slots[self.alt[2]].valid {
                return None;
            }
            (self.alt[2], self.alt[1])
        };
        if !self.slots[prev_idx].valid || !self.slots[cur_idx].valid {
            return None;
        }
        if line_cmp(&self.slots[prev_idx].buf, &self.slots[cur_idx].buf) == Ordering::Greater {
            if mode == CheckOrder::Enabled {
                return Some(OrderEvent::Fatal);
            }
            self.warned = true;
            return Some(OrderEvent::Warn);
        }
        None
    }
}

/// Result of an order check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OrderEvent {
    /// Default-mode disorder warning (once per file).
    Warn,
    /// `--check-order` fatal disorder.
    Fatal,
}

/// Compare key for one stored line: the C code compares
/// `buffer[0 .. length-1]` (dropping the trailing delimiter — or the
/// last real byte of an unterminated final line) and breaks ties on
/// the full `length`.
#[doc(hidden)]
pub fn line_cmp_pub(a: &[u8], b: &[u8]) -> Ordering {
    line_cmp(a, b)
}

fn line_cmp(a: &[u8], b: &[u8]) -> Ordering {
    let la = a.len();
    let lb = b.len();
    let len = la.min(lb).saturating_sub(1);
    let ord = a[..len].cmp(&b[..len]);
    if ord != Ordering::Equal {
        return ord;
    }
    la.cmp(&lb)
}

/// `writeline`: emit col_sep prefixes per the suppression flags, then
/// the raw line bytes (delimiter included).
fn writeline(out: &mut dyn Write, cfg: &CommConfig, line: &[u8], class: u8) -> io::Result<()> {
    match class {
        1 => {
            if !cfg.only_file_1 {
                return Ok(());
            }
        }
        2 => {
            if !cfg.only_file_2 {
                return Ok(());
            }
            if cfg.only_file_1 {
                out.write_all(&cfg.col_sep)?;
            }
        }
        _ => {
            if !cfg.both {
                return Ok(());
            }
            if cfg.only_file_1 {
                out.write_all(&cfg.col_sep)?;
            }
            if cfg.only_file_2 {
                out.write_all(&cfg.col_sep)?;
            }
        }
    }
    out.write_all(line)
}

/// Non-fatal diagnostics emitted while merging.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Diag {
    /// `file N is not in sorted order` warning (default mode, once
    /// per file). `file` is 1 or 2.
    DisorderWarning { file: usize },
}

/// Fatal errors from [`comm_compare`].
#[derive(Debug)]
pub enum CompareError {
    /// Read failure on `file` (1 or 2); message is strerror text.
    Read { file: usize, msg: String },
    /// Write failure on stdout.
    Write,
    /// `--check-order` found unsorted input; exits immediately.
    FatalDisorder { file: usize },
}

/// Line counts for the `--total` summary.
#[derive(Debug, Default, Clone, Copy)]
pub struct Totals {
    pub col1: u64,
    pub col2: u64,
    pub both: u64,
}

/// Run the merge. `a`/`b` are the two input streams (a `"-"` operand
/// uses a [`StdinHandle`] sharing stdin with any other `-`).
/// `diag` receives non-fatal diagnostics. On success returns the
/// [`Totals`] and per-file disorder-warning flags; the caller prints
/// the final `input is not in sorted order` error and exits 1 when
/// either flag is set.
pub fn comm_compare<A: LineSource, B: LineSource>(
    a: &mut A,
    b: &mut B,
    cfg: &CommConfig,
    out: &mut dyn Write,
    diag: &mut dyn FnMut(Diag),
) -> Result<(Totals, [bool; 2]), CompareError> {
    let mut f = [
        FileState::new(a as &mut dyn LineSource),
        FileState::new(b as &mut dyn LineSource),
    ];
    let mut total = Totals::default();
    // C's `seen_unpairable` is global across both files.
    let mut seen_unpairable = false;

    for (i, st) in f.iter_mut().enumerate() {
        if let Err(e) = st.prime(cfg.delim) {
            return Err(CompareError::Read {
                file: i + 1,
                msg: os_error_text(&e),
            });
        }
    }

    while f[0].thisline.is_some() || f[1].thisline.is_some() {
        // Compare the next available lines of the two files.
        let order = match (f[0].thisline, f[1].thisline) {
            (None, _) => Ordering::Greater, // C: order = 1
            (_, None) => Ordering::Less,    // C: order = -1
            (Some(i0), Some(i1)) => line_cmp(&f[0].slots[i0].buf, &f[1].slots[i1].buf),
        };

        match order {
            Ordering::Equal => {
                // Line seen in both files; writeline uses file2's copy.
                total.both += 1;
                let idx = f[1].thisline.unwrap();
                let line = f[1].slots[idx].buf.clone();
                if writeline(out, cfg, &line, 3).is_err() {
                    return Err(CompareError::Write);
                }
            }
            Ordering::Less => {
                seen_unpairable = true;
                total.col1 += 1;
                let idx = f[0].thisline.unwrap();
                let line = f[0].slots[idx].buf.clone();
                if writeline(out, cfg, &line, 1).is_err() {
                    return Err(CompareError::Write);
                }
            }
            Ordering::Greater => {
                seen_unpairable = true;
                total.col2 += 1;
                let idx = f[1].thisline.unwrap();
                let line = f[1].slots[idx].buf.clone();
                if writeline(out, cfg, &line, 2).is_err() {
                    return Err(CompareError::Write);
                }
            }
        }

        // Step the file(s) the line came from; on equality step both.
        let mut fill = [false, false];
        if order != Ordering::Less {
            fill[1] = true;
        }
        if order != Ordering::Greater {
            fill[0] = true;
        }

        for i in 0..2 {
            if !fill[i] {
                continue;
            }
            if let Err(e) = f[i].advance(cfg.delim) {
                return Err(CompareError::Read {
                    file: i + 1,
                    msg: os_error_text(&e),
                });
            }
            match f[i].post_advance_check(cfg.check_order, seen_unpairable) {
                Some(OrderEvent::Fatal) => {
                    return Err(CompareError::FatalDisorder { file: i + 1 });
                }
                Some(OrderEvent::Warn) => diag(Diag::DisorderWarning { file: i + 1 }),
                None => {}
            }
        }
    }

    Ok((total, [f[0].warned, f[1].warned]))
}

/// Write the `--total` summary line: "n1<sep>n2<sep>n3<sep>total<delim>".
/// The caller invokes this only after the fclose checks, matching the
/// C ordering (fclose errors preempt the summary).
pub fn write_total<W: Write>(out: &mut W, cfg: &CommConfig, total: &Totals) -> io::Result<()> {
    let mut line = Vec::new();
    line.extend_from_slice(total.col1.to_string().as_bytes());
    line.extend_from_slice(&cfg.col_sep);
    line.extend_from_slice(total.col2.to_string().as_bytes());
    line.extend_from_slice(&cfg.col_sep);
    line.extend_from_slice(total.both.to_string().as_bytes());
    line.extend_from_slice(&cfg.col_sep);
    line.extend_from_slice(b"total");
    line.push(cfg.delim);
    out.write_all(&line)
}

// ------------------------------------------------------------------
// quotearg: faithful port of gnulib quotearg (quotef/quoteaf/quote_locale)
// ------------------------------------------------------------------
// Locale detection (gnulib gettext_quote / MB_CUR_MAX)
// ------------------------------------------------------------------

/// Whether the locale codeset is UTF-8 (single-byte locales get ''
/// quotes and per-byte isprint checks, like MB_CUR_MAX == 1).
pub fn is_utf8_locale() -> bool {
    static UTF8: OnceLock<bool> = OnceLock::new();
    *UTF8.get_or_init(|| {
        // gnulib resolves the codeset via setlocale(LC_ALL, "") +
        // nl_langinfo(CODESET); locale names like "en_IN" carry no
        // codeset suffix yet resolve to UTF-8 through the locale
        // archive, so ask `locale charmap` when available and fall
        // back to the environment otherwise.
        if let Ok(out) = std::process::Command::new("locale")
            .arg("charmap")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
        {
            if out.status.success() {
                let cs = String::from_utf8_lossy(&out.stdout).to_ascii_uppercase();
                let cs = cs.trim();
                if cs.contains("UTF-8") || cs.contains("UTF8") {
                    return true;
                }
                if !cs.is_empty() {
                    return false;
                }
            }
        }
        for var in ["LC_ALL", "LC_CTYPE", "LANG"] {
            if let Ok(v) = std::env::var(var) {
                if v.is_empty() {
                    continue;
                }
                let u = v.to_ascii_uppercase();
                return u.contains("UTF-8") || u.contains("UTF8");
            }
        }
        false
    })
}

fn unibyte_locale() -> bool {
    !is_utf8_locale()
}

// ------------------------------------------------------------------
// quotearg: faithful port of quotearg_buffer_restyled for the styles
// pathchk needs (shell_escape+colon, shell_escape_always, locale).
// ------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum QStyle {
    /// Resolved shell_always_quoting_style (all shell styles resolve
    /// to this inside quotearg_buffer_restyled).
    ShellAlways,
    /// c_quoting_style (single-quote restyle).
    CQuote,
    /// locale_quoting_style.
    Locale,
}

struct QState {
    out: Vec<u8>,
    elide: bool,
    style: QStyle,
    escaping: bool,
    pending_shell_escape_end: bool,
    encountered_single_quote: bool,
    all_compat: bool,
    unibyte: bool,
    qtt_colon: bool,
}

impl QState {
    #[inline]
    fn store(&mut self, c: u8) {
        self.out.push(c);
    }

    /// START_ESC — Err means C `goto force_outer_quoting_style`.
    fn start_esc(&mut self) -> Result<(), ()> {
        if self.elide {
            return Err(());
        }
        self.escaping = true;
        if self.style == QStyle::ShellAlways && !self.pending_shell_escape_end {
            self.store(b'\'');
            self.store(b'$');
            self.store(b'\'');
            self.pending_shell_escape_end = true;
        }
        self.store(b'\\');
        Ok(())
    }

    /// END_ESC — runs before every store_c.
    fn end_esc(&mut self) {
        if self.pending_shell_escape_end && !self.escaping {
            self.store(b'\'');
            self.store(b'\'');
            self.pending_shell_escape_end = false;
        }
    }
}

/// UTF-8 quote marks for locale_quoting_style (gettext_quote fallback).
fn locale_quotes() -> (&'static [u8], &'static [u8]) {
    if is_utf8_locale() {
        ("\u{2018}".as_bytes(), "\u{2019}".as_bytes())
    } else {
        (b"'", b"'")
    }
}

/// scan one char / multibyte sequence: (length, printable)
fn scan_mb(arg: &[u8], i: usize, unibyte: bool) -> (usize, bool) {
    if unibyte {
        let c = arg[i];
        return (1, (0x20..=0x7e).contains(&c));
    }
    let rest = &arg[i..];
    match std::str::from_utf8(rest) {
        Ok(s) => {
            let ch = s.chars().next().unwrap();
            (ch.len_utf8(), is_c32print(ch))
        }
        Err(e) => {
            let v = e.valid_up_to();
            if v > 0 {
                let ch = std::str::from_utf8(&rest[..v])
                    .unwrap()
                    .chars()
                    .next()
                    .unwrap();
                (ch.len_utf8(), is_c32print(ch))
            } else {
                (1, false)
            }
        }
    }
}

/// gnulib c32isprint on glibc/Linux resolves to the system iswprint(3)
/// under the (already set) locale.
fn is_c32print(ch: char) -> bool {
    !ch.is_control()
}

/// Result of one quotearg_buffer_restyled pass: output bytes plus the
/// state variables that persist across C's `goto process_input`
/// re-run (pending_shell_escape_end, encountered_single_quote,
/// all_c_and_shell_quote_compat are declared before the label in
/// coreutils 9.4's quotearg.c and therefore carry over).
#[derive(Default)]
pub struct QResult {
    out: Vec<u8>,
    pending_end: bool,
    all_compat: bool,
    encountered_sq: bool,
}

/// One pass of quotearg_buffer_restyled.
/// `pending0` seeds pending_shell_escape_end (nonzero only on the
/// C-faithful re-run after the single-quote scan pass).
/// Err(()) == C `goto force_outer_quoting_style`.
fn quotearg_pass(
    arg: &[u8],
    elide: bool,
    style: QStyle,
    qtt_colon: bool,
    pending0: bool,
) -> Result<QResult, ()> {
    let n = arg.len();
    let (left_quote, right_quote) = if style == QStyle::Locale {
        locale_quotes()
    } else {
        (&b"'"[..], &b"'"[..])
    };
    // quote_string: c/shell styles use "'" (shell) or "\"" (c);
    // locale uses right_quote.
    let quote_string: &[u8] = match style {
        QStyle::CQuote => b"\"",
        QStyle::Locale => right_quote,
        _ => b"'",
    };
    // is_shell: C `quoting_style == shell_always_quoting_style` after
    // style resolution — true for both ShellAlways and CQuote? No:
    // CQuote is the literal c_quoting_style, not shell_always.
    let is_shell = style == QStyle::ShellAlways;

    let mut q = QState {
        out: Vec::new(),
        elide,
        style,
        escaping: false,
        pending_shell_escape_end: pending0,
        encountered_single_quote: false,
        all_compat: true,
        unibyte: unibyte_locale(),
        qtt_colon,
    };

    // ---- style-resolution switch ----
    match style {
        QStyle::CQuote => {
            if !elide {
                q.store(b'"');
            }
        }
        QStyle::Locale => {
            if !elide {
                for &b in left_quote {
                    q.store(b);
                }
            }
        }
        QStyle::ShellAlways => {
            if !elide {
                q.store(b'\'');
            }
        }
    }

    let mut i = 0usize;
    while i < n {
        q.escaping = false;
        let mut is_right_quote = false;
        // backslash_escapes && style != shell_always && quote_string_len
        // && memeq(arg+i, quote_string)
        if style != QStyle::ShellAlways
            && !quote_string.is_empty()
            && arg[i..].starts_with(quote_string)
        {
            if elide {
                return Err(());
            }
            is_right_quote = true;
        }

        let c = arg[i];
        let mut compat = false;
        let mut esc: Option<u8> = None;
        let mut mb: Option<(usize, bool)> = None;
        let mut pre: Option<&'static [u8]> = None;

        match c {
            0 => {
                q.start_esc()?;
                if style != QStyle::ShellAlways && i + 1 < n && arg[i + 1].is_ascii_digit() {
                    q.store(b'0');
                    q.store(b'0');
                }
                // c = '0' → store_c stores '0' after the escape prefix
                q.end_esc();
                q.store(b'0');
                if !compat {
                    q.all_compat = false;
                }
                i += 1;
                continue;
            }
            b'?' => {
                // trigraph split only for c_quoting_style with
                // QA_SPLIT_TRIGRAPHS — never set for our callers.
                if is_shell && elide {
                    return Err(());
                }
            }
            0x07 => esc = Some(b'a'),
            0x08 => esc = Some(b'b'),
            0x0c => esc = Some(b'f'),
            b'\n' => {
                if is_shell && elide {
                    return Err(());
                }
                esc = Some(b'n');
            }
            b'\r' => {
                if is_shell && elide {
                    return Err(());
                }
                esc = Some(b'r');
            }
            b'\t' => {
                if is_shell && elide {
                    return Err(());
                }
                esc = Some(b't');
            }
            0x0b => esc = Some(b'v'),
            b'\\' => {
                if is_shell {
                    if elide {
                        return Err(());
                    }
                    // goto store_c: raw backslash
                } else {
                    esc = Some(b'\\');
                }
            }
            b'{' | b'}' => {
                if n == 1 {
                    // isolated → falls into #/~ group → i==0 →
                    // space/special group
                    compat = true;
                    if is_shell && elide {
                        return Err(());
                    }
                }
            }
            b'#' | b'~' => {
                if i == 0 {
                    compat = true;
                    if is_shell && elide {
                        return Err(());
                    }
                }
            }
            b' ' => {
                compat = true;
                if is_shell && elide {
                    return Err(());
                }
            }
            b'!' | b'"' | b'$' | b'&' | b'(' | b')' | b'*' | b';' | b'<' | b'=' | b'>' | b'['
            | b'^' | b'`' | b'|' => {
                if is_shell && elide {
                    return Err(());
                }
            }
            b'\'' => {
                q.encountered_single_quote = true;
                compat = true;
                if is_shell {
                    if elide {
                        return Err(());
                    }
                    pre = Some(b"'\\'");
                    q.pending_shell_escape_end = false;
                }
            }
            b'%'
            | b'+'
            | b','
            | b'-'
            | b'.'
            | b'/'
            | b'0'..=b'9'
            | b'A'..=b'Z'
            | b']'
            | b'_'
            | b'a'..=b'z'
            | b':' => {
                compat = true;
            }
            _ => {
                mb = Some(scan_mb(arg, i, q.unibyte));
            }
        }

        if let Some((m, printable)) = mb {
            compat = printable;
            if 1 < m || (!printable) {
                // multibyte sequence or unprintable unibyte char
                let ilim = i + m;
                let mut j = i;
                let mut cc = arg[j];
                loop {
                    if !printable {
                        q.start_esc()?;
                        q.store(b'0' + (cc >> 6));
                        q.store(b'0' + ((cc >> 3) & 7));
                        cc = b'0' + (cc & 7);
                    } else if is_right_quote {
                        q.store(b'\\');
                        is_right_quote = false;
                    }
                    if ilim <= j + 1 {
                        break;
                    }
                    q.end_esc();
                    q.store(cc);
                    j += 1;
                    cc = arg[j];
                }
                q.end_esc();
                q.store(cc);
                if !compat {
                    q.all_compat = false;
                }
                i = j + 1;
                continue;
            }
        }

        // quote_these_too escape: consulted when
        // ((backslash_escapes && style != shell_always) || elide)
        // && quote_these_too && bit(c).  backslash_escapes and
        // quote_string_len are always true for our styles; only ':'
        // is ever flagged.
        if !is_right_quote && (!is_shell || elide) && q.qtt_colon && c == b':' {
            q.start_esc()?;
            q.end_esc();
            q.store(b':');
            if !compat {
                q.all_compat = false;
            }
            i += 1;
            continue;
        }

        if let Some(p) = pre {
            for &b in p {
                q.store(b);
            }
        }
        if esc.is_some() {
            q.start_esc()?;
        }
        q.end_esc();
        q.store(esc.unwrap_or(c));
        if !compat {
            q.all_compat = false;
        }
        i += 1;
    }

    if q.out.is_empty() && is_shell && elide {
        return Err(());
    }

    // closing quote_string
    if !elide {
        for &b in quote_string {
            q.store(b);
        }
    }
    Ok(QResult {
        out: q.out,
        pending_end: q.pending_shell_escape_end,
        all_compat: q.all_compat,
        encountered_sq: q.encountered_single_quote,
    })
}

/// Non-elide shell_always pass with the C-faithful single-quote
/// handling: a scan pass detects whether every character is compatible
/// with both C and shell quoting; if so the result is restyled to
/// c_quoting_style, otherwise the pass re-runs with
/// pending_shell_escape_end carried over from the scan.
fn quotearg_shell_full(arg: &[u8], qtt_colon: bool) -> Vec<u8> {
    let r = quotearg_pass(arg, false, QStyle::ShellAlways, qtt_colon, false).unwrap_or_default();
    if !r.encountered_sq {
        return r.out;
    }
    if r.all_compat {
        return quotearg_pass(arg, false, QStyle::CQuote, qtt_colon, false)
            .map(|x| x.out)
            .unwrap_or_default();
    }
    quotearg_pass(arg, false, QStyle::ShellAlways, qtt_colon, r.pending_end)
        .map(|x| x.out)
        .unwrap_or_default()
}

/// quotef(): shell-escape quoting with ':' in quote_these_too.
/// Used for file-name diagnostics (coreutils quotef).
pub fn quotef(name: &[u8]) -> Vec<u8> {
    match quotearg_pass(name, true, QStyle::ShellAlways, true, false) {
        Ok(v) => v.out,
        Err(()) => quotearg_shell_full(name, false),
    }
}

/// quoteaf(): shell_escape_always_quoting_style — always '…' quoted,
/// restyled to "…" when a single quote is the only problem.
pub fn quoteaf(name: &[u8]) -> Vec<u8> {
    quotearg_shell_full(name, false)
}

/// quote(): locale_quoting_style — always quoted, C-style escapes.
pub fn quote_locale(name: &[u8]) -> Vec<u8> {
    quotearg_pass(name, false, QStyle::Locale, false, false)
        .map(|x| x.out)
        .unwrap_or_default()
}
