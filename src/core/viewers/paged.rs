//! Paged graphical viewer: shows one page at a time as a terminal image.
//!
//! Split in three layers so each is replaceable and testable:
//!  * `PageSource`  - "give me page N as pixels" (PDF backend, image backend...)
//!  * `PageNav`     - pure page-number logic
//!  * `PagedViewer` - glue: asks the source for a page sized to the terminal
//!                    area and draws it with ratatui-image (Kitty/Sixel/iTerm2,
//!                    falling back to half-blocks).
//!
//! A future `ImageViewer` is just `PagedViewer` over a one-page `PageSource`.
//! Place as `viewers/paged.rs` and add `pub mod paged;` to `viewers/mod.rs`.

use super::{Viewer, ViewerEvent};
use crate::input::actions::{InputAction, ViewerAction};
use crate::theme::UiTheme;
use image::DynamicImage;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::widgets::{Block, Paragraph, Wrap};
use ratatui::Frame;
use ratatui_image::picker::Picker;
use ratatui_image::protocol::StatefulProtocol;
use ratatui_image::StatefulImage;

/// Backend that rasterises pages on demand.
pub trait PageSource {
    fn page_count(&self) -> usize;
    /// Render page `index` to fit within `width_px` x `height_px`
    /// (preserving aspect ratio).
    fn render_page(
        &mut self,
        index: usize,
        width_px: u32,
        height_px: u32,
    ) -> Result<DynamicImage, String>;
    /// Short label for the status bar ("PDF", "IMAGE").
    fn kind_label(&self) -> &'static str;
}

/// Pure page-number state with clamped navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageNav {
    page: usize,
    count: usize,
}

impl PageNav {
    pub fn new(count: usize) -> Self {
        Self {
            page: 0,
            count: count.max(1),
        }
    }
    pub fn page(&self) -> usize {
        self.page
    }
    pub fn count(&self) -> usize {
        self.count
    }
    /// Each mover returns true when the page actually changed.
    pub fn next(&mut self) -> bool {
        self.goto(self.page + 1)
    }
    pub fn prev(&mut self) -> bool {
        self.page
            .checked_sub(1)
            .map(|p| self.goto(p))
            .unwrap_or(false)
    }
    pub fn goto(&mut self, page: usize) -> bool {
        let clamped = page.min(self.count - 1);
        let changed = clamped != self.page;
        self.page = clamped;
        changed
    }
}

/// Terminal cells -> pixels using the terminal's font cell size.
pub fn target_pixels(cells_w: u16, cells_h: u16, font: (u16, u16)) -> (u32, u32) {
    (
        (cells_w as u32 * font.0 as u32).max(1),
        (cells_h as u32 * font.1 as u32).max(1),
    )
}

pub struct PagedViewer<S: PageSource> {
    source: S,
    name: String,
    nav: PageNav,
    picker: Picker,
    proto: Option<StatefulProtocol>,
    /// (page, area) the current `proto` was rendered for; re-render on change.
    rendered_for: Option<(usize, Rect)>,
    error: Option<String>,
}

impl<S: PageSource> PagedViewer<S> {
    pub fn new(source: S, name: String, picker: Picker) -> Self {
        let nav = PageNav::new(source.page_count());
        Self {
            source,
            name,
            nav,
            picker,
            proto: None,
            rendered_for: None,
            error: None,
        }
    }

    fn rerender(&mut self, area: Rect) {
        let (w, h) = target_pixels(area.width, area.height, self.picker.font_size());
        match self.source.render_page(self.nav.page(), w, h) {
            Ok(img) => {
                self.proto = Some(self.picker.new_resize_protocol(img));
                self.error = None;
            }
            Err(e) => {
                self.proto = None;
                self.error = Some(e);
            }
        }
        self.rendered_for = Some((self.nav.page(), area));
    }
}

impl<S: PageSource> Viewer for PagedViewer<S> {
    fn title(&self) -> String {
        self.name.clone()
    }

