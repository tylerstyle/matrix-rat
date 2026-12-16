use std::{
    cell::Cell as StdCell,
    io::{Error as IoError, Result as IoResult},
    rc::Rc,
};

use ratatui::{
    backend::WindowSize,
    buffer::Cell,
    layout::{Position, Size},
    prelude::{backend::ClearType, Backend},
};
use web_sys::{wasm_bindgen::JsCast, window, Document, Element, HtmlElement, Node};

use crate::{
    backend::{
        cell_sized::CellSized,
        event_callback::{
            create_mouse_event, EventCallback, MouseConfig, KEY_EVENT_TYPES, MOUSE_EVENT_TYPES,
        },
        utils::*,
    },
    error::Error,
    event::{KeyEvent, MouseEvent},
    render::WebEventHandler,
    CursorShape,
};

/// Default cell size used as a fallback when measurement fails.
const DEFAULT_CELL_SIZE: (f64, f64) = (10.0, 20.0);

/// Options for the [`DomBackend`].
#[derive(Debug, Default)]
pub struct DomBackendOptions {
    /// The element ID.
    grid_id: Option<String>,
    /// The cursor shape.
    cursor_shape: CursorShape,
}

impl DomBackendOptions {
    /// Constructs a new [`DomBackendOptions`].
    pub fn new(grid_id: Option<String>, cursor_shape: CursorShape) -> Self {
        Self {
            grid_id,
            cursor_shape,
        }
    }

    /// Returns the grid ID.
    ///
    /// - If the grid ID is not set, it returns `"grid"`.
    /// - If the grid ID is set, it returns the grid ID suffixed with
    ///   `"_ratzilla_grid"`.
    pub fn grid_id(&self) -> String {
        match &self.grid_id {
            Some(id) => format!("{id}_ratzilla_grid"),
            None => "grid".to_string(),
        }
    }

    /// Returns the [`CursorShape`].
    pub fn cursor_shape(&self) -> &CursorShape {
        &self.cursor_shape
    }
}

/// DOM backend.
///
/// This backend uses the DOM to render the content to the screen.
///
/// In other words, it transforms the [`Cell`]s into `<span>`s which are then
/// appended to a `<pre>` element.
pub struct DomBackend {
    /// Whether the backend has been initialized.
    initialized: bool,
    /// Size measured on resize, applied by the next draw.
    pending_resize: Rc<StdCell<Option<GridMeasurement>>>,
    /// Cells.
    cells: Vec<HtmlElement>,
    /// Cached child `Text` node per cell, indexed in parallel with `cells`. Updating
    /// `Node::set_node_value` reuses the existing DOM `Text` node instead of destroying
    /// and re-allocating a new node on every symbol change.
    text_nodes: Vec<Option<Node>>,
    /// Last applied CSSOM styles per cell, indexed in parallel with `cells`.
    last_styles: Vec<DomCellStyle>,
    /// Last written text symbol per cell, indexed in parallel with `cells`.
    last_symbols: Vec<String>,
    /// Default foreground color used when resolving `Color::Reset` in `REVERSED`/`DIM`.
    default_fg: (u8, u8, u8),
    /// Default background color used when resolving `Color::Reset` in `REVERSED`/`DIM`.
    default_bg: (u8, u8, u8),
    /// Grid element.
    grid: Element,
    /// The parent of the grid element.
    grid_parent: Element,
    /// Document.
    document: Document,
    /// Options.
    options: DomBackendOptions,
    /// Cursor position.
    cursor_position: Option<Position>,
    /// Last Cursor position.
    last_cursor_position: Option<Position>,
    /// Buffer size to pass to [`ratatui::Terminal`]
    size: Size,
    /// Measured cell dimensions in pixels (width, height).
    cell_size: (f64, f64),
    /// Resize event callback handler.
    _resize_callback: EventCallback<web_sys::Event>,
    /// Mouse event callback handler.
    mouse_callback: Option<DomMouseCallbackState>,
    /// Key event callback handler.
    key_callback: Option<EventCallback<web_sys::KeyboardEvent>>,
}

/// Cell and grid size measured on resize.
#[derive(Debug, Clone, Copy)]
struct GridMeasurement {
    /// Cell dimensions in pixels (width, height).
    cell_size: (f64, f64),
    /// Grid size in cells.
    size: Size,
}

/// Type alias for mouse event callback state.
type DomMouseCallbackState = EventCallback<web_sys::MouseEvent>;

