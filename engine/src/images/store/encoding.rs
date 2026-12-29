//! Turning pixels into what the terminal draws for one size in cells: kitty's transmissions
//! and half blocks for pictures, the cut-out of a room picture, the box of a custom emoji.
//! Nothing here remembers anything; what was made is kept in [`super`] and followed on its
//! way to the terminal in [`super::sent`].

#[cfg(target_family = "wasm")]
use crate::images::halfblocks::HalfblockGrid;
use crate::images::{Graphics, Protocol};
use image::DynamicImage;
#[cfg(not(target_family = "wasm"))]
use image::RgbaImage;
#[cfg(not(target_family = "wasm"))]
use image::imageops::FilterType;
#[cfg(not(target_family = "wasm"))]
use ratatui::layout::Size;
#[cfg(not(target_family = "wasm"))]
use ratatui_image::protocol::halfblocks::Halfblocks;
#[cfg(not(target_family = "wasm"))]
use ratatui_image::protocol::kitty::Kitty;
#[cfg(not(target_family = "wasm"))]
use ratatui_image::sliced::SlicedProtocol;
#[cfg(not(target_family = "wasm"))]
use ratatui_image::{FontSize, Resize};

/// Above this many pixels a kitty transmission is compressed (`o=z`), if the terminal
/// supports it. Covers inline photos (typically ~50k-100k px) over SSH while leaving tiny
/// 1-2 cell avatars/emotes uncompressed where zlib overhead is not worth it.
#[cfg(any(not(target_family = "wasm"), test))]
pub(in crate::images) const COMPRESS_ABOVE: u32 = 16 * 1024;

/// What the browser draws for a picture: half-block cells (`▀`/`▄`/` ` with fg/bg RGB
/// colours), cached per picture and cell size.
#[cfg(target_family = "wasm")]
pub enum SlicedProtocol {
    Halfblocks(HalfblockGrid),
}

/// A picture turned into what the terminal draws, for one size in cells.
pub struct Encoded {
    pub size: (u16, u16),
    pub protocol: SlicedProtocol,
    /// The id the terminal knows the picture by (kitty only).
    pub kitty_id: Option<u32>,
    /// The terminal has received it. Until then the picture travels inside the first
    /// cell it is drawn into, and is lost if something else is drawn over that cell.
    pub shown: bool,
    pub(super) bytes: usize,
    /// The frame it was last drawn in. A room picture keeps one for each size it is
    /// drawn at; one drawn in the current frame or the one before stays.
    pub(super) drawn: u64,
}

/// The pixels that `size` cells cover.
#[cfg(not(target_family = "wasm"))]
pub(in crate::images) fn pixels_of_cells(size: (u16, u16), font: (u16, u16)) -> (u32, u32) {
    let pixels = |cells: u16, cell: u16| u32::from(cells) * u32::from(cell);
    (pixels(size.0, font.0), pixels(size.1, font.1))
}

/// `picture` scaled to fit into `pixels`, and padded with transparency to be exactly as
/// large.
#[cfg(not(target_family = "wasm"))]
pub(in crate::images) fn fit_to_pixels(picture: &DynamicImage, pixels: (u32, u32)) -> DynamicImage {
    let side = |pixels: u32| u16::try_from(pixels).unwrap_or(u16::MAX);
    Resize::Fit(Some(FilterType::Triangle)).resize(
        picture,
        FontSize::new(1, 1),
        Size::new(side(pixels.0), side(pixels.1)),
        None,
    )
}

/// What kitty's protocol sends for a picture that has the shape of its cells (see
/// [`fit_to_pixels`]): their pixels, or fewer, for the terminal to scale up.
#[cfg(not(target_family = "wasm"))]
pub(in crate::images) fn encode_fitted(
    fitted: DynamicImage,
    size: (u16, u16),
    kitty_id: u32,
    compress: bool,
) -> Option<Encoded> {
    let compress = compress && fitted.width() * fitted.height() > COMPRESS_ABOVE;
    let bytes = fitted.as_bytes().len() / 3 * 4;
    let cells = Size::new(size.0, size.1);
    let kitty = Kitty::new(fitted, cells, kitty_id, false, compress, false).ok()?;
    Some(Encoded {
        size,
        protocol: SlicedProtocol::Kitty(kitty),
        kitty_id: Some(kitty_id),
        shown: false,
        bytes,
        drawn: 0,
    })
}

/// Turns pixels into what the terminal draws. `None` if pictures are off or the
/// encoding failed.
#[cfg(not(target_family = "wasm"))]
pub(super) fn encode(
    pixels: &DynamicImage,
    size: (u16, u16),
    graphics: Graphics,
    kitty_id: u32,
) -> Option<Encoded> {
    match graphics.protocol? {
        Protocol::Kitty { compress, .. } => {
            let fitted = fit_to_pixels(pixels, pixels_of_cells(size, graphics.font));
            encode_fitted(fitted, size, kitty_id, compress)
        }
        Protocol::Halfblocks => {
            let halfblocks = Halfblocks::new(pixels.clone(), Size::new(size.0, size.1)).ok()?;
            Some(Encoded {
                size,
                protocol: SlicedProtocol::Halfblocks(halfblocks),
                kitty_id: None,
                // Half blocks are plain cells; there is nothing to transmit.
                shown: true,
                bytes: usize::from(size.0) * usize::from(size.1) * 16,
                drawn: 0,
            })
        }
    }
}

