// sucher, a fast terminal viewer for files that are awkward in a browser:
// markdown, source/plain text, spreadsheets (incl. csv/tsv), PDF, images, video,
// docx, pptx, Keynote, saved email (.eml/.msg), archives, binary (hex), and
// directories. One command dispatches by a single classification registry
// (`format.rs`) to a per-type viewer.
//
// Interactive TUI when stdout is a tty; falls back to a one-shot text dump when
// piped or with --plain (markdown can use the kitty text-sizing protocol for
// big headings). The few still-unopenable files (legacy .doc/.ppt binaries,
// audio) print a metadata line rather than being force-rendered.

mod anim;
mod arc;
mod archive;
mod cfb;
mod cmark;
mod config;
#[cfg(feature = "data")]
mod data;
mod dir;
mod dl;
mod docx;
// The runtime DuckDB binding data.rs reads through (ADR 0022).
#[cfg(feature = "data")]
mod duckdyn;
mod email;
mod epub;
mod fileop;
mod format;
mod gfx;
mod git;
mod hex;
mod highlight;
mod html;
mod htmldom;
mod icons;
mod imgview;
mod ipynb;
mod json;
mod keynote;
mod lineedit;
mod markdown;
mod marks;
mod media;
mod mime;
mod pdf;
mod pdfium;
mod pdfiumffi;
mod plain;
mod pptx;
mod query;
mod search;
mod sheet;
mod sheets;
#[cfg(feature = "data")]
mod sqlite;
mod svg;
mod term;
#[cfg(test)]
mod testtmp;
mod text;
mod theme;
mod toml;
mod trash;
mod tui;
mod typeahead;
mod ui;
mod util;
mod video;
mod walk;
mod xlsx;
mod xml;

use format::Format;
use std::io::{self, IsTerminal};
use std::path::Path;
use std::process::ExitCode;
use std::{env, fs};

fn main() -> ExitCode {
    let code = run();
    // Flush the animation frame-stats (opt-in via `SUCHER_ANIM_STATS`) only now,
    // after every viewer has restored the terminal, printing to stderr while the
    // alternate screen was live would corrupt the TUI (ADR 0006). A no-op when
    // the env var is unset, so a normal run stays byte-for-byte silent.
    anim::dump_stats();
    code
}

/// The `--version` line: the package version plus whether this binary was built
/// with the `data` feature. The feature is named because it decides whether
/// Parquet/JSONL/SQLite/DuckDB open in the grid at all (ADR 0016), so two
/// binaries carrying the same number can still disagree about what a file *is*,
/// which is exactly the question someone runs `--version` to settle.
fn version_line() -> String {
    let features = if cfg!(feature = "data") {
        "data"
    } else {
        "no data"
    };
    format!("sucher {} ({features})", env!("CARGO_PKG_VERSION"))
}

