//! The demo's pictures that move, made in code: a ball that goes round. One plays, one is
//! so large that it plays at a lower resolution, and one has more frames than a picture may
//! have, to show what that looks like.

use image::{DynamicImage, Rgba, RgbaImage};

use super::demo_picture;
use crate::model::{DEMO_ANIMATION, DEMO_LARGE_ANIMATION, DEMO_LONG_ANIMATION};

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

/// Pure-Rust zero-dependency 2-frame looping GIF89a (`NETSCAPE2.0`, 60×40 exact 3:2 ratio,
/// 500 ms per frame) for the browser demo's `orbit.gif`. Uses 4-bit LZW codes with a Clear
/// code every 5 pixels so the decoder never widens beyond 4 bits.
#[cfg(any(target_family = "wasm", test))]
pub(crate) fn encode_orbit_gif_2frame() -> Vec<u8> {
    const W: usize = 60;
    const H: usize = 40;
    const SCALE: usize = 4;
    const DELAY_CS: u16 = 50; // 500 ms
    let scene = Scene {
        pixels: ((W * SCALE) as u32, (H * SCALE) as u32),
        #[cfg(not(target_family = "wasm"))]
        frames: 2,
        ruler: false,
    };
    let mut out = Vec::with_capacity(4096);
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
        let full = ball(scene, way);
        let mut pixels = Vec::with_capacity(W * H);
        for y in 0..H {
            for x in 0..W {
                let idx = (y * SCALE) * (W * SCALE) + (x * SCALE);
                pixels.push(full.get(idx).copied().unwrap_or(0).min(4));
            }
        }
        // Graphic Control Extension: disposal=1 (keep), delay=50 cs (500 ms).
        out.extend_from_slice(&[0x21, 0xF9, 0x04, 0x04]);
        out.extend_from_slice(&DELAY_CS.to_le_bytes());
        out.extend_from_slice(&[0x00, 0x00]);
        // Image Descriptor: full 60×40 frame.
        out.push(0x2C);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(W as u16).to_le_bytes());
        out.extend_from_slice(&(H as u16).to_le_bytes());
        out.push(0x00);
        // LZW min code size = 3 (literals 0..7, clear=8, eoi=9, width=4 bits).
        out.push(0x03);
        let mut packed = Vec::with_capacity(W * H * 3 / 4);
        let mut acc: u32 = 0;
        let mut bits: u32 = 0;
        let mut push_code = |code: u8| {
            acc |= u32::from(code) << bits;
            bits += 4;
            while bits >= 8 {
                packed.push(acc as u8);
                acc >>= 8;
                bits -= 8;
            }
        };
        push_code(8); // initial Clear
        for (i, &px) in pixels.iter().enumerate() {
            if i > 0 && i % 5 == 0 {
                push_code(8); // Clear before code width can grow past 4 bits
            }
            push_code(px);
        }
        push_code(9); // EOI
        if bits > 0 {
            packed.push(acc as u8);
        }
        for chunk in packed.chunks(255) {
            out.push(chunk.len() as u8);
            out.extend_from_slice(chunk);
        }
        out.push(0x00); // end of image data sub-blocks
    }
    out.push(0x3B); // GIF trailer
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
    fn wasm_demo_orbit_gif_is_valid_looping_two_frame_gif() {
        let bytes = encode_orbit_gif_2frame();
        assert!(crate::images::animation::may_move(&bytes));
        assert!(
            bytes.windows(11).any(|w| w == b"NETSCAPE2.0"),
            "missing NETSCAPE2.0 loop extension"
        );
        let hdr = crate::images::check_browser_bitmap_header(&bytes).expect("valid GIF header");
        assert_eq!(hdr.mime, "image/gif");
        assert_eq!(hdr.dimensions, (60, 40));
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