    fn kind_label(&self) -> &'static str {
        self.source.kind_label()
    }

    fn status_hint(&self) -> Option<String> {
        Some(format!("Page {}/{}", self.nav.page() + 1, self.nav.count()))
    }

    fn render(&mut self, frame: &mut Frame, area: Rect, theme: &UiTheme) {
        frame.render_widget(
            Block::default().style(
                Style::default()
                    .bg(theme.background())
                    .fg(theme.foreground()),
            ),
            area,
        );
        if self.rendered_for != Some((self.nav.page(), area)) {
            self.rerender(area);
        }
        match (&mut self.proto, &self.error) {
            (Some(proto), _) => frame.render_stateful_widget(StatefulImage::default(), area, proto),
            (None, Some(err)) => frame.render_widget(
                Paragraph::new(format!("Cannot render page: {err}")).wrap(Wrap { trim: true }),
                area,
            ),
            _ => {}
        }
    }

    fn handle_input(&mut self, action: &InputAction) -> ViewerEvent {
        let InputAction::Viewer(a) = action else {
            return ViewerEvent::None;
        };
        match a {
            ViewerAction::Close => return ViewerEvent::Close,
            ViewerAction::Scroll(dir) => {
                let (x, y) = dir.clone().to_vector();
                let delta = y as i32 + x as i32;
                if delta > 0 {
                    self.nav.next();
                } else if delta < 0 {
                    self.nav.prev();
                }
            }
            ViewerAction::PageDown => {
                self.nav.next();
            }
            ViewerAction::PageUp => {
                self.nav.prev();
            }
            ViewerAction::Home => {
                self.nav.goto(0);
            }
            ViewerAction::End => {
                self.nav.goto(usize::MAX);
            }
        }
        ViewerEvent::None
    }
}

// PDF backend

/// PDFium-backed source. Enable with `--features pdf`.
/// Needs the PDFium shared library at runtime (next to the binary, or on the
/// system library path); alternatively build pdfium-render with its static
/// feature to avoid any runtime dependency.
#[cfg(feature = "pdf")]
pub mod pdf {
    use super::PageSource;
    use image::DynamicImage;
    use pdfium_render::prelude::*;
    use std::cell::Cell;
    use std::path::Path;

    thread_local! {
        // PDFium may only be initialised once per process. Leaking the single
        // instance gives documents a 'static lifetime, which avoids a
        // self-referential struct (document borrowing its Pdfium).
        static PDFIUM: Cell<Option<&'static Pdfium>> = const { Cell::new(None) };
    }

    fn pdfium() -> Result<&'static Pdfium, String> {
        PDFIUM.with(|cell| {
            if let Some(p) = cell.get() {
                return Ok(p);
            }
            let bindings =
                Pdfium::bind_to_library(Pdfium::pdfium_platform_library_name_at_path("./"))
                    .or_else(|_| Pdfium::bind_to_system_library())
                    .map_err(|e| format!("PDFium library not found: {e}"))?;
            let p: &'static Pdfium = Box::leak(Box::new(Pdfium::new(bindings)));
            cell.set(Some(p));
            Ok(p)
        })
    }

    pub struct PdfiumSource {
        doc: PdfDocument<'static>,
    }

    impl PdfiumSource {
        pub fn open(path: &Path) -> Result<Self, String> {
            let doc = pdfium()?
                .load_pdf_from_file(path, None)
                .map_err(|e| e.to_string())?;
            Ok(Self { doc })
        }
    }

    impl PageSource for PdfiumSource {
        fn page_count(&self) -> usize {
            self.doc.pages().len() as usize
        }

        fn render_page(&mut self, index: usize, w: u32, h: u32) -> Result<DynamicImage, String> {
            let page = self
                .doc
                .pages()
                .get(index as u16)
                .map_err(|e| e.to_string())?;
            let cfg = PdfRenderConfig::new()
                .set_target_width(w as i32)
                .set_maximum_height(h as i32);
            let bitmap = page.render_with_config(&cfg).map_err(|e| e.to_string())?;
            Ok(bitmap.as_image())
        }

        fn kind_label(&self) -> &'static str {
            "PDF"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nav_clamps_at_both_ends() {
        let mut n = PageNav::new(3);
        assert!(!n.prev());
        assert!(n.next());
        assert!(n.next());
        assert!(!n.next());
        assert_eq!(n.page(), 2);
        assert!(n.prev());
        assert_eq!(n.page(), 1);
    }

    #[test]
    fn nav_handles_zero_pages_and_goto() {
        let n = PageNav::new(0);
        assert_eq!(n.count(), 1); // never 0, so clamping cannot underflow
        let mut n = PageNav::new(5);
        assert!(n.goto(99));
        assert_eq!(n.page(), 4);
        assert!(!n.goto(4));
    }

    #[test]
    fn pixel_target_scales_with_font_and_never_zero() {
        assert_eq!(target_pixels(80, 24, (8, 16)), (640, 384));
        assert_eq!(target_pixels(0, 0, (0, 0)), (1, 1));
    }
}
