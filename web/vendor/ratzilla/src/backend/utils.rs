#[cfg(feature = "canvas")]
use crate::utils::{get_screen_size, get_window_size, is_mobile};
use crate::{backend::color::ansi_to_rgb, error::Error};
#[cfg(feature = "canvas")]
use compact_str::{format_compact, CompactString};
use ratatui::{
    buffer::{Cell, CellWidth},
    style::Modifier,
};
#[cfg(feature = "canvas")]
use ratatui::{layout::Size, style::Color};
#[cfg(feature = "canvas")]
use web_sys::HtmlCanvasElement;
use web_sys::{
    wasm_bindgen::{JsCast, JsValue},
    window, CssStyleDeclaration, Document, Element, HtmlElement, Window,
};

pub struct CssAttribute {
    pub field: &'static str,
    pub value: Option<&'static str>,
}

/// Text decoration flags resolved for a DOM grid cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextDecoration {
    /// Underlined text (`text-decoration: underline`).
    Underline,
    /// Struck-through text (`text-decoration: line-through`).
    LineThrough,
    /// Both underlined and struck-through text (`text-decoration: underline line-through`).
    UnderlineLineThrough,
}

impl TextDecoration {
    /// Returns the CSS property value for `text-decoration`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Underline => "underline",
            Self::LineThrough => "line-through",
            Self::UnderlineLineThrough => "underline line-through",
        }
    }
}

/// Value in a CSSOM property change emitted by [`DomCellStyle::diff`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CssValue {
    /// A static CSS keyword value (e.g. `"bold"`).
    Static(&'static str),
    /// An sRGB `rgb(r, g, b)` color value.
    Rgb(u8, u8, u8),
}

impl CssValue {
    /// Formats the CSS value as a string.
    pub fn to_css_string(&self) -> String {
        match *self {
            Self::Static(s) => s.to_owned(),
            Self::Rgb(r, g, b) => format!("rgb({r}, {g}, {b})"),
        }
    }
}

/// A single CSSOM property update (`set_property` or `remove_property`) for a cell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CssPropertyDiff {
    /// Call `style.set_property(property, value)`.
    Set {
        /// CSS property name.
        property: &'static str,
        /// CSS property value.
        value: CssValue,
    },
    /// Call `style.remove_property(property)`.
    Remove {
        /// CSS property name.
        property: &'static str,
    },
}

/// Resolved CSSOM style state of a single DOM grid cell (`<span>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DomCellStyle {
    /// Resolved foreground RGB color, or `None` to inherit from the grid container.
    pub fg: Option<(u8, u8, u8)>,
    /// Resolved background RGB color, or `None` for transparent.
    pub bg: Option<(u8, u8, u8)>,
    /// Whether `font-weight: bold` is active.
    pub bold: bool,
    /// Whether `font-style: italic` is active.
    pub italic: bool,
    /// Active `text-decoration`, if any.
    pub text_decoration: Option<TextDecoration>,
    /// Whether `visibility: hidden` is active.
    pub hidden: bool,
    /// Whether `font-variant-numeric: tabular-nums` is active (for braille cells).
    pub tabular_nums: bool,
}

impl DomCellStyle {
    /// Resolves the CSSOM style for `cell`, resolving `Color::Reset` against
    /// `default_fg` / `default_bg` for `Modifier::REVERSED` and `Modifier::DIM`.
    pub fn from_cell(cell: &Cell, default_fg: (u8, u8, u8), default_bg: (u8, u8, u8)) -> Self {
        let mut fg = ansi_to_rgb(cell.fg);
        let mut bg = ansi_to_rgb(cell.bg);

        if cell.modifier.contains(Modifier::REVERSED) {
            let resolved_fg = fg.unwrap_or(default_fg);
            let resolved_bg = bg.unwrap_or(default_bg);
            fg = Some(resolved_bg);
            bg = Some(resolved_fg);
        }

        if cell.modifier.contains(Modifier::DIM) {
            let f = fg.unwrap_or(default_fg);
            let b = bg.unwrap_or(default_bg);
            fg = Some((
                (u16::from(f.0) + u16::from(b.0)).div_ceil(2) as u8,
                (u16::from(f.1) + u16::from(b.1)).div_ceil(2) as u8,
                (u16::from(f.2) + u16::from(b.2)).div_ceil(2) as u8,
            ));
        }

        let underline = cell.modifier.contains(Modifier::UNDERLINED);
        let crossed_out = cell.modifier.contains(Modifier::CROSSED_OUT);
        let text_decoration = match (underline, crossed_out) {
            (false, false) => None,
            (true, false) => Some(TextDecoration::Underline),
            (false, true) => Some(TextDecoration::LineThrough),
            (true, true) => Some(TextDecoration::UnderlineLineThrough),
        };

        Self {
            fg,
            bg,
            bold: cell.modifier.contains(Modifier::BOLD),
            italic: cell.modifier.contains(Modifier::ITALIC),
            text_decoration,
            hidden: cell.modifier.contains(Modifier::HIDDEN),
            tabular_nums: contains_braille(cell),
        }
    }

