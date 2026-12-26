# Changelog

All notable changes to this project are documented here. Format loosely follows
[Keep a Changelog](https://keepachangelog.com/); this project uses semantic
versioning while pre-1.0 (breaking changes may land in minor releases).

## [Unreleased]

## [0.10.0] - 2026-12-26

### Changed
- Far fewer dependencies (ADR 0023). What sucher used a part of is now own code: archive, spreadsheet, XML, HTML, Markdown, JSON, TOML and mail readers, search, the terminal layer and graphics output, the PDFium, SQLite and trash bindings. Left are `image` and `resvg`, plus `crossterm` and `trash` on Windows
- SQLite files are read with the system's `libsqlite3` instead of a bundled engine, so `soundex` is gone from the `:` prompt and the math functions are there
- A zip lists entries that are encrypted or packed with a method other than deflate, instead of failing
- On Linux, a file that can only be trashed by copying it to another device is refused and stays where it is

### Fixed
- PDF pages are drawn by PDFium again. The binding asked for a symbol the pinned library does not have, so every PDF went through poppler, and failed without it
- A `SIGTERM`, `SIGHUP`, `SIGINT` or `SIGQUIT` gives the terminal back instead of leaving it raw
- A terminal that does not answer the graphics query no longer leaves echo off
- A crafted `.msg` cannot collect more attachment bytes than the decode limit
- Pasting with overwrite into the folder a file came from, or over a folder that holds it, no longer sends the file to the trash
- A read-only folder copies with its contents, a name that is not UTF-8 keeps its bytes, and on Linux a very long name can be trashed
- A small `.xlsx`, `.csv` or HTML file can no longer hang sucher or take gigabytes of memory, nor can deeply nested quotes
- `&#27;` in markdown no longer puts a control byte on the terminal in piped output
- A named pipe in the browser is no longer opened, which froze the screen
- Text in an SVG is drawn; it was left out, because no fonts were loaded
- Closing the terminal window no longer aborts sucher

## [0.9.13] - 2026-12-24

### Fixed
- An SVG that links `/dev/zero` or a pipe as an image no longer hangs sucher or eats its memory; only regular files up to 64 MB are read
- Images an SVG links by a relative path are looked up next to the SVG, not in the directory sucher was started from
- Spreadsheet error cells show as Excel writes them (`#DIV/0!`, `#N/A`) instead of `#Div0`, `#NA`

### Changed
- Cargo group bump from dependabot #37 (calamine 0.40, ratatui-image 12, resvg 0.51, rusqlite 0.44, cfb 0.17 and patch releases). calamine 0.40 fixes panics and unbounded allocations on malformed XLS, XLSB and ODS files. ratatui-image 12 falls back to half-blocks when the terminal does not answer the graphics query, rather than guessing from tmux or iTerm2 environment variables

## [0.9.12] - 2026-12-12

### Changed
- Cargo group bump from dependabot #35 (calamine 0.39, mail-parser 1.0.3, zip 9.9.0), with the notices regenerated; serde 1.0.230 and serde_json 1.0.157 as well, because 1.0.229 is yanked and 1.0.154 has RUSTSEC advisories, so cargo deny failed on main

## [0.9.11] - 2026-12-02

### Changed
- Cargo group bump from dependabot #34, and off the yanked pin-project-lite 0.2.17 and sha2 0.11.2: cargo deny refused both, so main could not pass its own check

## [0.9.10] - 2026-11-22

### Changed
- Cargo.toml author address is admin@kaleve.dev, not the private one
- zip 9.7.3, with THIRD_PARTY_LICENSES.md regenerated: the dependabot PR failed only because the notices it invalidated were not rebuilt
- The social card's source is now social-preview.svg; the PIL script that drew the old card without the logo is gone
- Add a logo and a social card that carries it, and put the logo at the top of the README
- Run CI through tools/validate.sh, which calls make check
- Fleet base from oss-kit: dependabot generated from the repo's kinds, runtime versions in pin files that CI reads, and what else the fleet now requires here (licence, check script, Info.plist as version source)

## [0.9.9] - 2026-11-22

### Fixed
- xls, xlsb and ods previews show dates, times and durations instead of raw serial numbers or ISO strings; xlsx still shows serials

## [0.9.8] - 2026-11-11

### Changed
- html5ever 0.40 and markup5ever_rcdom 0.40.1 for HTML previews

## [0.9.7] - 2026-11-11

### Changed
- data files now read through DuckDB's chunk API and work with DuckDB 2.x libraries too
- zip 9.1.3, resvg 0.49.0, ignore 0.4.34, rusqlite 0.41.1, mail-parser 1.0.0
- pulldown-cmark 0.13.6, calamine 0.38.0, zip 9.5.1, toml 1.2.1, pdfium-render 0.9.5, mail-parser 1.0.1, cfb 0.16.0

## [0.9.6] - 2026-10-31

### Fixed
- Parquet, JSONL and DuckDB files showed empty cells when Homebrew's duckdb 2.0
  was installed. sucher now always ships its pinned DuckDB 1.x library, the
  Homebrew formula installs it into its own libexec, and a 2.x library is
  refused with a message instead of being used.

### Changed
- pulldown-cmark 0.13.5

## [0.9.5] - 2026-10-26

### Changed
- Bound Keynote preview and embedded-image extraction against decompression bombs
- Fix RUSTSEC-2026-0385 and move to calamine 0.37

## [0.9.4] - 2026-10-18

### Changed
- Move to zip 9, whose entry names are fallible, and bump serde_json and sha2

## [0.9.3] - 2026-10-12

### Changed
- Test the documented config file against the toml parser
- Bump toml to 1.1.7 and regenerate the notices

## [0.9.2] - 2026-09-27

### Changed
- Bump cfb to 0.15.0 and regenerate the notices
- Bump ratatui-image to 11.1.0 and regenerate the notices

## [0.9.1] - 2026-09-21

### Changed
- Take the safe half of dependabot's blocked bump, and fix README drift from ADR 0022

## [0.9.0] - 2026-09-13

### Changed
- **Startup drops from ~1.2 s to ~0.4 s, by taking weight out of the binary.**
  Starting sucher cost 1 to 2 seconds whatever the file, and none of it was
  sucher's: stage timestamps put 1336 ms between the shell's `exec` and `main()`,
  against ~13 ms for everything sucher itself does, and `sample` parks every
  sample at `_dyld_start` while the kernel maps and signature-validates a 76 MB
  image. macOS charges for the whole image at exec, not for the pages that run,
  measured at roughly 15 ms per MB: a test binary carrying 40 MB that no code
  path reads starts 0.63 s slower than the same binary without it. So
  `[profile.release]` now sets `strip = true` (the symbol table was ~16 MB that
  never executes), and neither libpdfium nor DuckDB is baked into the binary any
  more. 76 MB to 19 MB. See ADR 0022.
- **DuckDB is loaded at runtime instead of linked, which is most of the win.**
  Statically linked it was ~38 MB of the binary and ~570 ms of every start, for
  an engine most runs never touch. `src/duckdyn.rs` is a hand-written binding
  over DuckDB's C API behind `libloading`, because no crate offers a
  runtime-loaded DuckDB; it stays small because `data.rs` already reads every
  value through `CAST(... AS VARCHAR)` and every result set it asks for is
  bounded, so one value accessor and eager materialisation cover it. The
  `duckdb` and `libduckdb-sys` crates leave the dependency tree, and with them
  the DuckDB C++ compile. The offline guarantee is unchanged and still tested:
  the official library has the parquet and json readers built in, and
  `sqlite_scan` is still refused rather than downloaded. Homebrew depends on the
  `duckdb` formula for the library; elsewhere `build.rs` stages it beside the
  binary, and without it data files say so and everything else works. SQLite is
  untouched, rusqlite stays statically bundled. See ADR 0022.
- **libpdfium is resolved beside the binary; embedding it is now opt-in.**
  `src/pdfium.rs` already looked for the library next to the executable before
  falling back to the embedded copy (ADR 0015), so only the fallback changes:
  `build.rs` stages the pinned, checksum-verified library into `target/release`
  next to the binary it builds, and embeds it in the executable only for
  `cargo install sucher --features embed-pdfium`, which is the case that can
  place no sidecar. A plain `cargo install` with neither falls back to poppler,
  as it already did on an unsupported target. The Homebrew formula installs the
  sidecar, so nothing changes for `brew install sucher` except the ~110 ms it
  stops paying on every start.

## [0.8.2] - 2026-09-13

### Changed
- **Dependencies bumped, and the notices bumped with them.** `dirs` 7.0.0,
  `trash` 5.2.8, `pdfium-render` 0.9.4 and `mail-parser` 0.11.9. The `dirs`
  major bump moves nothing here: the only two call sites ask for the home and
  cache directories, and both resolve to the same paths as before.
  `THIRD_PARTY_LICENSES.md` is regenerated in the same commit, because the
  Dependabot pull request carried a lockfile only and `make check` fails when
  the regenerated notices differ from the tree.
- **Dependabot opens its pull requests Sunday 06:00 Berlin.** The schedule was
  interval only, so the slot was random and landed late on Sunday evening.

## [0.8.1] - 2026-09-09

### Added
- **Saved email messages open as documents.** `s message.eml` and
  `s message.msg` show the subject as the heading, the envelope, the body, and
  the attachment list, with inline images in the gallery (`i`). An HTML body
  goes through the same reducer `.html` uses, so marketing mail reads as text
  rather than tag soup; a plain-text body keeps its `>` quoting as blockquotes.
  `.eml` is parsed as MIME (`mail-parser`), `.msg` off Outlook's property
  streams (`cfb`), and which reader runs is decided by the bytes, so a misnamed
  file still opens. Filter for them with `kind:email`. See `docs/adr/0021`.

## [0.8.0] - 2026-09-09

### Changed
- Stop passing a file's own escape sequences through to the terminal

## [0.7.3] - 2026-09-08

### Changed
- Sagen, woher die Herkunftspruefung heute laeuft
- ratatui-image auf 11.0.8 heben
- Die erzeugten Lizenzhinweise auf 0.7.2 nachziehen

## [0.7.2] - 2026-09-08

### Changed
- **Dependencies bumped, and the notices bumped with them.** `flate2` 1.1.10,
  `toml` 1.1.5, `trash` 5.2.7 and the `miniz_oxide` 0.9.1 that `flate2` pulls
  in. `THIRD_PARTY_LICENSES.md` is regenerated in the same commit, which is
  what the Dependabot pull request could not do on its own: it carried a
  lockfile only, and `make check` fails when the regenerated notices differ
  from the tree.
- **The provenance gate lives in oss-kit now, and CI calls `make check`.** The
  476 line checker used to sit in this repository in a copy shared with six
  others. Nothing about the binary changes.

## [0.7.1] - 2026-08-31

### Fixed
- **Builds again against current dependencies.** `quick-xml` 0.42 moved parsed
  event and attribute content from bytes to `&str` (`Event::name()`/`QName`
  comparisons, attribute values, and `BytesText` decoding all changed shape),
  which broke every XML call site in the office-format readers. Ported
  `xlsx.rs`, `docx.rs`, `epub.rs`, `pptx.rs`, and `util.rs` to the new
  string-based API; behavior is unchanged. No user-visible effect, but a
  dependency bump that used to leave the crate uncompilable now goes through
  clean.

## [0.7.0] - 2026-08-24

### Added
- **Links in the markdown viewer actually go somewhere, and they are clickable.**
  A link to a file (`./notes.md`, `../src/main.rs`) or an in-document anchor
  (`#install`) previously did nothing at all: the picker only ever handed a
  target to the OS browser, and the allow-list guarding that opener refused
  everything that was not `http`/`https`/`mailto`. A schemeless local path now
  opens in sucher's own viewer, an anchor jumps to the heading, and a left-click
  activates a link where the pointer sits. `file://` and every other scheme is
  still refused, because the new door leads to sucher rather than to the OS
  (ADR 0019).
- **Dockerfiles are recognised and highlighted.** A `Dockerfile` has no
  extension, so the browser had been listing it as a generic binary "File" and
  opening it with no highlighting at all. Language and format are now keyed off
  the file NAME, which also fixes `Makefile`, `.gitignore` and `.env`; the
  `.gitignore` entry in the text-type table had never once matched, which is the
  evidence the old extension key was wrong (ADR 0018).
- **Left backs out of a view that has nothing to its left.** In the hex, SVG,
  image and markdown viewers the arrow was a dead key, and in the text viewer it
  was dead for any file with no line long enough to pan. It now closes the view
  exactly where it is not already a motion, so `pdf` page turns, `video` seeks,
  `sheet` columns and `archive` levels are untouched. `h` stays pure motion
  everywhere (ADR 0020).

### Fixed
- **Syntax highlighting no longer leaks into Python docstrings.** In
  `""" nothing here is deployed """` the word `is` was coloured as a keyword:
  the highlighter only understood single-character string delimiters, so `"""`
  parsed as an empty string followed by an opening quote and the body was
  tokenised as code. Multi-line spans are now first-class and carry their own
  token kind, which fixes `'''` docstrings and JavaScript template literals
  by the same stroke (ADR 0018 D3).

### Changed
- **`--no-mouse` reaches every viewer**, not just the browser. It had been
  threaded in as a `dir::run` parameter, and the viewers the browser opens
  in-process never see a `Config`, so they had no way to honour it.

## [0.6.3] - 2026-08-14

### Added
- **`--version` (`-V`)**, which the binary had never had. It prints the package
  version and, in brackets, whether this build carries the `data` feature: two
  binaries with the same number disagree about whether a `.parquet` opens in the
  grid or falls back to the hexdump, so the number alone could not answer the
  question people ask a version flag.

### Changed
- **`--help` prints to stdout**, not stderr, so `s --help | less` shows the usage
  line instead of swallowing it.
- **The README says what the code does.** `cargo install sucher` was missing from
  the Install section although the crate has been published since 0.6.0 and the
  rest of the page already assumed it; `--no-mouse`, `--no-animate`, `-p` and
  `-h` were undocumented, as were the `SUCHER_LAYOUT` / `SUCHER_GIT` /
  `SUCHER_MOUSE` / `SUCHER_ANIMATE` variables the precedence rule promised; the
  module map had fallen nine files behind `src/`; and 0.6.2's licensing work had
  no pointer from Development. The binary sizes are now measured rather than
  estimated (~75 MB with `data`, ~29 MB without, on macOS arm64).

## [0.6.2] - 2026-08-10

No change to the program. This release exists so that what ships alongside it is
correct.

### Added
- **`THIRD_PARTY.md`**, recording the material in this repository that came from
  somewhere else. Three of the four palettes in `theme.rs` are other people's
  published themes, carried over by hex value and by name (Catppuccin Mocha,
  Gruvbox, Tokyo Night), with `sucher-light` on Tailwind's 600 scale. All four
  are MIT, which asks that the copyright line travel with the copy, and it was
  not travelling. The Nerd Font code points in `icons.rs` and the braille
  spinner in `dir.rs` are recorded for the same reason.
- **`THIRD_PARTY_LICENSES.md`**, the notices for the dependencies the release
  binary links statically. Generated by `make notices`; a CI job regenerates it
  and fails when the committed copy has drifted, so a dependency bump cannot
  drop a copyright line unnoticed.
- **`scripts/provenance-check.py`** and a workflow that runs it on tag. It takes
  the most distinctive identifiers added since the last release, asks GitHub
  code search which other repositories contain them, and fails on a copyleft
  match that is not already written up in `THIRD_PARTY.md`.

## [0.6.1] - 2026-08-07

### Changed
- **The file operations are discoverable from the status bar**, not only from the
  `?` overlay. Every earlier feature (`/`, `S`, `.`) earned a slot on the idle
  hint line, and 0.6.0's verbs did not, so the only pointer to them was a key you
  had to already know to press. The bar now teaches the next step as you take it:
  idle it names `[Space] mark`, a live selection turns the marked-count line into
  `3 marked · 1.1M · [y] copy  [X] cut  [D] trash`, and a loaded clipboard already
  named `[p] paste here`.
- **The idle hint is sized to the pane.** It was a fixed string that silently
  truncated below about 78 columns, and the first thing the terminal cut was the
  trailing `[?] help`: the one pointer to everything the bar had no room for. It
  now drops segments deliberately, least useful first (the dot toggle, then
  search, then filter, then the motions), and never drops `[?] help`. `[Space]
  mark` outlives the motion keys because arrows work anyway and marking is the one
  gesture nothing else in the browser hints at.

## [0.6.0] - 2026-08-07

### Added
- **File operations in the directory browser.** sucher still changes only *where
  files are*, never *what they contain* (no editing, no archive extraction, no
  writes to a spreadsheet or database), but the browser can now do the shell
  around files. `Space` marks and steps down, `V` inverts the view, `Ctrl-a`
  marks all; the mark set is **global**, surviving navigation, so a selection can
  be gathered across several folders and acted on once. With nothing marked every
  verb falls back to the entry under the cursor. `y`/`X` copy/cut to a clipboard
  that also survives navigation, `p` pastes into the current directory, `r`
  renames (opening pre-filled with the cursor between the name and the
  extension, so editing lands on the name and never on the `.txt`), `a` creates
  (a trailing `/` makes a folder), `D` moves to the trash, `U` undoes, and `Y`
  yanks absolute paths via **OSC 52** so it works over ssh with no helper binary.

  Every batch **shows its plan before anything happens**: item and byte totals,
  each destination, which names took a ` (2)` suffix to dodge a collision, and
  which marked paths vanished in the meantime. `Enter` authorises, `Esc` cancels,
  `o` re-plans under overwrite and shows the count it would replace in red.
  Collisions are suffixed by default; overwriting is never automatic.

  **Nothing is ever permanently deleted.** There is no permanent-delete binding,
  and the rule is total rather than a property of one key: an overwrite trashes
  what it displaces before writing, a cross-device move trashes the original once
  the copy lands, and undoing a copy trashes what sucher created. Where no trash
  exists the operation fails honestly instead of falling back to `rm`.

  Operations run on a background thread with live progress and can be cancelled;
  `Esc` backs out one layer per press (cancel the run, then the clipboard, then
  the marks, then quit) and `q` is refused while a run is in flight, so sucher
  cannot exit with a mutation half done and unreported. Failures and
  informational notes are shown in a report rather than reduced to a status line.
  One operation at a time; a batch is capped at 50,000 entries and 64 levels and
  is refused whole rather than copied halfway. Symlinks are copied as links and
  never followed.

  New modules: `marks.rs` (pure global mark set), `fileop/` (`collect` bounded
  walk, a **pure** `plan`, and an `execute` that replays a decided list and also
  runs undo), and `lineedit.rs` (single-line buffer with a UTF-8-safe cursor).
  Adds the `trash` dependency and `tempfile` as the project's first
  dev-dependency. See ADR 0017.

## [0.5.0] - 2026-07-21

### Added
- **Data files open in the grid, with an interactive SQL prompt.** Parquet
  (`.parquet` `.pq`), newline-delimited JSON (`.jsonl` `.ndjson`), SQLite
  (`.sqlite` `.sqlite3` `.db` `.db3`), and DuckDB (`.duckdb` `.ddb`) now render
  in the existing spreadsheet grid, backed by a new `DataBook` with two native,
  fully-static engines behind one interface: **DuckDB** (statically bundled from
  vendored source) reads Parquet/JSONL/DuckDB, and **rusqlite**'s bundled
  libsqlite reads SQLite, each format read by the engine that owns it, both
  offline. Databases are opened **read-only** and each table becomes a sheet
  (switch with `Tab`); Parquet/JSONL are a single sheet named for the file stem.
  Columns keep their real names, and dates/timestamps render as ISO text with
  NULL shown blank, no serial-number date wart. Press `:` in the grid for a live
  **SQL prompt** over the current file: the result replaces the view (schema,
  rows, and `/` search follow it), you can `FROM <stem>` a single-file source or
  `FROM <table>`/join across a database's tables, a parse/bind error keeps your
  text and the previous view intact, and empty input reverts to the base table.
  Reads are **lazy and uncapped**, the grid windows rows on demand (`LIMIT`/
  `OFFSET` + prefetch) and takes the schema from `DESCRIBE` without executing, so
  a file opens instantly regardless of size and scrolls to the end with no row
  cap (unlike the streaming `.xlsx`/CSV backends). It is **fully offline**: both
  engines are statically compiled in and every DuckDB connection disables
  extension autoinstall/autoload, so reading a data file never touches the
  network. Behind the **default-on `data` Cargo
  feature**, `cargo install sucher` includes it (release binary ~65 MB with
  DuckDB bundled), and `cargo install --no-default-features` builds the lean
  ~26 MB binary without it. Arrow/Feather files are deliberately excluded (the
  bundled build lacks the Arrow file reader; Parquet covers the columnar need).
  See ADR 0016.

## [0.4.0] - 2026-07-21

### Changed
- **The fast pdfium PDF path is now self-contained.** `build.rs` fetches the
  pinned, checksum-verified `libpdfium` for the build target and embeds it in the
  binary (materialised to a cache dir on first use), so a plain `cargo install
  sucher` gets the ~100× render speed with no extra steps, no `make`, no sidecar.
  Build-time fetch is soft: offline builds, docs.rs, an unsupported target, or
  `SUCHER_PDFIUM_NO_EMBED=1` skip embedding and fall back to poppler. An external
  `libpdfium` (via `SUCHER_PDFIUM_LIB` or beside the binary) still overrides the
  embedded copy. The Makefile no longer needs any pdfium plumbing.

## [0.3.0] - 2026-07-21

### Added
- **Open in native app**, `x` hands the selected/open file to the OS default
  application, from the directory browser and from every fullscreen viewer. The
  *source* file is opened, not the rendered form (docx → the `.docx`, Keynote →
  the `.key`); works even for formats sucher has no in-app viewer for (ADR 0014).
- Repo HEAD readout on the browser's breadcrumb row: current branch (or
  detached commit), ahead/behind vs upstream, and a dirty dot, `⎇ main ↑2 ↓1 ●`
  (ADR 0004 amendment). Follows the existing `git` toggle.

