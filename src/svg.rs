// SVG viewer: rasterise the vector with resvg and show the picture *above* the
// source. The image occupies the upper region; the XML source scrolls in a pane
// below it, so an SVG is both seen and readable. Terminals without a graphics
// protocol still get the source (the image pane simply draws nothing).
//
// Rasterisation lives in [`render_svg`], reused by the directory browser's
// preview pane. Supersedes ADR-0001 D3 ("SVG is Text, no in-tree rasteriser"),
// resvg/usvg/tiny-skia are now that rasteriser.

use crate::media::ImagePane;
use crate::term::event::{self, Event, KeyCode, KeyEventKind};
use crate::theme;
use crate::ui::layout::{Constraint, Layout, Rect};
use crate::ui::style::{Color, Style};
use crate::ui::text::{Line, Span, Text};
use crate::ui::widgets::{Block, Borders, Paragraph};
use crate::ui::{DefaultTerminal, Frame};
use image::DynamicImage;
use resvg::{tiny_skia, usvg};
use std::fs;
use std::io;
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

/// Cap the rasterised bitmap's largest side, keeping crisp output bounded.
const MAX_DIM: u32 = 2000;

/// Largest file an `<image href>` may pull in.
const MAX_HREF_BYTES: u64 = 64 * 1024 * 1024;

/// usvg's resolver for `<image href="path">` reads whatever the path names, and
/// the document chooses the path: a device such as `/dev/zero` never ends and a
/// pipe never opens. Only regular files of bounded size get through.
fn href_resolver() -> usvg::ImageHrefResolver<'static> {
    let read = usvg::ImageHrefResolver::default_string_resolver();
    usvg::ImageHrefResolver {
        resolve_string: Box::new(move |href, opt, resolvers| {
            let meta = fs::metadata(opt.get_abs_path(Path::new(href))).ok()?;
            if !meta.is_file() || meta.len() > MAX_HREF_BYTES {
                return None;
            }
            read(href, opt, resolvers)
        }),
        ..usvg::ImageHrefResolver::default()
    }
}

/// The system's fonts, read once, when a document first has text. Without a
/// resolver usvg leaves text out without a word.
static FONTS: LazyLock<usvg::FontdbResolver> = LazyLock::new(|| usvg::FontdbResolver::new(fonts));

fn fonts() -> usvg::fontdb::Database {
    let mut db = usvg::fontdb::Database::new();
    db.load_system_fonts();
    // The generic families point at Microsoft's fonts, which a Linux system
    // rarely has: use the first of the usual ones that is there.
    let pick = |names: &[&str]| {
        let has = |name: &str| {
            db.faces()
                .any(|f| f.families.iter().any(|(family, _)| family == name))
        };
        names.iter().find(|n| has(n)).map(|n| n.to_string())
    };
    let sans = pick(&[
        "Arial",
        "Helvetica",
        "Liberation Sans",
        "DejaVu Sans",
        "Noto Sans",
    ]);
    let serif = pick(&[
        "Times New Roman",
        "Times",
        "Liberation Serif",
        "DejaVu Serif",
        "Noto Serif",
    ]);
    let mono = pick(&[
        "Courier New",
        "Menlo",
        "Liberation Mono",
        "DejaVu Sans Mono",
        "Noto Sans Mono",
    ]);
    // The serif family is also what an unknown family name falls back to.
    let any = db
        .faces()
        .find_map(|f| f.families.first().map(|(name, _)| name.clone()));
    if let Some(name) = serif.or_else(|| sans.clone()).or(any) {
        db.set_serif_family(name);
    }
    if let Some(name) = sans {
        db.set_sans_serif_family(name);
    }
    if let Some(name) = mono {
        db.set_monospace_family(name);
    }
    db
}

/// Rasterise an SVG file to an RGBA image. Scales up small documents for a crisp
/// result and clamps very large ones to [`MAX_DIM`]. Errors on unreadable files
/// or invalid SVG.
pub fn render_svg(path: &str) -> Result<DynamicImage, String> {
    let data = fs::read(path).map_err(|e| e.to_string())?;
    // A linked image is named relative to the document, not to where sucher runs.
    let opt = usvg::Options {
        resources_dir: Path::new(path).parent().map(Path::to_path_buf),
        ..usvg::Options::default()
    };
    let resolvers = usvg::Resolvers {
        image_href: href_resolver(),
        font: &*FONTS,
    };
    let tree = usvg::Tree::from_data(&data, &opt, &resolvers).map_err(|e| e.to_string())?;
    let size = tree.size();
    let (w0, h0) = (size.width(), size.height());
    if w0 <= 0.0 || h0 <= 0.0 {
        return Err("SVG has zero size".to_string());
    }
    // Scale so the larger side lands near MAX_DIM (never below 1×), for sharpness.
    let scale = (MAX_DIM as f32 / w0.max(h0)).clamp(1.0, 8.0);
    let w = ((w0 * scale).ceil() as u32).clamp(1, MAX_DIM);
    let h = ((h0 * scale).ceil() as u32).clamp(1, MAX_DIM);

    let mut pixmap = tiny_skia::Pixmap::new(w, h).ok_or("could not allocate pixmap")?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(w as f32 / w0, h as f32 / h0),
        &mut pixmap.as_mut(),
    );
    let rgba = image::RgbaImage::from_raw(w, h, pixmap.data().to_vec())
        .ok_or("pixmap → image conversion failed")?;
    Ok(DynamicImage::ImageRgba8(rgba))
}

struct App {
    title: String,
    path: String,
    pane: ImagePane,
    dims: (u32, u32),
    src: Vec<String>,
    offset: usize,
    text_h: u16,
}