/// A room picture for `cells`, whichever size it is drawn at: cut to the shape of
/// those cells around its middle, so that it fills them without being squeezed.
/// `None` if pictures are not sent to the terminal, or for no cells at all.
#[cfg(not(target_family = "wasm"))]
pub(super) fn encode_avatar(
    pixels: &DynamicImage,
    graphics: Graphics,
    kitty_id: u32,
    cells: (u16, u16),
) -> Option<Encoded> {
    let Some(Protocol::Kitty { .. }) = graphics.protocol else {
        return None;
    };
    let (cols, rows) = cells;
    if cols == 0 || rows == 0 {
        return None;
    }
    let width = u32::from(cols) * u32::from(graphics.font.0.max(1));
    let height = u32::from(rows) * u32::from(graphics.font.1.max(1));
    let (crop_width, crop_height) = cover_crop((pixels.width(), pixels.height()), (width, height));
    let fitted = pixels
        .crop_imm(
            (pixels.width() - crop_width) / 2,
            (pixels.height() - crop_height) / 2,
            crop_width,
            crop_height,
        )
        .resize_exact(width, height, FilterType::Triangle);
    let bytes = fitted.as_bytes().len() / 3 * 4;
    let kitty = Kitty::new(fitted, Size::new(cols, rows), kitty_id, false, false, false).ok()?;
    Some(Encoded {
        size: cells,
        protocol: SlicedProtocol::Kitty(kitty),
        kitty_id: Some(kitty_id),
        shown: false,
        bytes,
        drawn: 0,
    })
}

/// The largest part of a picture of `source` pixels that has the shape of `target`.
#[cfg(any(not(target_family = "wasm"), test))]
fn cover_crop(source: (u32, u32), target: (u32, u32)) -> (u32, u32) {
    let (width, height) = (u64::from(source.0.max(1)), u64::from(source.1.max(1)));
    let (target_width, target_height) = (u64::from(target.0.max(1)), u64::from(target.1.max(1)));
    if width * target_height > height * target_width {
        // Too wide: full height, part of the width.
        (
            ((height * target_width / target_height).max(1)) as u32,
            height as u32,
        )
    } else {
        (
            width as u32,
            ((width * target_height / target_width).max(1)) as u32,
        )
    }
}

/// A custom emoji for its cells: scaled to fit them, proportions kept, in the middle of
/// a transparent box of exactly their size. Nothing is cut off: a wide emoji is still
/// the whole emoji.
#[cfg(not(target_family = "wasm"))]
pub(super) fn encode_emote(
    pixels: &DynamicImage,
    graphics: Graphics,
    kitty_id: u32,
    cells: (u16, u16),
) -> Option<Encoded> {
    let Some(Protocol::Kitty { .. }) = graphics.protocol else {
        return None;
    };
    let (cols, rows) = cells;
    let width = u32::from(cols.max(1)) * u32::from(graphics.font.0.max(1));
    let height = u32::from(rows.max(1)) * u32::from(graphics.font.1.max(1));
    let scaled = pixels
        .resize(width, height, FilterType::Triangle)
        .into_rgba8();
    let mut canvas = RgbaImage::new(width, height);
    image::imageops::overlay(
        &mut canvas,
        &scaled,
        i64::from(width.saturating_sub(scaled.width()) / 2),
        i64::from(height.saturating_sub(scaled.height()) / 2),
    );
    let fitted = DynamicImage::ImageRgba8(canvas);
    let bytes = fitted.as_bytes().len();
    let kitty = Kitty::new(fitted, Size::new(cols, rows), kitty_id, false, false, false).ok()?;
    Some(Encoded {
        size: cells,
        protocol: SlicedProtocol::Kitty(kitty),
        kitty_id: Some(kitty_id),
        shown: false,
        bytes,
        drawn: 0,
    })
}

/// Turns pixels into cached half-block cells in the browser. Terminal-only graphics
/// protocols (kitty) are never used there.
#[cfg(target_family = "wasm")]
pub(super) fn encode(
    pixels: &DynamicImage,
    size: (u16, u16),
    graphics: Graphics,
    _kitty_id: u32,
) -> Option<Encoded> {
    match graphics.protocol? {
        Protocol::Halfblocks => {
            let grid = HalfblockGrid::encode(pixels, size)?;
            let bytes = grid.bytes();
            Some(Encoded {
                size,
                protocol: SlicedProtocol::Halfblocks(grid),
                kitty_id: None,
                // Half blocks are plain cells; there is nothing to transmit.
                shown: true,
                bytes,
                drawn: 0,
            })
        }
        Protocol::Kitty { .. } => None,
    }
}

#[cfg(target_family = "wasm")]
pub(super) fn encode_avatar(
    _pixels: &DynamicImage,
    _graphics: Graphics,
    _kitty_id: u32,
    _cells: (u16, u16),
) -> Option<Encoded> {
    None
}

#[cfg(target_family = "wasm")]
pub(super) fn encode_emote(
    _pixels: &DynamicImage,
    _graphics: Graphics,
    _kitty_id: u32,
    _cells: (u16, u16),
) -> Option<Encoded> {
    None
}

#[cfg(test)]
mod tests;