impl std::fmt::Debug for DomBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DomBackend")
            .field("initialized", &self.initialized)
            .field("pending_resize", &self.pending_resize)
            .field("cells", &format!("[{} cells]", self.cells.len()))
            .field("size", &self.size)
            .field("cell_size", &self.cell_size)
            .field("cursor_position", &self.cursor_position)
            .field("resize_callback", &"...")
            .field("mouse_callback", &self.mouse_callback.is_some())
            .field("key_callback", &self.key_callback.is_some())
            .finish()
    }
}

impl DomBackend {
    /// Constructs a new [`DomBackend`].
    pub fn new() -> Result<Self, Error> {
        Self::new_with_options(DomBackendOptions::default())
    }

    /// Constructs a new [`DomBackend`] and uses the given element ID for the grid.
    pub fn new_by_id(id: &str) -> Result<Self, Error> {
        Self::new_with_options(DomBackendOptions::new(
            Some(id.to_string()),
            CursorShape::default(),
        ))
    }

    /// Set the [`CursorShape`].
    pub fn set_cursor_shape(mut self, shape: CursorShape) -> Self {
        self.options.cursor_shape = shape;
        self
    }

    /// Sets the fallback sRGB foreground and background colors used when resolving
    /// `Color::Reset` for `Modifier::REVERSED` and `Modifier::DIM`.
    pub fn set_default_colors(&mut self, fg: (u8, u8, u8), bg: (u8, u8, u8)) {
        self.default_fg = fg;
        self.default_bg = bg;
    }

    /// Returns the cached `<span>` element at grid coordinates `(x, y)` in O(1) without
    /// walking the live DOM tree.
    pub fn cell_element(&self, x: u16, y: u16) -> Option<&HtmlElement> {
        if x >= self.size.width || y >= self.size.height {
            return None;
        }
        let idx = usize::from(y) * usize::from(self.size.width) + usize::from(x);
        self.cells.get(idx)
    }

    /// Constructs a new [`DomBackend`] with the given options.
    pub fn new_with_options(options: DomBackendOptions) -> Result<Self, Error> {
        let window = window().ok_or(Error::UnableToRetrieveWindow)?;
        let document = window.document().ok_or(Error::UnableToRetrieveDocument)?;
        let grid_parent = get_element_by_id_or_body(options.grid_id.as_ref())?;
        let cell_size =
            Self::measure_cell_size(&document, &grid_parent).unwrap_or(DEFAULT_CELL_SIZE);
        let size = Self::calculate_size(&grid_parent, cell_size);

        // Measured here, not in draw: ratatui calls size() before draw.
        let pending_resize = Rc::new(StdCell::new(None));
        let resize_callback = EventCallback::new(window.clone(), Self::RESIZE_EVENT_TYPES, {
            let pending_resize = pending_resize.clone();
            let document = document.clone();
            let grid_parent = grid_parent.clone();
            let grid_id = options.grid_id();
            move |_: web_sys::Event| {
                if document.get_element_by_id(&grid_id).is_some() {
                    grid_parent.set_text_content(Some(""));
                }
                let cell_size =
                    Self::measure_cell_size(&document, &grid_parent).unwrap_or(DEFAULT_CELL_SIZE);
                let size = Self::calculate_size(&grid_parent, cell_size);
                pending_resize.set(Some(GridMeasurement { cell_size, size }));
            }
        })?;

        let mut backend = Self {
            initialized: false,
            pending_resize,
            cells: vec![],
            text_nodes: vec![],
            last_styles: vec![],
            last_symbols: vec![],
            default_fg: (255, 255, 255),
            default_bg: (0, 0, 0),
            grid: document.create_element("div")?,
            grid_parent,
            options,
            document,
            cursor_position: None,
            last_cursor_position: None,
            size,
            cell_size,
            _resize_callback: resize_callback,
            mouse_callback: None,
            key_callback: None,
        };
        backend.reset_grid()?;
        Ok(backend)
    }