pub fn run(title: String, path: String) -> io::Result<()> {
    let img = match render_svg(&path) {
        Ok(img) => img,
        Err(e) => {
            // No raster (invalid SVG / no allocator): fall back to the text viewer
            // so the source is still readable.
            eprintln!("sucher: {path}: {e}");
            return crate::text::run(title, path);
        }
    };
    let dims = (img.width(), img.height());
    let mut pane = ImagePane::new()?; // must probe before the alternate screen
    pane.set(img);

    let src = fs::read_to_string(&path)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();

    let mut app = App {
        title,
        path,
        pane,
        dims,
        src,
        offset: 0,
        text_h: 0,
    };
    let mut term = crate::ui::init();
    let res = app.main_loop(&mut term);
    crate::ui::restore();
    res
}

impl App {
    fn max_offset(&self) -> usize {
        self.src.len().saturating_sub(self.text_h.max(1) as usize)
    }

    fn main_loop(&mut self, term: &mut DefaultTerminal) -> io::Result<()> {
        let mut dirty = true;
        loop {
            if dirty {
                term.draw(|f| self.render(f))?;
                dirty = false;
            }
            if event::poll(Duration::from_millis(1000))? {
                match event::read()? {
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        dirty = true;
                        match key.code {
                            // Left closes the view: the source pane scrolls only
                            // vertically, so the arrow has no motion to mean instead.
                            KeyCode::Char('q') | KeyCode::Esc | KeyCode::Left => return Ok(()),
                            KeyCode::Char('x') => crate::util::open_in_native_app(&self.path),
                            KeyCode::Char('j') | KeyCode::Down => {
                                self.offset = (self.offset + 1).min(self.max_offset())
                            }
                            KeyCode::Char('k') | KeyCode::Up => {
                                self.offset = self.offset.saturating_sub(1)
                            }
                            KeyCode::Char('g') | KeyCode::Home => self.offset = 0,
                            KeyCode::Char('G') | KeyCode::End => self.offset = self.max_offset(),
                            _ => {}
                        }
                    }
                    Event::Resize(..) => dirty = true,
                    _ => {}
                }
            }
        }
    }

    fn render(&mut self, f: &mut Frame) {
        let area = f.area();
        // Image on top (~65%), source text below, then a status line.
        let rows = Layout::default()
            .constraints([
                Constraint::Percentage(65),
                Constraint::Min(0),
                Constraint::Length(1),
            ])
            .split(area);

        self.pane.render(f, rows[0]);
        self.render_source(f, rows[1]);

        let (w, h) = self.dims;
        let status = format!(
            " {}   SVG {w}×{h}px   [j/k] scroll source  [x] open  [←/q] back",
            self.title
        );
        f.render_widget(
            Paragraph::new(status).style(Style::default().fg(theme::palette().dim)),
            rows[2],
        );
    }

    fn render_source(&mut self, f: &mut Frame, area: Rect) {
        let block = Block::default().borders(Borders::TOP).title(" source ");
        let inner = block.inner(area);
        self.text_h = inner.height;
        let end = (self.offset + inner.height as usize).min(self.src.len());
        let lines: Vec<Line> = (self.offset..end)
            .map(|i| {
                Line::from(Span::styled(
                    self.src[i].clone(),
                    Style::default().fg(Color::Rgb(180, 190, 205)),
                ))
            })
            .collect();
        f.render_widget(Paragraph::new(Text::from(lines)).block(block), area);
    }
}

#[cfg(test)]
mod tests {
    use super::{fonts, render_svg};

    #[test]
    fn rasterises_sample_svg() {
        let img = render_svg("samples/vector.svg").expect("render");
        assert!(img.width() >= 100 && img.height() >= 60, "scaled up");
    }

    /// Render a 4×4 document that stretches one linked image over itself.
    fn linked(dir: &std::path::Path, href: &str) -> image::Rgba<u8> {
        let svg = dir.join("doc.svg");
        std::fs::write(
            &svg,
            format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4">
                     <image href="{href}" width="4" height="4"/>
                   </svg>"#
            ),
        )
        .unwrap();
        let img = render_svg(svg.to_str().unwrap()).expect("render");
        img.to_rgba8()[(img.width() / 2, img.height() / 2)]
    }

    #[test]
    fn text_is_drawn_whatever_the_font_is_called() {
        if fonts().is_empty() {
            return; // a machine without any font has nothing to draw with
        }
        let dir = crate::testtmp::tempdir().unwrap();
        let svg = dir.path().join("text.svg");
        for family in ["Helvetica", "sans-serif", "monospace", "No Such Font"] {
            std::fs::write(
                &svg,
                format!(
                    r#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="60">
                         <text x="10" y="45" font-size="40" font-family="{family}">Hello</text>
                       </svg>"#
                ),
            )
            .unwrap();
            let img = render_svg(svg.to_str().unwrap())
                .expect("render")
                .to_rgba8();
            assert!(img.pixels().any(|p| p.0[3] > 0), "{family} drew nothing");
        }
    }

    #[test]
    fn linked_image_is_found_beside_the_document() {
        let dir = crate::testtmp::tempdir().unwrap();
        image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255]))
            .save(dir.path().join("red.png"))
            .unwrap();
        assert_eq!(linked(dir.path(), "red.png").0, [255, 0, 0, 255]);
    }

    #[cfg(unix)]
    #[test]
    fn linked_device_is_not_read() {
        let dir = crate::testtmp::tempdir().unwrap();
        assert_eq!(linked(dir.path(), "/dev/zero").0[3], 0);
    }

    #[test]
    fn invalid_svg_errors() {
        assert!(render_svg("Cargo.toml").is_err());
    }
}
