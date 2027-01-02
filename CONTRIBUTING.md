# Contributing

Thanks for your interest in sucher.

## Development

```sh
cargo build            # debug build
cargo test             # unit tests (markdown, docx, xlsx)
cargo clippy           # lints
cargo fmt              # format
make run               # run against samples/sample.md
```

CI runs `tools/validate.sh` and nothing else, so run it before opening a PR.

## Adding a format

Each format lives in its own module under `src/` and exposes:

- `run(title, path)`, the interactive TUI (TTY), and
- a non-interactive `dump`/`to_markdown` for piped output.

Classification has a single source of truth (see `docs/adr/0001`): add the
variant to the `Format` enum and its extension mapping in `src/format.rs`,
that one registry drives both which viewer opens a file and how the directory
browser colours and previews it. Then dispatch the new variant in `src/main.rs`
(the `main()` match for TTY vs. pipe, and `open_interactive` for previews).

**Data files are the exception.** Parquet/JSONL/SQLite/DuckDB reduce to the
shared grid viewer via `src/data.rs` (an embedded DuckDB `DataBook`), behind the
default-on `data` Cargo feature, analogous to how docx/pptx/html reduce to the
markdown viewer (see `docs/adr/0016`). Adding another data format is therefore a
branch in the `DataBook`/classifier, not a new module or viewer.

## Runtime dependencies

SQLite files need the system's `libsqlite3`. PDF needs poppler (`pdftocairo`,
`pdfinfo`, `pdftotext`) for its fallback and pipe mode; video needs `ffmpeg`
and `ffprobe`. Keep these optional, the tool should degrade gracefully when a
backend is missing.

## Releasing

Releases are cut with `oss release sucher` from the fleet tool. It runs the
checks and the provenance gate, writes the changelog section from
`[Unreleased]`, tags, makes the GitHub release and updates the Homebrew tap.
Pre-1.0 this project spends a **minor** version on anything that changes what an
existing key or flag does, and a patch on additions and fixes.

It does not publish to crates.io. That is a separate `cargo publish`, which
cannot be undone, only yanked.

## Scope

sucher aims to be a fast, good-looking terminal viewer for awkward-in-a-browser
files. Keep the startup path quick, and add no dependency for a part of a library
that can be written here (ADR 0023).
