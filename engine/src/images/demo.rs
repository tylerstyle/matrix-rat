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
