//! The demo's pictures, made in code. The still one is a palette. Those that move show a ball
//! that goes round: one plays, one is so large that it plays at a lower resolution, and one has more
//! frames than a picture may have, to show what that looks like.

use image::{DynamicImage, Rgba, RgbaImage};

use crate::model::{DEMO_ANIMATION, DEMO_LARGE_ANIMATION, DEMO_LONG_ANIMATION};

/// The picture of the demo data: a palette, warm to cool, light at the top.
pub fn demo_picture(width: u32, height: u32) -> DynamicImage {
    let (width, height) = (width.max(1), height.max(1));
    let image = RgbaImage::from_fn(width, height, |x, y| {
        let across = x as f32 / width as f32;
        let down = y as f32 / height as f32;
        // Eight hard-edged swatches, shaded smoothly from top to bottom.
        let swatch = (across * 8.0).floor() / 8.0;
        let hue = 20.0 + swatch * 230.0;
        let lightness = 0.78 - down * 0.5;
        let [r, g, b] = hsl(hue, 0.62, lightness);
        Rgba([r, g, b, 255])
    });
    DynamicImage::ImageRgba8(image)
}

fn hsl(hue: f32, saturation: f32, lightness: f32) -> [u8; 3] {
    let chroma = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let sector = (hue.rem_euclid(360.0)) / 60.0;
    let x = chroma * (1.0 - (sector % 2.0 - 1.0).abs());
    let (r, g, b) = match sector as u32 {
        0 => (chroma, x, 0.0),
        1 => (x, chroma, 0.0),
        2 => (0.0, chroma, x),
        3 => (0.0, x, chroma),
        4 => (x, 0.0, chroma),
        _ => (chroma, 0.0, x),
    };
    let lift = lightness - chroma / 2.0;
    [r, g, b].map(|value| ((value + lift).clamp(0.0, 1.0) * 255.0).round() as u8)
}

/// Frames of a round: a little over a second.
#[cfg(not(target_family = "wasm"))]
const ROUND: u16 = 24;

/// One of the pictures.
#[derive(Clone, Copy)]
struct Scene {
    pixels: (u32, u32),
    #[cfg(not(target_family = "wasm"))]
    frames: u16,
    /// Has marks along its lower edge, two pixels wide: they blur at a lower resolution.
    ruler: bool,
}

impl Scene {
    fn of(key: &str) -> Option<Self> {
        let small = Self {
            pixels: (240, 160),
            #[cfg(not(target_family = "wasm"))]
            frames: ROUND,
            ruler: false,
        };
        match key {
            DEMO_ANIMATION => Some(small),
            // With all usual fonts more than 32 MiB, and less than four times that.
            DEMO_LARGE_ANIMATION => Some(Self {
                pixels: (320, 240),
                #[cfg(not(target_family = "wasm"))]
                frames: 280,
                ruler: true,
            }),
            // One frame more than a picture may have.
            DEMO_LONG_ANIMATION => Some(Self {
                #[cfg(not(target_family = "wasm"))]
                frames: 301,
                ..small
            }),
            _ => None,
        }
    }
}

/// The size of a picture that moves, as its message says.
pub fn demo_animation_pixels(key: &str) -> Option<(u32, u32)> {
    Scene::of(key).map(|scene| scene.pixels)
}

/// How many frames it has.
#[cfg(test)]
pub fn demo_animation_frames(key: &str) -> Option<u16> {
    Scene::of(key).map(|scene| scene.frames)
}

/// Night, its lighter lower half, the track, the ball, its light.
const COLOURS: [[u8; 3]; 5] = [
    [32, 34, 52],
    [44, 48, 74],
    [92, 98, 140],
    [240, 150, 60],
    [255, 224, 170],
];

/// The still picture of a demo message: `size` for the one that never moves.
pub fn demo_still(key: &str, size: (u32, u32)) -> DynamicImage {
    let Some(scene) = Scene::of(key) else {
        return demo_picture(size.0, size.1);
    };
    let (width, height) = scene.pixels;
    let frame = ball(scene, 0.0);
    let mut colours = frame.iter().map(|number| {
        let [red, green, blue] = COLOURS
            .get(usize::from(*number))
            .copied()
            .unwrap_or_default();
        Rgba([red, green, blue, 255])
    });
    DynamicImage::ImageRgba8(RgbaImage::from_fn(width, height, |_, _| {
        colours.next().unwrap_or(Rgba([0, 0, 0, 255]))
    }))
}

