# SigmaOS-comm

comm(1)-compatible line comparison tool

Part of the SigmaOS multi-repository component ecosystem.

## Behaviour

Faithful Rust port of the GNU `comm` coreutil: three-column merge of
two sorted files with `-1`/`-2`/`-3` column suppression, `-z`
NUL-terminated lines, `--output-delimiter` (multi-byte; empty maps to a
single NUL byte), `--total` summary, and `--check-order` /
`--nocheck-order` input-order diagnostics — including the default-mode
rule that disorder is only reported after an unpairable line is seen,
the once-per-file warning, the fatal `--check-order` exit, and the
EOF two-line re-check. `-` operands share one buffered stdin stream,
including the GNU quirk that `- -` fails the second `fclose(stdin)`
with `Bad file descriptor` before `--total` output.

Binary-level integration tests assert byte-identical stdout, stderr,
and exit status against the system `comm`.

## Build & Test

```sh
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

## License

GPL-3.0-or-later — see [LICENSE](LICENSE).

## What's next

- Harden edge cases, extend differential tests against the reference behavior, and wire the component into the ISO image / dependent suites.
- Agent entry points: `AGENTS.md` (rules), `STATUS.md` (current state + fleet connections), `COMPONENT.toml` (contract), `wiki/` (full docs).

## See Also

- [SigmaOS](https://github.com/AaryanSinghChauhan09/SigmaOS) — fleet connector & registry
- [SigmaOS-meta](https://github.com/AaryanSinghChauhan09/SigmaOS-meta) — fleet status & agent guide
- [SigmaOS-ISO](https://github.com/AaryanSinghChauhan09/SigmaOS-ISO) — bootable images + installers
