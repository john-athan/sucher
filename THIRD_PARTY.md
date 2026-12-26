# Third-party material in sucher

sucher is MIT licensed and its source was written for this project.
This file records the material in the repository that originated elsewhere, so
the attribution obligations that come with it are visible rather than implied.

Dependency licenses are a separate list: the release binary links its Rust
dependencies statically, so their notices live in
[`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md), regenerated on every
release by `cargo about`. The permitted license set is enforced in CI by
[`deny.toml`](deny.toml).

## Native libraries loaded at runtime

Some libraries are neither written here nor linked into the binary: sucher
`dlopen`s them at first use (ADR 0022), so `cargo about` does not see them and
their notices are not in `THIRD_PARTY_LICENSES.md`. They are recorded here
instead, because a package that installs one alongside the binary is
redistributing it.

| Library | Upstream | License | Used for |
| --- | --- | --- | --- |
| libpdfium | [bblanchon/pdfium-binaries](https://github.com/bblanchon/pdfium-binaries) builds of [PDFium](https://pdfium.googlesource.com/pdfium/) | Apache-2.0 (PDFium is BSD-3-Clause, Copyright 2014 The PDFium Authors) | PDF page rendering (ADR 0015) |
| libduckdb | [duckdb/duckdb](https://github.com/duckdb/duckdb) | MIT, Copyright 2018-2025 Stichting DuckDB Foundation | Parquet, JSONL and DuckDB files (ADR 0016) |

SQLite is the third: the system's own `libsqlite3`, which sucher neither ships
nor installs.

The first two are fetched as pinned, SHA-256-verified release assets by
[`build.rs`](build.rs), never vendored into this repository. Homebrew takes
libduckdb from the `duckdb` formula rather than installing its own copy.

## Behaviour and data taken from libraries

sucher's own readers and widgets replaced libraries (ADR 0023) and were written
to behave like them, with the library as the test oracle. Where they follow its
names, rules or tables:

| Code | Follows | License |
| --- | --- | --- |
| `src/ui/` | [ratatui](https://github.com/ratatui/ratatui) names and rendering | MIT, Copyright 2016-2022 Florian Dehau, 2023-2026 The Ratatui Developers |
| `src/ui/width.rs`, `src/ui/tables.rs` | tables generated from [unicode-width](https://github.com/unicode-rs/unicode-width) and the Unicode Character Database | MIT OR Apache-2.0; Unicode License v3 |
| `src/term/` | [crossterm](https://github.com/crossterm-rs/crossterm) names and input parsing | MIT, Copyright 2019 Timon |
| `src/gfx/` | [ratatui-image](https://github.com/benjajaja/ratatui-image) terminal detection and protocol framing | MIT, Copyright Benjamin Große |
| `src/walk/` | ignore rules as [ripgrep](https://github.com/BurntSushi/ripgrep)'s `ignore` and `globset` apply them | MIT OR Unlicense, Copyright Andrew Gallant |
| `src/cmark/` | the events and extension rules of [pulldown-cmark](https://github.com/pulldown-cmark/pulldown-cmark) | MIT, Copyright 2015 Google Inc. |
| `src/sheets/` | cell values as [calamine](https://github.com/tafia/calamine) reports them | MIT, Copyright 2016 Johann Tuffe |
| `src/cmark/entities.rs`, `src/htmldom/entities.rs` | the named character references of the [HTML standard](https://html.spec.whatwg.org/) | CC-BY-4.0, Copyright WHATWG |
| `src/mime/tables.rs` | single byte charsets of the [Encoding standard](https://encoding.spec.whatwg.org/) | CC-BY-4.0, Copyright WHATWG |

## Color palettes

`src/theme.rs` ships four palettes whose color values are taken from published
themes. The role mapping (which color means "directory", which means "PDF") is
ours; the hex values are theirs.

| Palette | Upstream | License | Copyright |
| --- | --- | --- | --- |
| `catppuccin-mocha` | [catppuccin/catppuccin](https://github.com/catppuccin/catppuccin) | MIT | Copyright (c) 2021 Catppuccin |
| `gruvbox-dark` | [morhetz/gruvbox](https://github.com/morhetz/gruvbox) | MIT/X11 | Copyright (c) morhetz |
| `tokyo-night` | [enkia/tokyo-night-vscode-theme](https://github.com/enkia/tokyo-night-vscode-theme) | MIT | Copyright (c) 2018-present Enkia |
| `sucher-light` | [tailwindlabs/tailwindcss](https://github.com/tailwindlabs/tailwindcss) default palette, 600 scale | MIT | Copyright (c) Tailwind Labs, Inc. |

The theme names are used to say which theme the colors come from, which is what
the names are for. No endorsement by the upstream projects is implied.

## Icon glyphs

`src/icons.rs` maps file extensions to Nerd Font code points in the Unicode
Private Use Area, the shared `nf-*` set from
[ryanoasis/nerd-fonts](https://github.com/ryanoasis/nerd-fonts) (MIT, Copyright
(c) 2014 Ryan L McIntyre). Only code points are referenced. No font file is
bundled or redistributed; rendering requires a patched font the user already has
installed.

Per-language accent colors in the same module are the brand colors of the
languages and tools they identify. They are used to identify the file type,
which is nominative use, and imply no affiliation.

## Spinner

The braille progress sequence in `src/dir.rs` (`SPINNER`) is the widely
reproduced `dots` frame set, first published in
[sindresorhus/cli-spinners](https://github.com/sindresorhus/cli-spinners) (MIT,
Copyright (c) Sindre Sorhus).

## Sample files

`samples/` contains small fixtures generated for this repository to exercise the
viewers. They contain no third-party content.

## Reviewed and cleared

Findings from `oss provenance sucher` that were investigated and closed. Kept so the reasoning survives longer than the
memory of it.

### `MAX_HREF_BYTES` in `src/svg.rs`, and Inkuna (reviewed 2026-12-24)

A code search for `if !meta.is_file() || meta.len() > MAX_HREF_BYTES {` matches
`core/crates/inkuna-core/src/features/import/tests.rs` in
[PythonShe/Inkuna](https://github.com/PythonShe/Inkuna), which is AGPL-3.0.

Assessed as a shared name, not copying. That file has no such line: it names
`MAX_HREF_BYTES` once, in a comment about the length of a link in an EPUB
manifest. Ours caps the size of the image file an SVG links to. On that day 75
Rust files on GitHub used the same constant name.

### `preview_grid` in `src/sheet.rs`, and Warp (reviewed 2026-09-09)

The gate blocked on twenty-five AGPL-3.0 matches for

```rust
pub fn preview_grid(path: &str, max_rows: usize, max_cols: usize) -> Option<Vec<Vec<String>>> {
```

All twenty-five are the same file, `app/src/terminal/model/header_grid.rs`, in
[warpdotdev/warp](https://github.com/warpdotdev/warp) and twenty-four forks of
it. That is one codebase, not twenty-five opinions.

Nothing is shared. The probe was the co-occurrence of `preview_grid` and
`max_rows`, and Warp's file, 1252 lines of terminal grid model, happens to
contain both:

- `preview_grid` appears exactly once, inside a comment:
  `TODO(CORE-2403): Rename this field to should_populate_prompt_preview_grid.`
- `max_rows` is an `Option<usize>` row cap on `command_to_string_internal`,
  seven occurrences, unrelated to anything here.
- `max_cols` does not appear in it at all, and neither does `Vec<Vec<String>>`.

Sucher's function reads the first rows and columns of a spreadsheet or data file
into a grid of strings for the browser's preview pane. Warp's file models a
terminal's prompt and command grid. The two tokens co-occurring in a file that
long is a property of the file's length, not of either author.

No Warp code was read into this repository, and no AGPL-3.0 material is present
in it.

The finding is also why the gate now counts distinct files as well as distinct
owners: twenty-five accounts reads as a crowd until you notice they are twenty-
five copies of one path.

### `base64_encode` in `src/util.rs` (reviewed 2026-08-10)

A code search for the line `let sextet = |shift: u32| ALPHABET[...]` matches
`src/base64.rs` in [Madadog/Egg-Game](https://github.com/Madadog/Egg-Game),
which is GPL-3.0. The two functions share the closure name `sextet`, the
`div_ceil` capacity calculation, the push order and the shape of the doc
comment. The upstream file predates ours (2026-07-04 against 2026-08-07).

Assessed as convergent output, not copying:

- The function implements RFC 4648, whose alphabet and 24-bit grouping are
  specified by the standard. The set of reasonable Rust spellings is small.
- The differences are in exactly the places where an author has a free choice
  (`& 63` against `& 0x3f`, inline packing against a temporary array), which is
  not the pattern a copy leaves.
- Both files carry the register of an assistant-written explanation, which is
  the more economical explanation for the resemblance than either author having
  read the other's repository.

No dependency, no attribution obligation, and nothing was changed. Recorded
because the next reader deserves the answer without redoing the work.