fn run() -> ExitCode {
    let mut plain_flag = false;
    let mut path: Option<String> = None;
    // Theme/icons overrides from the command line (highest precedence, see
    // `config::load`). Both flags take the following argument.
    let mut cli_theme: Option<String> = None;
    let mut cli_icons: Option<String> = None;
    let mut cli_layout: Option<String> = None;
    // `--no-git` forces the git gutter off, overriding env/file/default.
    let mut cli_no_git = false;
    // `--no-mouse` forces mouse capture off, overriding env/file/default.
    let mut cli_no_mouse = false;
    // `--no-animate` forces navigation animations off, overriding env/file/default.
    let mut cli_no_animate = false;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--plain" | "-p" => plain_flag = true,
            "--theme" => cli_theme = args.next(),
            "--icons" => cli_icons = args.next(),
            "--layout" => cli_layout = args.next(),
            "--no-git" => cli_no_git = true,
            "--no-mouse" => cli_no_mouse = true,
            "--no-animate" => cli_no_animate = true,
            "-h" | "--help" => {
                println!(
                    "usage: sucher [--plain] [--theme NAME] [--icons unicode|nerd|none] [--layout auto|miller|double] [--no-git] [--no-mouse] [--no-animate] [--version] [file|dir]"
                );
                return ExitCode::SUCCESS;
            }
            "-V" | "--version" => {
                println!("{}", version_line());
                return ExitCode::SUCCESS;
            }
            _ => path = Some(arg),
        }
    }

    // Resolve the palette (flag > env > file > default) and install it before
    // any viewer draws. Auto light/dark detection runs here, before the
    // alternate screen. `icons` threads through to the browser for a later phase.
    let cli_git = if cli_no_git { Some(false) } else { None };
    let cli_mouse = if cli_no_mouse { Some(false) } else { None };
    let cli_animate = if cli_no_animate { Some(false) } else { None };
    let config = config::load(
        cli_theme,
        cli_icons,
        cli_layout,
        cli_git,
        cli_mouse,
        cli_animate,
    );
    theme::init(config.palette);
    // Install the navigation-animation toggle beside the palette so any viewer,
    // including the config-less in-process `imgview`, can gate on `anim::enabled()`.
    anim::set_enabled(config.animate);
    // Same reasoning for pointer input: the browser opens viewers in-process and
    // they never see a `Config`, so `--no-mouse` travels as a global too.
    config::set_mouse_enabled(config.mouse);

    // No argument browses the current directory.
    let path = path.unwrap_or_else(|| ".".to_string());

    let interactive = !plain_flag && io::stdout().is_terminal();
    let title = file_title(&path);

    match format::classify_path(Path::new(&path)) {
        // Directories open the file browser (or a plain listing when piped).
        Format::Directory => {
            if interactive {
                if let Err(e) = dir::run(path, config.icons, config.layout, config.git) {
                    eprintln!("sucher: {e}");
                    return ExitCode::FAILURE;
                }
            } else {
                return emit(&dir::dump(&path));
            }
        }
        Format::Image => {
            if interactive {
                if let Err(e) = imgview::run(title, path.clone()) {
                    eprintln!("sucher: {e}");
                    return ExitCode::FAILURE;
                }
            } else {
                match crate::util::image_dimensions(std::path::Path::new(&path)) {
                    Ok((w, h)) => return emit(&format!("{path}: image {w}×{h}px\n")),
                    Err(e) => {
                        eprintln!("sucher: {path}: {e}");
                        return ExitCode::FAILURE;
                    }
                }
            }
        }
        // Data files (ADR 0016) reduce to the same grid viewer as spreadsheets;
        // `Format::Data` is only ever produced when the `data` feature is on.
        Format::Sheet | Format::Data => {
            if interactive {
                if let Err(e) = sheet::run(title, path.clone()) {
                    eprintln!("sucher: {e}");
                    return ExitCode::FAILURE;
                }
            } else {
                return emit(&sheet::dump(&path));
            }
        }
        Format::Svg => {
            if interactive {
                if let Err(e) = svg::run(title, path.clone()) {
                    eprintln!("sucher: {e}");
                    return ExitCode::FAILURE;
                }
            } else {
                // Piped: SVG is XML source, dump it faithfully like any text.
                return emit(&text::dump(&path));
            }
        }
        Format::Pdf => {
            if interactive {
                if let Err(e) = pdf::run(title, path.clone()) {
                    eprintln!("sucher: {e}");
                    return ExitCode::FAILURE;
                }
            } else {
                return emit(&pdf::dump(&path));
            }
        }
        Format::Video => {
            if interactive {
                if let Err(e) = video::run(title, path.clone()) {
                    eprintln!("sucher: {e}");
                    return ExitCode::FAILURE;
                }
            } else {
                return emit(&video::dump(&path));
            }
        }
        Format::Docx => {
            let src = match docx::to_markdown(&path) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("sucher: {path}: {e}");
                    return ExitCode::FAILURE;
                }
            };
            let images = if interactive {
                docx::media(&path)
            } else {
                Vec::new()
            };
            return render_markdown(interactive, title, src, images, Some(path.clone()));
        }
        Format::Pptx => {
            let src = match pptx::to_markdown(&path) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("sucher: {path}: {e}");
                    return ExitCode::FAILURE;
                }
            };
            let images = if interactive {
                pptx::media(&path)
            } else {
                Vec::new()
            };
            return render_markdown(interactive, title, src, images, Some(path.clone()));
        }
        Format::Epub => {
            let src = match epub::to_markdown(&path) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("sucher: {path}: {e}");
                    return ExitCode::FAILURE;
                }
            };
            let images = if interactive {
                epub::media(&path)
            } else {
                Vec::new()
            };
            return render_markdown(interactive, title, src, images, Some(path.clone()));
        }
        Format::Email => {
            let src = match email::to_markdown(&path) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("sucher: {path}: {e}");
                    return ExitCode::FAILURE;
                }
            };
            let images = if interactive {
                email::media(&path)
            } else {
                Vec::new()
            };
            return render_markdown(interactive, title, src, images, Some(path.clone()));
        }
        Format::Ipynb => {
            let src = match ipynb::to_markdown(&path) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("sucher: {path}: {e}");
                    return ExitCode::FAILURE;
                }
            };
            let images = if interactive {
                ipynb::media(&path)
            } else {
                Vec::new()
            };
            return render_markdown(interactive, title, src, images, Some(path.clone()));
        }
        Format::Keynote => {
            if interactive {
                if let Err(e) = keynote::run(title, path.clone()) {
                    eprintln!("sucher: {e}");
                    return ExitCode::FAILURE;
                }
            } else {
                return emit(&format!("{path}: Keynote presentation\n"));
            }
        }
        Format::Archive => {
            if interactive {
                if let Err(e) = archive::run(title, path.clone()) {
                    eprintln!("sucher: {e}");
                    return ExitCode::FAILURE;
                }
            } else {
                return emit(&archive::dump(&path));
            }
        }
        Format::Binary => {
            if interactive {
                if let Err(e) = hex::run(title, path.clone()) {
                    eprintln!("sucher: {e}");
                    return ExitCode::FAILURE;
                }
            } else {
                return emit(&hex::dump(&path));
            }
        }
        Format::Text => {
            if interactive {
                if let Err(e) = text::run(title, path.clone()) {
                    eprintln!("sucher: {e}");
                    return ExitCode::FAILURE;
                }
            } else {
                return emit(&text::dump(&path));
            }
        }
        Format::Markdown => {
            let src = match fs::read_to_string(&path) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("sucher: {path}: {e}");
                    return ExitCode::FAILURE;
                }
            };
            return render_markdown(interactive, title, src, Vec::new(), Some(path.clone()));
        }
        // HTML is reduced to markdown (ADR 0008) and rendered like docx/pptx.
        Format::Html => {
            let src = match html::to_markdown(&path) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("sucher: {path}: {e}");
                    return ExitCode::FAILURE;
                }
            };
            return render_markdown(interactive, title, src, Vec::new(), Some(path.clone()));
        }
        // Recognized but still unopenable (legacy office binaries, audio): show
        // a metadata line, never feed the bytes to a renderer.
        f @ (Format::Doc | Format::Audio) => {
            return unsupported(&path, f, interactive);
        }
    }
    ExitCode::SUCCESS
}

