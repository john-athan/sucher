# 0023, own the parts we use

Status: accepted
Date: 2026-12-26

Supersedes the library choices of ADR 0007 (search), 0008 (HTML), 0015 (the
pdfium binding), 0016 (SQLite), 0017 (trash) and 0021 (mail). Their behaviour
decisions stand.

## Context

sucher compiled 341 crates on macOS. Of most it used a small part: one call of
the `trash` crate, a value tree from `serde_json`, two types from
`ratatui-image`. Every crate is code to trust, to compile and to update, and
reading what a dependency update turned up had become work of its own.

## Decision

A part of a library is written in `src/`. A dependency stays only where the part
we use is most of a hard problem.

| Replaced | Own code |
| --- | --- |
| zip, flate2, tar, tempfile | `arc/`, `testtmp.rs` |
| cfb, calamine | `cfb.rs`, `sheets/` |
| quick-xml, html5ever, pulldown-cmark | `xml.rs`, `htmldom/`, `cmark/` |
| serde, serde_json, toml | `json.rs`, `toml.rs` |
| mail-parser | `mime/` |
| ignore, grep-searcher, grep-regex | `walk/` |
| ratatui, crossterm, ratatui-image | `ui/`, `term/`, `gfx/` |
| pdfium-render, rusqlite, libloading | `pdfiumffi.rs`, `sqlite.rs`, `dl.rs` |
| trash, dirs, sha2 | `trash/`, std, the platform's SHA-256 tool |

Kept:

| Crate | Why |
| --- | --- |
| `image` | Six picture codecs, each hostile input |
| `resvg` | SVG with text needs font parsing and shaping, which is the larger part of it |
| `crossterm`, `trash` on Windows only | Console input and the Recycle Bin are APIs of their own that nothing here can test |

## Rules for the own code

- Input from a file or a stranger is bounded in size and depth; no panics. Each
  parser has tests with truncated and mutated input.
- Where a protocol or the platform offers the real thing, use it: the system's
  SQLite, `iconv` for CJK mail, `NSFileManager` for the trash.
- A search needle is a literal. There is no regular expression engine.

## Consequences

- SQLite is the system's, so its version and fixes are the system's. On Linux a
  missing `libsqlite3.so.0` shows as a message on the file.
- A bug in a parser is ours to find. The replaced crates were the oracle while
  the code was written and are not compared against any more.
- Adding a format means writing its reader or arguing for a dependency.
