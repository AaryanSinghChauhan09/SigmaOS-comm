use pretty_assertions::assert_eq;
use sigmaos_comm::{comm_lines, split_lines, CommOpts};

#[test]
fn split_drops_trailing_empty() {
    assert_eq!(
        split_lines(b"a\nb\n"),
        vec!["a".to_string(), "b".to_string()]
    );
    assert_eq!(split_lines(b"a\nb"), vec!["a".to_string(), "b".to_string()]);
}

#[test]
fn three_columns() {
    let a = vec!["a".to_string(), "b".to_string(), "c".to_string()];
    let b = vec!["b".to_string(), "c".to_string(), "d".to_string()];
    let rows = comm_lines(&a, &b, &CommOpts::default());
    assert_eq!(rows, vec!["a\t\t", "\t\tb", "\t\tc", "\td\t"]);
}

#[test]
fn suppress_flags() {
    let a = vec!["a".to_string(), "b".to_string()];
    let b = vec!["b".to_string(), "c".to_string()];
    let o = CommOpts {
        suppress_col1: true,
        suppress_col2: true,
        ..Default::default()
    };
    assert_eq!(comm_lines(&a, &b, &o), vec!["\t\tb"]);
}