/// A recognized-but-unopenable file: print a concise, honest "no viewer" notice
/// with one metadata line (size + modified). Interactive callers get the notice
/// on stderr; piped callers get just the metadata line on stdout so it composes.
/// Lacking a viewer is not an error, so this returns SUCCESS.
fn unsupported(path: &str, format: Format, interactive: bool) -> ExitCode {
    let name = file_title(path);
    let meta = metadata_line(path);
    if interactive {
        eprintln!("sucher: no viewer for {} ({name})", format.label());
        eprintln!("  {meta}");
        ExitCode::SUCCESS
    } else {
        emit(&format!("{meta}\n"))
    }
}

/// Write a one-shot dump to stdout for piped/non-TTY output. A closed downstream
/// pipe (`v big.md | head`) is a normal, clean exit, so `BrokenPipe` is treated
/// as success rather than letting the `print!` macro panic on it. The buffer is
/// flushed here so there is no late broken-pipe panic during process teardown.
///
/// Control characters are stripped on the way out ([`util::strip_control`]).
/// Every dump that reaches here is file-derived text with no styling of its
/// own, so the rule is the safe default and a dump added later inherits it. The
/// one deliberately styled path, `plain::render`, writes through
/// [`emit_styled`] and sanitises the file's own text itself.
fn emit(s: &str) -> ExitCode {
    emit_styled(&util::strip_control(s))
}

/// [`emit`] without the sanitising, for the one caller that emits ANSI on purpose.
fn emit_styled(s: &str) -> ExitCode {
    use std::io::Write;
    let mut out = io::stdout();
    match out.write_all(s.as_bytes()).and_then(|()| out.flush()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("sucher: {e}");
            ExitCode::FAILURE
        }
    }
}