    /// Visits every CSSOM property update needed to transition from `prev` to `next`.
    pub fn for_each_diff<F>(prev: &Self, next: &Self, mut f: F)
    where
        F: FnMut(CssPropertyDiff),
    {
        if prev == next {
            return;
        }
        if prev.fg != next.fg {
            match next.fg {
                Some((r, g, b)) => f(CssPropertyDiff::Set {
                    property: "color",
                    value: CssValue::Rgb(r, g, b),
                }),
                None => f(CssPropertyDiff::Remove { property: "color" }),
            }
        }
        if prev.bg != next.bg {
            match next.bg {
                Some((r, g, b)) => f(CssPropertyDiff::Set {
                    property: "background-color",
                    value: CssValue::Rgb(r, g, b),
                }),
                None => f(CssPropertyDiff::Remove {
                    property: "background-color",
                }),
            }
        }
        if prev.bold != next.bold {
            if next.bold {
                f(CssPropertyDiff::Set {
                    property: "font-weight",
                    value: CssValue::Static("bold"),
                });
            } else {
                f(CssPropertyDiff::Remove {
                    property: "font-weight",
                });
            }
        }
        if prev.italic != next.italic {
            if next.italic {
                f(CssPropertyDiff::Set {
                    property: "font-style",
                    value: CssValue::Static("italic"),
                });
            } else {
                f(CssPropertyDiff::Remove {
                    property: "font-style",
                });
            }
        }
        if prev.text_decoration != next.text_decoration {
            match next.text_decoration {
                Some(dec) => f(CssPropertyDiff::Set {
                    property: "text-decoration",
                    value: CssValue::Static(dec.as_str()),
                }),
                None => f(CssPropertyDiff::Remove {
                    property: "text-decoration",
                }),
            }
        }
        if prev.hidden != next.hidden {
            if next.hidden {
                f(CssPropertyDiff::Set {
                    property: "visibility",
                    value: CssValue::Static("hidden"),
                });
            } else {
                f(CssPropertyDiff::Remove {
                    property: "visibility",
                });
            }
        }
        if prev.tabular_nums != next.tabular_nums {
            if next.tabular_nums {
                f(CssPropertyDiff::Set {
                    property: "font-variant-numeric",
                    value: CssValue::Static("tabular-nums"),
                });
            } else {
                f(CssPropertyDiff::Remove {
                    property: "font-variant-numeric",
                });
            }
        }
    }

    /// Returns the minimal list of CSSOM property updates to transition from `prev` to `next`.
    pub fn diff(prev: &Self, next: &Self) -> Vec<CssPropertyDiff> {
        let mut out = Vec::new();
        Self::for_each_diff(prev, next, |op| out.push(op));
        out
    }
}

struct RgbBuf {
    buf: [u8; 20],
    len: usize,
}

impl RgbBuf {
    fn format(r: u8, g: u8, b: u8) -> Self {
        use std::fmt::Write;
        let mut out = Self {
            buf: [0; 20],
            len: 0,
        };
        let _ = write!(&mut out, "rgb({r}, {g}, {b})");
        out
    }

    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

impl std::fmt::Write for RgbBuf {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let bytes = s.as_bytes();
        let end = self.len.saturating_add(bytes.len());
        if end > self.buf.len() {
            return Err(std::fmt::Error);
        }
        self.buf[self.len..end].copy_from_slice(bytes);
        self.len = end;
        Ok(())
    }
}

/// Applies only the changed CSSOM properties from `prev` to `next` onto `decl`.
pub(crate) fn apply_cell_style_diff(
    decl: &CssStyleDeclaration,
    prev: &DomCellStyle,
    next: &DomCellStyle,
) -> Result<(), Error> {
    if prev == next {
        return Ok(());
    }
    let mut err: Option<JsValue> = None;
    DomCellStyle::for_each_diff(prev, next, |op| {
        if err.is_some() {
            return;
        }
        let res = match op {
            CssPropertyDiff::Set { property, value } => match value {
                CssValue::Static(s) => decl.set_property(property, s),
                CssValue::Rgb(r, g, b) => {
                    let buf = RgbBuf::format(r, g, b);
                    decl.set_property(property, buf.as_str())
                }
            },
            CssPropertyDiff::Remove { property } => decl.remove_property(property).map(|_| ()),
        };
        if let Err(e) = res {
            err = Some(e);
        }
    });
    match err {
        Some(e) => Err(Error::JsValue(e)),
        None => Ok(()),
    }
}