    /// Measures the pixel dimensions of a single terminal cell.
    ///
    /// Creates a temporary `<pre><span>` probe element that inherits the
    /// page's CSS (font-family, font-size, etc.), measures it with
    /// `getBoundingClientRect()`, then removes the probe.
    fn measure_cell_size(document: &Document, parent: &Element) -> Result<(f64, f64), Error> {
        let pre = to_html_element(document.create_element("pre")?)?;
        let pre_style = pre.style();
        pre_style.set_property("margin", "0")?;
        pre_style.set_property("padding", "0")?;
        pre_style.set_property("border", "0")?;
        pre_style.set_property("line-height", "normal")?;
        let span = to_html_element(document.create_element("span")?)?;
        span.set_text_content(Some("\u{2588}"));
        let span_style = span.style();
        span_style.set_property("display", "inline-block")?;
        span_style.set_property("width", "1ch")?;
        pre.append_child(&span)?;
        parent.append_child(&pre)?;

        let rect = span.get_bounding_client_rect();
        let width = rect.width();
        let height = rect.height();

        parent.remove_child(&pre)?;

        if width > 0.0 && height > 0.0 {
            Ok((width, height))
        } else {
            Ok(DEFAULT_CELL_SIZE)
        }
    }

    /// Calculates the grid size in cells based on the parent element's dimensions and cell size.
    fn calculate_size(parent: &Element, cell_size: (f64, f64)) -> Size {
        let rect = parent.get_bounding_client_rect();
        let (parent_w, parent_h) = (rect.width(), rect.height());

        // Fall back to window dimensions if the parent has no size
        // (e.g. empty <body> with no explicit height)
        let (w, h) = if parent_w > 0.0 && parent_h > 0.0 {
            (parent_w, parent_h)
        } else {
            let (ww, wh) = get_raw_window_size();
            (ww as f64, wh as f64)
        };

        Size::new((w / cell_size.0) as u16, (h / cell_size.1) as u16)
    }

    /// Resize event types.
    const RESIZE_EVENT_TYPES: &[&str] = &["resize"];

    /// Reset the grid and clear the cells.
    fn reset_grid(&mut self) -> Result<(), Error> {
        self.grid = self.document.create_element("div")?;
        self.grid.set_attribute("id", &self.options.grid_id())?;
        // Prevent browser auto-translate (e.g. Chrome translate) from wrapping cell
        // Text nodes in <font> elements, which would detach cached `text_nodes`.
        self.grid.set_attribute("translate", "no")?;
        self.cells.clear();
        self.text_nodes.clear();
        self.last_styles.clear();
        self.last_symbols.clear();
        Ok(())
    }

    /// Pre-render a blank content to the screen.
    ///
    /// This function is called from [`draw`] once (or after a resize)
    /// to render the right number of cells to the screen.
    fn populate(&mut self) -> Result<(), Error> {
        let total = usize::from(self.size.width).saturating_mul(usize::from(self.size.height));
        self.cells.clear();
        self.cells.reserve(total);
        self.text_nodes.clear();
        self.text_nodes.reserve(total);
        self.last_styles.clear();
        self.last_styles.reserve(total);
        self.last_symbols.clear();
        self.last_symbols.reserve(total);
        let default_cell = Cell::default();
        let default_symbol = default_cell.symbol();
        let line_height = format!("{}px", self.cell_size.1);
        for _y in 0..self.size.height {
            let mut line_cells: Vec<HtmlElement> = Vec::with_capacity(usize::from(self.size.width));
            for _x in 0..self.size.width {
                let span = create_span(
                    &self.document,
                    &default_cell,
                    self.default_fg,
                    self.default_bg,
                )?;
                self.text_nodes.push(span.first_child());
                self.cells.push(span.clone());
                self.last_styles.push(DomCellStyle::default());
                self.last_symbols.push(default_symbol.to_owned());
                line_cells.push(span);
            }

            // Create a <pre> element for the line
            let pre = to_html_element(self.document.create_element("pre")?)?;
            pre.style().set_property("height", &line_height)?;

            // Append all elements (spans and anchors) to the <pre>
            for elem in line_cells {
                pre.append_child(&elem)?;
            }

            // Append the <pre> to the grid
            self.grid.append_child(&pre)?;
        }
        Ok(())
    }
}

impl CellSized for DomBackend {
    fn cell_size_px(&self) -> (f32, f32) {
        let dpr = get_device_pixel_ratio();
        (self.cell_size.0 as f32 * dpr, self.cell_size.1 as f32 * dpr)
    }

    fn cell_size_css_px(&self) -> (f32, f32) {
        (self.cell_size.0 as f32, self.cell_size.1 as f32)
    }
}

impl Backend for DomBackend {
    type Error = IoError;