### Changed
- **PDF rendering now uses pdfium** (Chrome's engine) when its runtime library is
  present, falling back to poppler otherwise (ADR 0015). Scanned pages that took
  ~4.5 s with `pdftocairo` now render in ~30–50 ms (~100×); parsing is done once
  in-process instead of re-spawned per page, with no PNG-to-temp round-trip.
  `make`/`make install` fetch the pinned, checksum-verified `libpdfium` and place
  it beside the binary; `SUCHER_PDFIUM_LIB` overrides the path.
- PDF pages render on a background thread and the current page's neighbours are
  prefetched into the cache, so stepping through a PDF no longer blocks the UI on
  each render, navigation is near-instant once neighbours are warm.

### Fixed
- New clippy 1.97 lints (`bool_assert_comparison`, `type_complexity`,
  `useless_vec`) under `-D warnings`.

## [0.2.0] - 2026-07-09

### Added
- Recursive live search in Browser Mode with a content predicate, powered by
  ripgrep's walker and line searcher (ADR 0007).
- Miller-columns browser layout: parent | current | preview (ADR 0004).
- Git-aware gutter in the browser showing per-file status (ADR 0004).
- Runtime theme palette with user config, per-extension Nerd Font icons and
  tints (ADR 0003).
- Time-based animation engine: folder fade-in, directional folder slide, and
  full-view open/close zoom (ADR 0006).
- Animated GIF playback in preview and full view, plus an animated raster
  spinner (ADR 0004/0005).
- Mouse support: clickable file rows, clickable breadcrumb, wheel scroll.
- Relative-mtime column in the browser.
- Documented remote filesystems via mounts (S3/GCS) in the README.

### Changed
- Rounded borders, soft-tint selection, and active-pane accent styling.

## [0.1.0] - 2026-06-21

- Initial release: a fast terminal viewer for files that are awkward in a
  browser, markdown, spreadsheets, PDF, images, video, docx, pptx, Keynote,
  archives, and binary.