/// The file of a demo message that moves.
#[cfg(not(target_family = "wasm"))]
pub fn demo_animation(key: &str) -> Vec<u8> {
    let mut file = Vec::new();
    if let Some(scene) = Scene::of(key) {
        // Written into memory, from sizes that fit: it does not fail. An empty file would
        // be one that cannot be read.
        let _ = write(&mut file, scene);
    }
    file
}

/// The file of the browser demo's moving picture: a tiny zero-dep 2-frame looping GIF89a.
#[cfg(target_family = "wasm")]
pub fn demo_animation(key: &str) -> Vec<u8> {
    if key == DEMO_ANIMATION {
        encode_orbit_gif_2frame()
    } else {
        Vec::new()
    }
}

/// Pure-Rust zero-dependency 2-frame looping GIF89a (`NETSCAPE2.0`, 240×160 matching
/// [`demo_animation_pixels`], 500 ms per frame) for the browser demo's `orbit.gif`.
#[cfg(any(target_family = "wasm", test))]
pub(crate) fn encode_orbit_gif_2frame() -> Vec<u8> {
    const W: usize = 240;
    const H: usize = 160;
    const DELAY_CS: u16 = 50; // 500 ms
    let scene = Scene {
        pixels: (W as u32, H as u32),
        #[cfg(not(target_family = "wasm"))]
        frames: 2,
        ruler: false,
    };
    let mut out = Vec::with_capacity(8192);
    out.extend_from_slice(b"GIF89a");
    out.extend_from_slice(&(W as u16).to_le_bytes());
    out.extend_from_slice(&(H as u16).to_le_bytes());
    // GCT flag (1), color resolution 8-bit (111), sort (0), GCT size 8 entries (010).
    out.extend_from_slice(&[0xF2, 0x00, 0x00]);
    for [r, g, b] in COLOURS {
        out.extend_from_slice(&[r, g, b]);
    }
    // Pad 5-color palette to 8 GCT entries.
    out.extend_from_slice(&[0; (8 - COLOURS.len()) * 3]);
    // NETSCAPE2.0 infinite loop application extension.
    out.extend_from_slice(&[
        0x21, 0xFF, 0x0B, b'N', b'E', b'T', b'S', b'C', b'A', b'P', b'E', b'2', b'.', b'0', 0x03,
        0x01, 0x00, 0x00, 0x00,
    ]);
    for way in [0.0f32, 0.5f32] {
        let pixels = ball(scene, way);
        // Graphic Control Extension: disposal=1 (keep), delay=50 cs (500 ms).
        out.extend_from_slice(&[0x21, 0xF9, 0x04, 0x04]);
        out.extend_from_slice(&DELAY_CS.to_le_bytes());
        out.extend_from_slice(&[0x00, 0x00]);
        // Image Descriptor: full 240×160 frame.
        out.push(0x2C);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(W as u16).to_le_bytes());
        out.extend_from_slice(&(H as u16).to_le_bytes());
        out.push(0x00);
        // LZW min code size = 3 (literals 0..7, clear=8, eoi=9, initial width=4 bits).
        out.push(0x03);
        let packed = gif_lzw_compress(&pixels);
        for chunk in packed.chunks(255) {
            out.push(chunk.len() as u8);
            out.extend_from_slice(chunk);
        }
        out.push(0x00); // end of image data sub-blocks
    }
    out.push(0x3B); // GIF trailer
    out
}

/// Minimal pure-Rust 12-bit GIF LZW encoder for `min_code_size = 3`.
#[cfg(any(target_family = "wasm", test))]
fn gif_lzw_compress(pixels: &[u8]) -> Vec<u8> {
    const CLEAR: u16 = 8;
    const EOI: u16 = 9;
    const FIRST_CODE: u16 = 10;
    const MAX_CODE: u16 = 4096;

    let mut out = Vec::with_capacity(pixels.len() / 4);
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    let mut emit = |code: u16, width: u32| {
        acc |= u32::from(code) << bits;
        bits += width;
        while bits >= 8 {
            out.push(acc as u8);
            acc >>= 8;
            bits -= 8;
        }
    };

    let mut code_size: u32 = 4;
    let mut next_code: u16 = FIRST_CODE;
    let mut dict: std::collections::HashMap<(u16, u8), u16> = std::collections::HashMap::new();
    emit(CLEAR, code_size);
    if let Some((&first, rest)) = pixels.split_first() {
        let mut prefix = u16::from(first.min(7));
        for &raw in rest {
            let b = raw.min(7);
            if let Some(&code) = dict.get(&(prefix, b)) {
                prefix = code;
            } else {
                emit(prefix, code_size);
                if next_code < MAX_CODE {
                    dict.insert((prefix, b), next_code);
                    if next_code == (1u16 << code_size) && code_size < 12 {
                        code_size += 1;
                    }
                    next_code += 1;
                } else {
                    emit(CLEAR, code_size);
                    dict.clear();
                    code_size = 4;
                    next_code = FIRST_CODE;
                }
                prefix = u16::from(b);
            }
        }
        emit(prefix, code_size);
    }
    emit(EOI, code_size);
    if bits > 0 {
        out.push(acc as u8);
    }
    out
}

