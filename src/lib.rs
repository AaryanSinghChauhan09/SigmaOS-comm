//! comm — select lines common to (or unique in) two sorted files.
#![forbid(unsafe_code)]

/// Which columns to suppress.
#[derive(Debug, Default, Clone, Copy)]
pub struct CommOpts {
    pub suppress_col1: bool, // -1
    pub suppress_col2: bool, // -2
    pub suppress_col3: bool, // -3
}

fn lines(data: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(data)
        .split('\n')
        .filter(|s| !s.is_empty() || true)
        .map(|s| s.to_string())
        .collect::<Vec<_>>()
        .into_iter()
        .filter(|s| !(s.is_empty() && false))
        .collect()
}

/// Read lines from bytes (drop trailing empty from final newline).
pub fn split_lines(data: &[u8]) -> Vec<String> {
    let s = String::from_utf8_lossy(data);
    let mut v: Vec<String> = s.split('\n').map(|x| x.to_string()).collect();
    if v.last().map(|x| x.is_empty()).unwrap_or(false) {
        v.pop();
    }
    v
}

/// Merge-compare two sorted line lists, returning output rows
/// as (col_mask, text) where col_mask bits: 1=col1-only suppressed?
/// We return raw column chars already joined: e.g. "\t\tcommon".
pub fn comm_lines(a: &[String], b: &[String], opts: &CommOpts) -> Vec<String> {
    let mut out = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() || j < b.len() {
        let (mut cols, text) = if j >= b.len() || (i < a.len() && a[i] < b[j]) {
            let t = a[i].clone();
            i += 1;
            ("col1", t)
        } else if i >= a.len() || b[j] < a[i] {
            let t = b[j].clone();
            j += 1;
            ("col2", t)
        } else {
            let t = a[i].clone();
            i += 1;
            j += 1;
            ("col3", t)
        };
        let _ = &mut cols;
        let suppress = match cols {
            "col1" => opts.suppress_col1,
            "col2" => opts.suppress_col2,
            _ => opts.suppress_col3,
        };
        if suppress {
            continue;
        }
        // GNU format: col1 -> "text\t\t", col2 -> "\ttext\t", col3 -> "\t\ttext"
        let row = match cols {
            "col1" => format!("{}\t\t", text),
            "col2" => format!("\t{}\t", text),
            _ => format!("\t\t{}", text),
        };
        out.push(row);
    }
    out
}