    /// Draw the new content to the screen.
    ///
    /// This function is called in the [`ratatui::Terminal::flush`] function.
    /// This function recreate the DOM structure when it gets a resize event.
    fn draw<'a, I>(&mut self, content: I) -> IoResult<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        // Only runs on resize event.
        if let Some(measured) = self.pending_resize.take() {
            self.cell_size = measured.cell_size;
            if measured.size == self.size {
                // ratatui redraws only changed cells at an unchanged size, so
                // put back the old grid, which the resize listener detached.
                let line_height = format!("{}px", self.cell_size.1);
                let mut row = self.grid.first_element_child();
                while let Some(line) = row {
                    if let Ok(html_line) = line.clone().dyn_into::<HtmlElement>() {
                        html_line
                            .style()
                            .set_property("height", &line_height)
                            .map_err(Error::from)?;
                    }
                    row = line.next_element_sibling();
                }
                if self.initialized {
                    self.grid_parent
                        .append_child(&self.grid)
                        .map_err(Error::from)?;
                }
            } else {
                self.size = measured.size;
                self.reset_grid()?;
                self.initialized = false;
            }
        }

        if !self.initialized {
            self.initialized = true;

            // Clear cursor position to avoid modifying css style of a non-existent cell
            self.cursor_position = None;
            self.last_cursor_position = None;

            // Populate all rows and spans while detached so the browser sees one DOM insert.
            self.populate()?;
            self.grid_parent
                .append_child(&self.grid)
                .map_err(Error::from)?;
        }

        let width = usize::from(self.size.width);
        let default_fg = self.default_fg;
        let default_bg = self.default_bg;
        let blank_cell = Cell::new("");
        for (x, y, cell) in content {
            let cell_position = usize::from(y) * width + usize::from(x);
            let symbol = cell.symbol();
            if let (Some(elem), Some(prev_style), Some(prev_symbol)) = (
                self.cells.get(cell_position),
                self.last_styles.get_mut(cell_position),
                self.last_symbols.get_mut(cell_position),
            ) {
                if prev_symbol.as_str() != symbol {
                    if let Some(Some(text_node)) = self.text_nodes.get(cell_position) {
                        text_node.set_node_value(Some(symbol));
                    } else {
                        elem.set_text_content(Some(symbol));
                    }
                    prev_symbol.clear();
                    prev_symbol.push_str(symbol);
                }
                let next_style = DomCellStyle::from_cell(cell, default_fg, default_bg);
                if *prev_style != next_style {
                    apply_cell_style_diff(&elem.style(), prev_style, &next_style)?;
                    *prev_style = next_style;
                }
            }

            // Don't display the cells a wide glyph covers: as many as ratatui counts for it,
            // which leaves them out of what it hands over (what was there would still show).
            for follower in 1..=usize::from(covered_followers(cell)) {
                if usize::from(x) + follower >= width {
                    break;
                }
                let next_position = cell_position + follower;
                if let (Some(next_elem), Some(next_prev), Some(next_sym)) = (
                    self.cells.get(next_position),
                    self.last_styles.get_mut(next_position),
                    self.last_symbols.get_mut(next_position),
                ) {
                    if !next_sym.is_empty() {
                        if let Some(Some(text_node)) = self.text_nodes.get(next_position) {
                            text_node.set_node_value(Some(""));
                        } else {
                            next_elem.set_text_content(Some(""));
                        }
                        next_sym.clear();
                    }
                    let blank_style = DomCellStyle::from_cell(&blank_cell, default_fg, default_bg);
                    if *next_prev != blank_style {
                        apply_cell_style_diff(&next_elem.style(), next_prev, &blank_style)?;
                        *next_prev = blank_style;
                    }
                }
            }
        }