/// Casts an [`Element`] to [`HtmlElement`], returning an [`Error`] on mismatch.
pub(crate) fn to_html_element(elem: Element) -> Result<HtmlElement, Error> {
    elem.dyn_into::<HtmlElement>()
        .map_err(|el| Error::JsValue(el.into()))
}

/// Creates a new `<span>` element with the given cell.
pub(crate) fn create_span(
    document: &Document,
    cell: &Cell,
    default_fg: (u8, u8, u8),
    default_bg: (u8, u8, u8),
) -> Result<HtmlElement, Error> {
    let span = to_html_element(document.create_element("span")?)?;
    span.set_text_content(Some(cell.symbol()));

    let style = DomCellStyle::from_cell(cell, default_fg, default_bg);
    if style != DomCellStyle::default() {
        apply_cell_style_diff(&span.style(), &DomCellStyle::default(), &style)?;
    }
    Ok(span)
}

/// Creates a new `<a>` element with the given cells.
#[allow(dead_code)]
pub(crate) fn create_anchor(document: &Document, cells: &[Cell]) -> Result<HtmlElement, Error> {
    let anchor = to_html_element(document.create_element("a")?)?;
    anchor.set_attribute(
        "href",
        &cells.iter().map(|c| c.symbol()).collect::<String>(),
    )?;
    let style = DomCellStyle::from_cell(&cells[0], (255, 255, 255), (0, 0, 0));
    apply_cell_style_diff(&anchor.style(), &DomCellStyle::default(), &style)?;
    Ok(anchor)
}

/// Update or remove a CSS property via CSSOM [`CssStyleDeclaration`].
pub(crate) fn update_css_field(attribute: CssAttribute, elem: &HtmlElement) -> Result<(), JsValue> {
    let style = elem.style();
    match attribute.value {
        Some(new_val) => style.set_property(attribute.field, new_val.trim()),
        None => {
            style.remove_property(attribute.field)?;
            Ok(())
        }
    }
}

/// Converts a Color to a CSS style.
#[cfg(feature = "canvas")]
pub(crate) fn get_canvas_color(color: Color, fallback_color: Color) -> CompactString {
    let color = ansi_to_rgb(color).unwrap_or_else(|| ansi_to_rgb(fallback_color).unwrap());

    format_compact!("rgb({}, {}, {})", color.0, color.1, color.2)
}

/// Calculates the number of pixels that can fit in the window.
pub(crate) fn get_raw_window_size() -> (u16, u16) {
    fn js_val_to_int<I: TryFrom<usize>>(val: JsValue) -> Option<I> {
        val.as_f64().and_then(|i| I::try_from(i as usize).ok())
    }

    web_sys::window()
        .and_then(|s| {
            s.inner_width()
                .ok()
                .and_then(js_val_to_int::<u16>)
                .zip(s.inner_height().ok().and_then(js_val_to_int::<u16>))
        })
        .unwrap_or((120, 120))
}

/// Returns the number of pixels that can fit in the window.
#[allow(clippy::unwrap_used)]
pub(crate) fn get_raw_screen_size() -> (i32, i32) {
    let s = web_sys::window().unwrap().screen().unwrap();
    (s.width().unwrap(), s.height().unwrap())
}

/// Returns a buffer based on the screen size.
#[cfg(feature = "canvas")]
pub(crate) fn get_sized_buffer() -> Vec<Vec<Cell>> {
    let size = get_size();
    vec![vec![Cell::default(); size.width as usize]; size.height as usize]
}

/// Returns a buffer size based on the screen size.
#[cfg(feature = "canvas")]
pub(crate) fn get_size() -> Size {
    if is_mobile() {
        get_screen_size()
    } else {
        get_window_size()
    }
}

/// Returns a buffer based on the canvas size.
#[cfg(feature = "canvas")]
pub(crate) fn get_sized_buffer_from_canvas(canvas: &HtmlCanvasElement) -> Vec<Vec<Cell>> {
    let width = canvas.client_width() as u16 / 10_u16;
    let height = canvas.client_height() as u16 / 19_u16;
    vec![vec![Cell::default(); width as usize]; height as usize]
}