/// One-line "size · modified" summary for a path, human-formatted.
fn metadata_line(path: &str) -> String {
    match fs::metadata(path) {
        Ok(m) => {
            let mut s = util::human_size(m.len());
            if let Ok(t) = m.modified() {
                s.push_str(&format!("  ·  {}", util::rel_time(t)));
            }
            s
        }
        Err(e) => format!("({e})"),
    }
}

fn render_markdown(
    interactive: bool,
    title: String,
    src: String,
    images: Vec<std::path::PathBuf>,
    open: Option<String>,
) -> ExitCode {
    if interactive {
        if let Err(e) = tui::run(title, src, images, open) {
            eprintln!("sucher: {e}");
            return ExitCode::FAILURE;
        }
    } else {
        return emit_styled(&plain::render(&src));
    }
    ExitCode::SUCCESS
}

/// File name used as a viewer title.
fn file_title(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

/// Open a path in its interactive viewer. Used by the directory browser, which
/// has already torn down its own terminal; each viewer sets up and restores its
/// own. Errors are printed but never abort the caller.
pub fn open_interactive(path: &str) {
    // The browser's Enter: a pipe opened here would block with no way back.
    if dir::special(Path::new(path)) {
        return;
    }
    let title = file_title(path);
    let format = format::classify_path(Path::new(path));
    let r = match format {
        Format::Image => imgview::run(title, path.to_string()),
        Format::Svg => svg::run(title, path.to_string()),
        Format::Sheet | Format::Data => sheet::run(title, path.to_string()),
        Format::Pdf => pdf::run(title, path.to_string()),
        Format::Video => video::run(title, path.to_string()),
        Format::Text => text::run(title, path.to_string()),
        Format::Docx => match docx::to_markdown(path) {
            Ok(src) => tui::run(title, src, docx::media(path), Some(path.to_string())),
            Err(e) => {
                eprintln!("sucher: {path}: {e}");
                Ok(())
            }
        },
        Format::Pptx => match pptx::to_markdown(path) {
            Ok(src) => tui::run(title, src, pptx::media(path), Some(path.to_string())),
            Err(e) => {
                eprintln!("sucher: {path}: {e}");
                Ok(())
            }
        },
        Format::Epub => match epub::to_markdown(path) {
            Ok(src) => tui::run(title, src, epub::media(path), Some(path.to_string())),
            Err(e) => {
                eprintln!("sucher: {path}: {e}");
                Ok(())
            }
        },
        Format::Email => match email::to_markdown(path) {
            Ok(src) => tui::run(title, src, email::media(path), Some(path.to_string())),
            Err(e) => {
                eprintln!("sucher: {path}: {e}");
                Ok(())
            }
        },
        Format::Ipynb => match ipynb::to_markdown(path) {
            Ok(src) => tui::run(title, src, ipynb::media(path), Some(path.to_string())),
            Err(e) => {
                eprintln!("sucher: {path}: {e}");
                Ok(())
            }
        },
        Format::Keynote => keynote::run(title, path.to_string()),
        Format::Archive => archive::run(title, path.to_string()),
        Format::Binary => hex::run(title, path.to_string()),
        Format::Markdown => match fs::read_to_string(path) {
            Ok(src) => tui::run(title, src, Vec::new(), Some(path.to_string())),
            Err(e) => {
                eprintln!("sucher: {path}: {e}");
                Ok(())
            }
        },
        Format::Html => match html::to_markdown(path) {
            Ok(src) => tui::run(title, src, Vec::new(), Some(path.to_string())),
            Err(e) => {
                eprintln!("sucher: {path}: {e}");
                Ok(())
            }
        },
        // Directories don't reach here (the browser enters them itself); the
        // remaining variants have no viewer. The browser gates these before
        // calling, but stay honest if reached directly.
        Format::Directory | Format::Doc | Format::Audio => {
            eprintln!("sucher: no viewer for {} ({title})", format.label());
            Ok(())
        }
    };
    if let Err(e) = r {
        eprintln!("sucher: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The version line carries the real package version, so it can never drift
    /// from `Cargo.toml`, and names the build's data support either way.
    #[test]
    fn version_line_reports_version_and_data_support() {
        let line = version_line();
        assert!(line.starts_with("sucher "), "{line}");
        assert!(line.contains(env!("CARGO_PKG_VERSION")), "{line}");
        let expected = if cfg!(feature = "data") {
            "(data)"
        } else {
            "(no data)"
        };
        assert!(line.ends_with(expected), "{line}");
    }
}