        Ok(())
    }

    /// This function is called after the [`DomBackend::draw`] function.
    ///
    /// This function does nothing because the content is directly
    /// displayed by the draw function.
    fn flush(&mut self) -> IoResult<()> {
        Ok(())
    }

    fn hide_cursor(&mut self) -> IoResult<()> {
        if let Some(pos) = self.cursor_position {
            let cell_position = (pos.y * self.size.width + pos.x) as usize;

            // Use CursorShape::None to clear cursor CSS
            update_css_field(
                CursorShape::None.get_css_attribute(),
                &self.cells[cell_position],
            )
            .map_err(Error::from)?;
        }

        Ok(())
    }

    fn show_cursor(&mut self) -> IoResult<()> {
        // Remove cursor at last position
        if let Some(pos) = self.last_cursor_position {
            let cell_position = (pos.y * self.size.width + pos.x) as usize;
            update_css_field(
                CursorShape::None.get_css_attribute(),
                &self.cells[cell_position],
            )
            .map_err(Error::from)?;
        }

        // Show cursor at current position
        if let Some(pos) = self.cursor_position {
            let cell_position = (pos.y * self.size.width + pos.x) as usize;

            update_css_field(
                self.options.cursor_shape.get_css_attribute(),
                &self.cells[cell_position],
            )
            .map_err(Error::from)?;
        }

        Ok(())
    }

    fn get_cursor(&mut self) -> IoResult<(u16, u16)> {
        Ok((0, 0))
    }

    fn set_cursor(&mut self, _x: u16, _y: u16) -> IoResult<()> {
        Ok(())
    }

    fn clear(&mut self) -> IoResult<()> {
        Ok(())
    }

    fn size(&self) -> IoResult<Size> {
        Ok(self
            .pending_resize
            .get()
            .map_or(self.size, |measured| measured.size))
    }

    fn window_size(&mut self) -> IoResult<WindowSize> {
        let (size, cell_size) = self
            .pending_resize
            .get()
            .map_or((self.size, self.cell_size), |measured| {
                (measured.size, measured.cell_size)
            });
        Ok(WindowSize {
            columns_rows: size,
            pixels: Size::new(
                (size.width as f64 * cell_size.0) as u16,
                (size.height as f64 * cell_size.1) as u16,
            ),
        })
    }

    fn get_cursor_position(&mut self) -> IoResult<Position> {
        match self.cursor_position {
            None => Ok((0, 0).into()),
            Some(position) => Ok(position),
        }
    }

    /// Update cursor_position and last_cursor_position
    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> IoResult<()> {
        self.last_cursor_position = self.cursor_position;
        self.cursor_position = Some(position.into());

        Ok(())
    }

    fn clear_region(&mut self, clear_type: ClearType) -> Result<(), Self::Error> {
        match clear_type {
            ClearType::All => self.clear(),
            _ => Err(IoError::other("unimplemented")),
        }
    }
}

impl WebEventHandler for DomBackend {
    fn on_mouse_event<F>(&mut self, mut callback: F) -> Result<(), Error>
    where
        F: FnMut(MouseEvent) + 'static,
    {
        // Clear any existing handlers first
        self.clear_mouse_events();

        // Configure coordinate translation for DOM backend
        // Cell dimensions are derived from element dimensions / grid size
        let config = MouseConfig::new(self.size.width, self.size.height);

        // Use the grid element for coordinate calculation
        let element = self.grid.clone();

        // Create mouse event callback
        let mouse_callback = EventCallback::new(
            self.grid.clone(),
            MOUSE_EVENT_TYPES,
            move |event: web_sys::MouseEvent| {
                let mouse_event = create_mouse_event(&event, &element, &config);
                callback(mouse_event);
            },
        )?;

        self.mouse_callback = Some(mouse_callback);

        Ok(())
    }

    fn clear_mouse_events(&mut self) {
        self.mouse_callback = None;
    }

    fn on_key_event<F>(&mut self, mut callback: F) -> Result<(), Error>
    where
        F: FnMut(KeyEvent) + 'static,
    {
        // Clear any existing handlers first
        self.clear_key_events();

        // Make the grid element focusable so it can receive key events
        self.grid.set_attribute("tabindex", "0")?;

        self.key_callback = Some(EventCallback::new(
            self.grid.clone(),
            KEY_EVENT_TYPES,
            move |event: web_sys::KeyboardEvent| {
                callback(event.into());
            },
        )?);

        Ok(())
    }

    fn clear_key_events(&mut self) {
        self.key_callback = None;
    }
}