#[cfg(not(target_family = "wasm"))]
fn write(file: &mut Vec<u8>, scene: Scene) -> Result<(), gif::EncodingError> {
    let (width, height) = (scene.pixels.0 as u16, scene.pixels.1 as u16);
    let mut encoder = gif::Encoder::new(file, width, height, &COLOURS.concat())?;
    encoder.set_repeat(gif::Repeat::Infinite)?;
    for frame in 0..scene.frames {
        let way = f32::from(frame % ROUND) / f32::from(ROUND);
        encoder.write_frame(&gif::Frame {
            width,
            height,
            // Twenty frames a second.
            delay: 5,
            buffer: ball(scene, way).into(),
            ..gif::Frame::default()
        })?;
    }
    Ok(())
}

/// The picture as numbers of [`COLOURS`], with the ball `way` round (0 to 1).
fn ball(scene: Scene, way: f32) -> Vec<u8> {
    let (width, height) = scene.pixels;
    let middle = (width as f32 / 2.0, height as f32 / 2.0);
    let track = (width as f32 * 0.38, height as f32 * 0.34);
    let angle = way * std::f32::consts::TAU;
    let at = (
        middle.0 + track.0 * angle.cos(),
        middle.1 + track.1 * angle.sin(),
    );
    (0..height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .map(|(x, y)| {
            if scene.ruler && y + 16 >= height && x % 8 < 2 {
                return 4;
            }
            let (x, y) = (x as f32 + 0.5, y as f32 + 0.5);
            let from_ball = (x - at.0).hypot(y - at.1);
            let from_light = (x - at.0 + 4.0).hypot(y - at.1 + 4.0);
            let on_track = ((x - middle.0) / track.0).hypot((y - middle.1) / track.1);
            if from_light < 4.0 {
                4
            } else if from_ball < 14.0 {
                3
            } else if (on_track - 1.0).abs() < 0.02 {
                2
            } else {
                u8::from(y > middle.1)
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::AnimationDecoder;
    use image::codecs::gif::GifDecoder;
    use std::io::Cursor;

    #[test]
    fn demo_picture_has_colour() {
        let picture = demo_picture(80, 40).into_rgba8();
        let left = picture.get_pixel(2, 2);
        let right = picture.get_pixel(77, 2);
        let bottom = picture.get_pixel(2, 38);
        assert_ne!(left, right);
        assert_ne!(left, bottom);
        // Warm on the left, cool on the right.
        assert!(left[0] > left[2]);
        assert!(right[2] > right[0]);
    }

    #[test]
    fn wasm_demo_orbit_gif_is_valid_looping_two_frame_gif() {
        let bytes = encode_orbit_gif_2frame();
        assert!(crate::images::animation::may_move(&bytes));
        assert!(
            bytes.windows(11).any(|w| w == b"NETSCAPE2.0"),
            "missing NETSCAPE2.0 loop extension"
        );
        let hdr = crate::images::check_browser_bitmap_header(&bytes).expect("valid GIF header");
        assert_eq!(hdr.mime, "image/gif");
        assert_eq!(hdr.dimensions, (240, 160));
        let decoder = GifDecoder::new(Cursor::new(&bytes)).expect("GifDecoder parses");
        let frames: Vec<_> = decoder
            .into_frames()
            .collect_frames()
            .expect("all frames decode");
        assert_eq!(frames.len(), 2);
        let d0 = std::time::Duration::from(frames[0].delay());
        let d1 = std::time::Duration::from(frames[1].delay());
        assert_eq!(d0, std::time::Duration::from_millis(500));
        assert_eq!(d1, std::time::Duration::from_millis(500));
        assert_ne!(
            frames[0].buffer().as_raw(),
            frames[1].buffer().as_raw(),
            "frames must differ so animation visibly moves"
        );
    }
}