/// Returns the document object from the window.
pub(crate) fn get_document() -> Result<Document, Error> {
    get_window()?
        .document()
        .ok_or(Error::UnableToRetrieveDocument)
}

/// Returns the window object.
pub(crate) fn get_window() -> Result<Window, Error> {
    window().ok_or(Error::UnableToRetrieveWindow)
}

/// Returns the device pixel ratio from the window.
pub(crate) fn get_device_pixel_ratio() -> f32 {
    get_window().map(|w| w.device_pixel_ratio()).unwrap_or(1.0) as f32
}

/// Returns an element by its ID or the body element if no ID is provided.
pub(crate) fn get_element_by_id_or_body(id: Option<&String>) -> Result<web_sys::Element, Error> {
    match id {
        Some(id) => get_document()?
            .get_element_by_id(id)
            .ok_or_else(|| Error::UnableToRetrieveElementById(id.to_string())),
        None => get_document()?
            .body()
            .ok_or(Error::UnableToRetrieveBody)
            .map(|body| body.into()),
    }
}

/// Returns the performance object from the window.
#[cfg(feature = "webgl2")]
pub(crate) fn performance() -> Result<web_sys::Performance, Error> {
    Ok(get_window()?
        .performance()
        .ok_or(Error::UnableToRetrieveComponent("Performance"))?)
}

/// Creates a new canvas element in the specified parent element with the
/// given width and height.
#[cfg(feature = "canvas")]
pub(crate) fn create_canvas_in_element(
    parent: &Element,
    width: u32,
    height: u32,
) -> Result<HtmlCanvasElement, Error> {
    let element = get_document()?.create_element("canvas")?;

    let canvas = element
        .clone()
        .dyn_into::<HtmlCanvasElement>()
        .map_err(|_| ())
        .expect("Unable to cast canvas element");
    canvas.set_width(width);
    canvas.set_height(height);

    parent.append_child(&element)?;

    Ok(canvas)
}

/// How many cells after `cell` its glyph covers, as ratatui counts them ([`CellWidth`]:
/// wide glyphs, halfwidth sound marks, a forced width). Ratatui leaves those cells out of
/// what it hands a backend, so the grid blanks them itself.
pub fn covered_followers(cell: &Cell) -> u16 {
    cell.cell_width().saturating_sub(1)
}

/// Checks if the given cell contains a braille character.
fn contains_braille(cell: &Cell) -> bool {
    cell.symbol()
        .chars()
        .next()
        .is_some_and(|c| ('\u{2800}'..='\u{28FF}').contains(&c))
}

#[cfg(all(test, target_family = "wasm"))]
mod tests {
    use super::*;
    use wasm_bindgen_test::*;
    use web_sys::window;

    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    fn create_elem_with_style(props: &[(&str, &str)]) -> HtmlElement {
        let doc = window().unwrap().document().unwrap();
        let el: HtmlElement = doc.create_element("div").unwrap().dyn_into().unwrap();
        let style = el.style();
        for (k, v) in props {
            style.set_property(k, v).unwrap();
        }
        el
    }

    #[wasm_bindgen_test]
    fn test_add_new_field() {
        let el = create_elem_with_style(&[("color", "red")]);
        let attr = CssAttribute {
            field: "background-color",
            value: Some("blue"),
        };
        update_css_field(attr, &el).unwrap();
        let style = el.style();
        assert_eq!(style.get_property_value("color").unwrap(), "red");
        assert_eq!(
            style.get_property_value("background-color").unwrap(),
            "blue"
        );
    }

    #[wasm_bindgen_test]
    fn test_update_existing_field() {
        let el = create_elem_with_style(&[("color", "red")]);
        let attr = CssAttribute {
            field: "color",
            value: Some("green"),
        };
        update_css_field(attr, &el).unwrap();
        assert_eq!(el.style().get_property_value("color").unwrap(), "green");
    }

    #[wasm_bindgen_test]
    fn test_remove_field() {
        let el = create_elem_with_style(&[("color", "red"), ("background-color", "blue")]);
        let attr = CssAttribute {
            field: "color",
            value: None,
        };
        update_css_field(attr, &el).unwrap();
        let style = el.style();
        assert_eq!(style.get_property_value("color").unwrap(), "");
        assert_eq!(
            style.get_property_value("background-color").unwrap(),
            "blue"
        );
    }

    #[wasm_bindgen_test]
    fn test_remove_last_field_clears_property() {
        let el = create_elem_with_style(&[("color", "red")]);
        let attr = CssAttribute {
            field: "color",
            value: None,
        };
        update_css_field(attr, &el).unwrap();
        assert_eq!(el.style().get_property_value("color").unwrap(), "");
    }
}