#[cfg(all(test, target_family = "wasm"))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use ratatui::{widgets::Block, Terminal};
    use wasm_bindgen_test::*;

    wasm_bindgen_test_configure!(run_in_browser);

    /// Appends a parent of a fixed size, so the grid doesn't depend on the window.
    fn sized_parent(id: &str, width: u32, height: u32) -> Element {
        let document = window().unwrap().document().unwrap();
        let parent = document.create_element("div").unwrap();
        parent.set_id(id);
        set_parent_size(&parent, width, height);
        document.body().unwrap().append_child(&parent).unwrap();
        parent
    }

    fn set_parent_size(parent: &Element, width: u32, height: u32) {
        let html: &HtmlElement = parent.unchecked_ref();
        let style = html.style();
        style.set_property("width", &format!("{width}px")).unwrap();
        style
            .set_property("height", &format!("{height}px"))
            .unwrap();
    }

    /// The rows and columns of the grid in the DOM.
    fn dom_grid_size(parent: &Element) -> Size {
        let grid = parent.first_element_child().unwrap();
        let rows = grid.child_element_count();
        let cols = grid.first_element_child().unwrap().child_element_count();
        Size::new(cols as u16, rows as u16)
    }

    fn fire_resize() {
        let resize = web_sys::Event::new("resize").unwrap();
        window().unwrap().dispatch_event(&resize).unwrap();
    }

    fn draw(terminal: &mut Terminal<DomBackend>) {
        terminal
            .draw(|frame| frame.render_widget(Block::bordered(), frame.area()))
            .unwrap();
    }

    #[wasm_bindgen_test]
    fn size_matches_grid() {
        let parent = sized_parent("size_matches_grid", 300, 200);
        let mut terminal =
            Terminal::new(DomBackend::new_by_id("size_matches_grid").unwrap()).unwrap();
        draw(&mut terminal);
        assert_eq!(terminal.size().unwrap(), dom_grid_size(&parent));
    }

    #[wasm_bindgen_test]
    fn size_matches_grid_after_resize() {
        let parent = sized_parent("size_matches_grid_after_resize", 300, 200);
        let mut terminal =
            Terminal::new(DomBackend::new_by_id("size_matches_grid_after_resize").unwrap())
                .unwrap();
        draw(&mut terminal);
        let before = terminal.size().unwrap();

        set_parent_size(&parent, 200, 100);
        fire_resize();
        draw(&mut terminal);

        assert_ne!(terminal.size().unwrap(), before);
        assert_eq!(terminal.size().unwrap(), dom_grid_size(&parent));
    }

    #[wasm_bindgen_test]
    fn keeps_content_after_same_size_resize() {
        let parent = sized_parent("keeps_content_after_same_size_resize", 300, 200);
        let mut terminal =
            Terminal::new(DomBackend::new_by_id("keeps_content_after_same_size_resize").unwrap())
                .unwrap();
        draw(&mut terminal);
        let drawn = parent.text_content().unwrap();

        fire_resize();
        draw(&mut terminal);

        assert_eq!(parent.text_content().unwrap(), drawn);
    }

    #[wasm_bindgen_test]
    fn rows_follow_cell_height_after_same_size_resize() {
        // Sized in `em`, so a bigger font gives bigger cells but the same grid.
        let parent = sized_parent("rows_follow_cell_height", 0, 0);
        let html: &HtmlElement = parent.unchecked_ref();
        let set_font = |font: u32| {
            let style = html.style();
            style
                .set_property("font-size", &format!("{font}px"))
                .unwrap();
            style.set_property("width", "30em").unwrap();
            style.set_property("height", "20em").unwrap();
        };
        set_font(16);
        let mut terminal =
            Terminal::new(DomBackend::new_by_id("rows_follow_cell_height").unwrap()).unwrap();
        draw(&mut terminal);
        let size = terminal.size().unwrap();
        let row_height = || {
            let grid = parent.first_element_child().unwrap();
            grid.first_element_child()
                .unwrap()
                .get_bounding_client_rect()
                .height() as f32
        };
        let before = row_height();

        set_font(24);
        fire_resize();
        draw(&mut terminal);

        assert_eq!(terminal.size().unwrap(), size);
        assert_ne!(row_height(), before);
        assert_eq!(row_height(), terminal.backend().cell_size_css_px().1);
    }

    #[wasm_bindgen_test]
    fn cell_element_indexes_cells_directly_and_bounds_checks() {
        let parent = sized_parent("cell_element_direct", 300, 200);
        let mut terminal =
            Terminal::new(DomBackend::new_by_id("cell_element_direct").unwrap()).unwrap();
        draw(&mut terminal);
        let size = terminal.size().unwrap();
        assert!(terminal.backend().cell_element(0, 0).is_some());
        assert!(terminal
            .backend()
            .cell_element(size.width - 1, size.height - 1)
            .is_some());
        assert!(terminal.backend().cell_element(size.width, 0).is_none());
        assert!(terminal.backend().cell_element(0, size.height).is_none());
        let first_dom = parent
            .first_element_child()
            .unwrap()
            .first_element_child()
            .unwrap()
            .first_element_child()
            .unwrap();
        assert_eq!(
            terminal.backend().cell_element(0, 0).unwrap().as_ref() as &Element,
            &first_dom
        );
    }

    #[wasm_bindgen_test]
    fn detached_populate_attaches_complete_grid_on_first_draw() {
        let parent = sized_parent("detached_populate_complete", 300, 200);
        let mut terminal =
            Terminal::new(DomBackend::new_by_id("detached_populate_complete").unwrap()).unwrap();
        // Before the first draw, the grid is not attached to its parent yet.
        assert_eq!(parent.child_element_count(), 0);

        draw(&mut terminal);

        let size = terminal.size().unwrap();
        assert_eq!(parent.child_element_count(), 1);
        let grid = parent.first_element_child().unwrap();
        assert_eq!(grid.child_element_count(), u32::from(size.height));
        let mut row_opt = grid.first_element_child();
        for y in 0..size.height {
            let row = row_opt.expect("row element missing");
            assert_eq!(row.child_element_count(), u32::from(size.width));
            let mut cell_opt = row.first_element_child();
            for x in 0..size.width {
                let dom_cell = cell_opt.expect("cell element missing");
                assert_eq!(
                    terminal.backend().cell_element(x, y).unwrap().as_ref() as &Element,
                    &dom_cell
                );
                cell_opt = dom_cell.next_element_sibling();
            }
            assert!(cell_opt.is_none());
            row_opt = row.next_element_sibling();
        }
        assert!(row_opt.is_none());
    }

    #[wasm_bindgen_test]
    fn style_and_symbol_caches_stay_in_sync_across_updates_and_wide_glyphs() {
        use ratatui::{
            style::{Color, Style},
            text::{Line, Span},
            widgets::Paragraph,
        };

        let _parent = sized_parent("cache_sync_updates", 300, 120);
        let mut terminal =
            Terminal::new(DomBackend::new_by_id("cache_sync_updates").unwrap()).unwrap();

        let render_row0 = |terminal: &mut Terminal<DomBackend>, text: &str, fg: Color| {
            terminal
                .draw(|frame| {
                    let area = frame.area();
                    let line = Line::from(Span::styled(text.to_owned(), Style::default().fg(fg)));
                    frame.render_widget(Paragraph::new(line), area);
                })
                .unwrap();
        };
        let cell_text = |terminal: &Terminal<DomBackend>, x: u16| -> String {
            terminal
                .backend()
                .cell_element(x, 0)
                .unwrap()
                .text_content()
                .unwrap_or_default()
        };
        let cell_color = |terminal: &Terminal<DomBackend>, x: u16| -> String {
            terminal
                .backend()
                .cell_element(x, 0)
                .unwrap()
                .style()
                .get_property_value("color")
                .unwrap_or_default()
        };

        // 1. Initial draw: symbol "A" + colour rgb(10, 20, 30).
        render_row0(&mut terminal, "A", Color::Rgb(10, 20, 30));
        assert_eq!(cell_text(&terminal, 0), "A");
        assert_eq!(cell_color(&terminal, 0), "rgb(10, 20, 30)");
        assert_eq!(terminal.backend().last_symbols[0], "A");

        // 2. Style-only change (symbol stays "A"): colour updates, symbol stays accurate.
        render_row0(&mut terminal, "A", Color::Rgb(40, 50, 60));
        assert_eq!(cell_text(&terminal, 0), "A");
        assert_eq!(cell_color(&terminal, 0), "rgb(40, 50, 60)");
        assert_eq!(terminal.backend().last_symbols[0], "A");

        // 3. Symbol-only change (colour stays rgb(40, 50, 60)): text updates, style stays intact.
        render_row0(&mut terminal, "B", Color::Rgb(40, 50, 60));
        assert_eq!(cell_text(&terminal, 0), "B");
        assert_eq!(cell_color(&terminal, 0), "rgb(40, 50, 60)");
        assert_eq!(terminal.backend().last_symbols[0], "B");

        // 4. Full-width glyph "你" at col 0 blanks follower col 1 in both DOM and symbol cache.
        render_row0(&mut terminal, "你", Color::Rgb(70, 80, 90));
        assert_eq!(cell_text(&terminal, 0), "你");
        assert_eq!(cell_color(&terminal, 0), "rgb(70, 80, 90)");
        assert_eq!(cell_text(&terminal, 1), "");
        assert_eq!(terminal.backend().last_symbols[0], "你");
        assert_eq!(terminal.backend().last_symbols[1], "");

        // 5. Narrow text "XY" over cols 0..2 restores follower col 1 cleanly.
        render_row0(&mut terminal, "XY", Color::Rgb(70, 80, 90));
        assert_eq!(cell_text(&terminal, 0), "X");
        assert_eq!(cell_text(&terminal, 1), "Y");
        assert_eq!(cell_color(&terminal, 1), "rgb(70, 80, 90)");
        assert_eq!(terminal.backend().last_symbols[0], "X");
        assert_eq!(terminal.backend().last_symbols[1], "Y");

        // 6. A halfwidth kana with its sound mark: ratatui's `CellWidth` counts the mark once
        // more than unicode-width does, and every cell it covers is blanked.
        let kana = "\u{ff76}\u{ff9e}";
        render_row0(&mut terminal, kana, Color::Rgb(70, 80, 90));
        assert_eq!(cell_text(&terminal, 0), kana);
        let covered = covered_followers(&Cell::new(kana));
        assert!(covered >= 1);
        for x in 1..=covered {
            assert_eq!(cell_text(&terminal, x), "");
            assert_eq!(terminal.backend().last_symbols[usize::from(x)], "");
        }
    }

    #[wasm_bindgen_test]
    fn text_nodes_are_reused_and_grid_marks_translate_no_across_updates_and_resize() {
        use ratatui::{
            style::{Color, Style},
            text::{Line, Span},
            widgets::Paragraph,
        };

        let parent = sized_parent("text_node_reuse", 300, 120);
        let mut terminal =
            Terminal::new(DomBackend::new_by_id("text_node_reuse").unwrap()).unwrap();

        let render_row0 = |terminal: &mut Terminal<DomBackend>, text: &str| {
            terminal
                .draw(|frame| {
                    let area = frame.area();
                    let line = Line::from(Span::styled(
                        text.to_owned(),
                        Style::default().fg(Color::Rgb(10, 20, 30)),
                    ));
                    frame.render_widget(Paragraph::new(line), area);
                })
                .unwrap();
        };

        render_row0(&mut terminal, "A");
        let grid = parent.first_element_child().unwrap();
        assert_eq!(grid.get_attribute("translate").as_deref(), Some("no"));

        let tn0 = terminal
            .backend()
            .cell_element(0, 0)
            .unwrap()
            .first_child()
            .expect("col 0 text node");
        let tn1 = terminal
            .backend()
            .cell_element(1, 0)
            .unwrap()
            .first_child()
            .expect("col 1 text node");

        // Symbol update reuses the exact same Text node object.
        render_row0(&mut terminal, "B");
        assert!(tn0.is_same_node(
            terminal
                .backend()
                .cell_element(0, 0)
                .unwrap()
                .first_child()
                .as_ref()
        ));

        // Fullwidth glyph blanks follower col 1 in place without detaching its Text node.
        render_row0(&mut terminal, "你");
        assert_eq!(
            terminal
                .backend()
                .cell_element(1, 0)
                .unwrap()
                .text_content()
                .as_deref(),
            Some("")
        );
        assert!(tn0.is_same_node(
            terminal
                .backend()
                .cell_element(0, 0)
                .unwrap()
                .first_child()
                .as_ref()
        ));
        assert!(tn1.is_same_node(
            terminal
                .backend()
                .cell_element(1, 0)
                .unwrap()
                .first_child()
                .as_ref()
        ));

        // Overwriting with narrow text still reuses the exact same Text nodes.
        render_row0(&mut terminal, "XY");
        assert_eq!(
            terminal
                .backend()
                .cell_element(1, 0)
                .unwrap()
                .text_content()
                .as_deref(),
            Some("Y")
        );
        assert!(tn0.is_same_node(
            terminal
                .backend()
                .cell_element(0, 0)
                .unwrap()
                .first_child()
                .as_ref()
        ));
        assert!(tn1.is_same_node(
            terminal
                .backend()
                .cell_element(1, 0)
                .unwrap()
                .first_child()
                .as_ref()
        ));

        // Size-changing resize rebuilds the grid with translate="no" and fresh reusable Text nodes.
        set_parent_size(&parent, 200, 100);
        fire_resize();
        render_row0(&mut terminal, "P");
        let rebuilt_grid = parent.first_element_child().unwrap();
        assert_eq!(
            rebuilt_grid.get_attribute("translate").as_deref(),
            Some("no")
        );
        let resized_tn0 = terminal
            .backend()
            .cell_element(0, 0)
            .unwrap()
            .first_child()
            .expect("rebuilt col 0 text node");
        assert!(!tn0.is_same_node(Some(&resized_tn0)));

        render_row0(&mut terminal, "Q");
        assert!(resized_tn0.is_same_node(
            terminal
                .backend()
                .cell_element(0, 0)
                .unwrap()
                .first_child()
                .as_ref()
        ));
        assert_eq!(
            terminal
                .backend()
                .cell_element(0, 0)
                .unwrap()
                .text_content()
                .as_deref(),
            Some("Q")
        );
    }
}
