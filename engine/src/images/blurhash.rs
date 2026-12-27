//! BlurHash: a picture's average colour and its few broadest waves of colour, in some
//! thirty characters. Its sender puts them into the event (`xyz.amorgan.blurhash`,
//! MSC2448), so a blurred preview can stand where the picture will be before anything of
//! it was fetched. Decoder and encoder after `Algorithm.md` of
//! <https://github.com/woltapp/blurhash>.
//!
//! The string comes from other people: [`BlurHash::parse`] takes only what is one,
//! exactly, and so at most [`MAX_LEN`] characters. It is content (it tells what the
//! picture looks like): it is never in the log or in `Debug`.

use std::collections::VecDeque;
use std::f32::consts::PI;

use image::{DynamicImage, Rgba, RgbaImage};

use super::halfblocks::HalfblockGrid;

/// The digits 0 to 82.
const DIGITS: &[u8; 83] =
    b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz#$%*+,-.:;=?@[]^_{|}~";
/// Waves across, or down, at most (the flat colour counted as the first).
const MAX_WAVES: usize = 9;
/// The longest there is: 9 by 9 waves.
pub const MAX_LEN: usize = 4 + 2 * MAX_WAVES * MAX_WAVES;
/// A preview is decoded to at most this many pixels each way: nine waves need no more.
const MAX_SIDE: u32 = 32;
/// A picture is made at most this large before its hash is made: its broadest waves are
/// all still there.
const SAMPLE_SIDE: u32 = 64;
/// Previews kept ready to draw, those drawn last: more than a screen usually shows.
const PREVIEWS: usize = 64;

/// A valid BlurHash, as its sender (or [`BlurHash::of`]) wrote it.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct BlurHash(Box<str>);

/// Hand-written: it tells what the picture looks like.
impl std::fmt::Debug for BlurHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BlurHash")
    }
}

/// The value of a character, if it is a digit.
fn digit(character: u8) -> Option<u32> {
    let at = DIGITS.iter().position(|digit| *digit == character)?;
    u32::try_from(at).ok()
}

/// Waves across and down, as the first digit says.
fn waves_of(size: u32) -> (usize, usize) {
    ((size % 9 + 1) as usize, (size / 9 + 1) as usize)
}

impl BlurHash {
    /// `text` if it is a BlurHash: only its 83 characters, one to nine waves each way,
    /// and exactly as long as its first character says. `None` for anything else.
    pub fn parse(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        if bytes.len() > MAX_LEN {
            return None;
        }
        let (across, down) = waves_of(digit(*bytes.first()?)?);
        let whole = down <= MAX_WAVES
            && bytes.len() == 4 + 2 * across * down
            && bytes.iter().all(|byte| digit(*byte).is_some());
        whole.then(|| Self(text.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The preview at `width` by `height` pixels, within 1 and [`MAX_SIDE`] each way.
    /// Never fails: a number no encoder writes (a red over 255) counts as the largest
    /// there is, and a colour out of range is cut to it.
    pub fn decode(&self, width: u32, height: u32) -> RgbaImage {
        let (width, height) = (width.clamp(1, MAX_SIDE), height.clamp(1, MAX_SIDE));
        let mut digits = self.0.bytes().map(|byte| digit(byte).unwrap_or_default());
        let mut number = |length: usize| {
            digits
                .by_ref()
                .take(length)
                .fold(0, |number, digit| number * 83 + digit)
        };
        let (across, down) = waves_of(number(1));
        let largest = (number(1) + 1) as f32 / 166.0;
        let average = number(4);
        // The flat colour, then the waves, those across counted first.
        let mut waves = Vec::with_capacity(across * down);
        waves.push(
            [average >> 16, (average >> 8) & 255, average & 255]
                .map(|value| to_linear(value.min(255) as u8)),
        );
        for _ in 1..across * down {
            let value = number(2);
            waves.push(
                [value / (19 * 19), value / 19 % 19, value % 19].map(|value| {
                    let value = (value.min(18) as f32 - 9.0) / 9.0;
                    value * value.abs() * largest
                }),
            );
        }
        let (columns, rows) = (cosines(across, width), cosines(down, height));
        let mut image = RgbaImage::new(width, height);
        for (pixels, row) in image.rows_mut().zip(&rows) {
            // The waves across as they are in this row: those down are summed up once.
            let mut line = [[0.0; 3]; MAX_WAVES];
            for (waves, cosine) in waves.chunks_exact(across).zip(row) {
                for (sum, wave) in line.iter_mut().zip(waves) {
                    add(sum, wave, *cosine);
                }
            }
            for (pixel, column) in pixels.zip(&columns) {
                let mut colour = [0.0; 3];
                for (wave, cosine) in line.iter().zip(column) {
                    add(&mut colour, wave, *cosine);
                }
                let [r, g, b] = colour.map(to_srgb);
                *pixel = Rgba([r, g, b, 255]);
            }
        }
        image
    }

    /// The BlurHash of `image`, for a picture of our own: 4 by 3 waves, or 3 by 4 for one
    /// that is higher than wide. There is no transparency in a BlurHash: what shows
    /// through counts as black, as a browser's canvas gives it. `None` for a picture
    /// without pixels.
    pub fn of(image: &DynamicImage) -> Option<Self> {
        if image.width() == 0 || image.height() == 0 {
            return None;
        }
        let small = if image.width() > SAMPLE_SIDE || image.height() > SAMPLE_SIDE {
            image.thumbnail(SAMPLE_SIDE, SAMPLE_SIDE).into_rgba8()
        } else {
            image.to_rgba8()
        };
        let (width, height) = small.dimensions();
        let (across, down) = if image.width() >= image.height() {
            (4, 3)
        } else {
            (3, 4)
        };
        let (columns, rows) = (cosines(across, width), cosines(down, height));
        let mut waves = vec![[0.0; 3]; across * down];
        for (pixels, row) in small.rows().zip(&rows) {
            // The waves across of this row alone, then their part in each wave down.
            let mut line = [[0.0; 3]; MAX_WAVES];
            for (pixel, column) in pixels.zip(&columns) {
                let [r, g, b, alpha] = pixel.0;
                let alpha = f32::from(alpha) / 255.0;
                let colour = [r, g, b].map(|value| to_linear(value) * alpha);
                for (sum, cosine) in line.iter_mut().zip(column) {
                    add(sum, &colour, *cosine);
                }
            }
            for (waves, cosine) in waves.chunks_exact_mut(across).zip(row) {
                for (wave, sum) in waves.iter_mut().zip(&line) {
                    add(wave, sum, *cosine);
                }
            }
        }
        let pixels = (width * height) as f32;
        let mut waves = waves.into_iter();
        let average = waves.next()?.map(|value| value / pixels);
        let waves: Vec<[f32; 3]> = waves
            .map(|wave| wave.map(|value| value * 2.0 / pixels))
            .collect();
        let largest = waves
            .iter()
            .flatten()
            .fold(0.0_f32, |largest, value| largest.max(value.abs()));
        let largest = (largest * 166.0 - 0.5).floor().clamp(0.0, 82.0) as u32;

        let mut text = String::with_capacity(4 + 2 * across * down);
        write(&mut text, (across - 1 + (down - 1) * 9) as u32, 1);
        write(&mut text, largest, 1);
        write(
            &mut text,
            joined(average.map(to_srgb).map(u32::from), 256),
            4,
        );
        let scale = (largest + 1) as f32 / 166.0;
        for wave in waves {
            let steps = wave.map(|value| {
                let value = value / scale;
                let root = value.abs().sqrt().copysign(value);
                (root * 9.0 + 9.5).floor().clamp(0.0, 18.0) as u32
            });
            write(&mut text, joined(steps, 19), 2);
        }
        Self::parse(&text)
    }

    /// [`BlurHash::of`] for `rgba`, four bytes a pixel, `width` pixels to a row (what a
    /// browser's canvas gives); `None` where that does not add up.
    pub fn of_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Option<Self> {
        let image = RgbaImage::from_raw(width, height, rgba)?;
        Self::of(&DynamicImage::ImageRgba8(image))
    }
}

/// Adds `colour`, `share` of it, to `sum`.
fn add(sum: &mut [f32; 3], colour: &[f32; 3], share: f32) {
    for (sum, value) in sum.iter_mut().zip(colour) {
        *sum += value * share;
    }
}

/// How much each of `count` waves says at each of `pixels` places.
fn cosines(count: usize, pixels: u32) -> Vec<Vec<f32>> {
    (0..pixels)
        .map(|at| {
            let at = at as f32 / pixels as f32;
            (0..count)
                .map(|wave| (PI * wave as f32 * at).cos())
                .collect()
        })
        .collect()
}

/// Three numbers below `base` as one.
fn joined([first, second, third]: [u32; 3], base: u32) -> u32 {
    (first * base + second) * base + third
}

/// Appends `number` as `length` digits, the largest first.
fn write(text: &mut String, number: u32, length: u32) {
    for place in (0..length).rev() {
        let digit = number / 83_u32.pow(place) % 83;
        if let Some(character) = DIGITS.get(digit as usize) {
            text.push(char::from(*character));
        }
    }
}

/// A stored colour value (sRGB) as the amount of light, 0 to 1.
fn to_linear(value: u8) -> f32 {
    let value = f32::from(value) / 255.0;
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

/// An amount of light as a stored colour value; one out of range as the nearest in it.
fn to_srgb(value: f32) -> u8 {
    let value = value.clamp(0.0, 1.0);
    let value = if value <= 0.003_130_8 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    };
    (value * 255.0 + 0.5) as u8
}

/// The previews drawn last, as the cells they are drawn in: a picture that is waited for
/// is drawn again with every turn of its loading indicator.
#[derive(Default)]
pub struct Previews(VecDeque<Preview>);

struct Preview {
    hash: BlurHash,
    /// In cells.
    size: (u16, u16),
    grid: HalfblockGrid,
}

impl Previews {
    /// The preview `hash` stands for, `size` cells large; decoded no larger than those
    /// cells show. `None` for no cells.
    pub fn get(&mut self, hash: &BlurHash, size: (u16, u16)) -> Option<&HalfblockGrid> {
        let known = self
            .0
            .iter()
            .position(|preview| preview.size == size && preview.hash == *hash)
            .and_then(|at| self.0.remove(at));
        let preview = match known {
            Some(preview) => preview,
            None => {
                let pixels = hash.decode(u32::from(size.0), u32::from(size.1) * 2);
                Preview {
                    hash: hash.clone(),
                    size,
                    grid: HalfblockGrid::encode(&DynamicImage::ImageRgba8(pixels), size)?,
                }
            }
        };
        if self.0.len() >= PREVIEWS {
            self.0.pop_front();
        }
        self.0.push_back(preview);
        self.0.back().map(|preview| &preview.grid)
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.0.len()
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
impl crate::app::fresh::Holds for Previews {
    fn count(&self) -> usize {
        self.0.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The example of `Algorithm.md` (woltapp/blurhash, commit 712a47f).
    const EXAMPLE: &str = "LlMF%n00%#MwS|WCWEM{R*bbWBbH";
    /// What the decoder's tests there decode (`Kotlin/lib/src/androidTest/java/com/wolt/
    /// blurhashkt/BlurHashDecoderTest.kt`, same commit).
    const KOTLIN: &str = "LEHV6nWB2yk8pyo0adR*.7kCMdnj";

    fn hash(text: &str) -> BlurHash {
        BlurHash::parse(text).unwrap_or_else(|| panic!("{text} is a BlurHash"))
    }

    /// `text` with `rest` after it until it is as long as its first character says.
    fn filled(text: &str, rest: char) -> String {
        let (across, down) = waves_of(digit(text.as_bytes()[0]).unwrap());
        let missing = 4 + 2 * across * down - text.len();
        text.chars()
            .chain(std::iter::repeat_n(rest, missing))
            .collect()
    }

    /// Every channel of every pixel within one of what is expected: cosines and powers
    /// differ in their last digits between platforms.
    #[track_caller]
    fn assert_pixels(image: &RgbaImage, expected: &[[u8; 3]]) {
        assert_eq!(image.pixels().len(), expected.len());
        for (n, (pixel, expected)) in image.pixels().zip(expected).enumerate() {
            let [r, g, b, alpha] = pixel.0;
            assert_eq!(alpha, 255);
            assert!(
                [r, g, b]
                    .iter()
                    .zip(expected)
                    .all(|(is, wanted)| is.abs_diff(*wanted) <= 1),
                "pixel {n}: {:?}, not {expected:?}",
                [r, g, b]
            );
        }
    }

    /// The repository has example strings but no expected pixels. These were worked out
    /// with its own decoder (`TypeScript/src/decode.ts`, `base83.ts` and `utils.ts` of
    /// commit 712a47f), copied line by line into Python, whose numbers are JavaScript's.
    #[test]
    fn the_strings_of_the_reference_decode_to_its_pixels() {
        assert_pixels(
            &hash(EXAMPLE).decode(4, 3),
            &[
                [91, 67, 0],
                [157, 134, 116],
                [171, 122, 80],
                [204, 178, 151],
                [135, 88, 0],
                [167, 128, 113],
                [178, 115, 80],
                [215, 183, 162],
                [162, 109, 59],
                [167, 109, 98],
                [181, 99, 80],
                [224, 183, 169],
            ],
        );
        assert_pixels(
            &hash(KOTLIN).decode(4, 3),
            &[
                [135, 164, 177],
                [161, 173, 177],
                [181, 180, 171],
                [160, 172, 174],
                [124, 154, 169],
                [148, 148, 154],
                [164, 145, 134],
                [146, 152, 155],
                [124, 144, 154],
                [144, 134, 132],
                [163, 130, 104],
                [148, 140, 134],
            ],
        );
        // The size that test asks for: its corners, and a pixel of the middle.
        let image = hash(KOTLIN).decode(20, 12);
        assert_eq!(image.dimensions(), (20, 12));
        let some = RgbaImage::from_fn(5, 1, |n, _| {
            let (x, y) = [(0, 0), (19, 0), (0, 11), (19, 11), (10, 6)][n as usize];
            *image.get_pixel(x, y)
        });
        assert_pixels(
            &some,
            &[
                [135, 164, 177],
                [138, 166, 181],
                [135, 144, 147],
                [133, 142, 147],
                [158, 125, 108],
            ],
        );
    }

    /// The average colour is stored as it is (`Algorithm.md`, "Average colour"): alone, it
    /// is every pixel. `MF%n` of the example, digits 22, 15, 64 and 49, is 0xC19A8A.
    #[test]
    fn a_hash_of_one_colour_is_that_colour_everywhere() {
        let image = hash("00MF%n").decode(5, 7);
        assert_eq!(image.dimensions(), (5, 7));
        assert_pixels(&image, &[[0xC1, 0x9A, 0x8A]; 35]);
        // Black and white, the ends of the range.
        assert_pixels(&hash("000000").decode(1, 1), &[[0, 0, 0]]);
        let mut white = String::from("00");
        write(&mut white, 0xFF_FF_FF, 4);
        assert_pixels(&hash(&white).decode(1, 1), &[[255, 255, 255]]);
    }

    #[test]
    fn only_a_whole_hash_of_its_own_characters_is_one() {
        for good in [EXAMPLE, KOTLIN, "00MF%n"] {
            assert_eq!(BlurHash::parse(good).unwrap().as_str(), good);
        }
        // Nine waves each way, the most there are: `|` is 80, 8 across and 8 down more.
        let most = filled("|", '~');
        assert_eq!(most.len(), MAX_LEN);
        assert!(BlurHash::parse(&most).is_some());
        for bad in [
            String::new(),
            "0".to_owned(),
            "00MF%".to_owned(),
            "00MF%n0".to_owned(),
            // One short and one long for 4 by 3 waves.
            EXAMPLE[..EXAMPLE.len() - 1].to_owned(),
            format!("{EXAMPLE}0"),
            // Ten waves down: 81 and 82 as the first digit, with their full length.
            filled("}", '0'),
            filled("~", '0'),
            // Characters that are none of the 83, in every place.
            " 0MF%n".to_owned(),
            "0\\MF%n".to_owned(),
            "00MF%\"".to_owned(),
            "00MF%\u{1b}".to_owned(),
            "00MF\u{e4}".to_owned(),
            EXAMPLE.replace('%', "/"),
            // Far too long: refused by its length alone.
            "0".repeat(1 << 20),
        ] {
            assert!(
                BlurHash::parse(&bad).is_none(),
                "{:?}",
                bad.get(..40.min(bad.len()))
            );
        }
    }

    /// No number a hash can hold leaves the range, whatever the size asked for: a red over
    /// 255 is 255, a wave over its highest step is that step.
    #[test]
    fn the_ends_of_every_number_decode_without_a_fault() {
        for first in ["0", "8", "L", "T", "|"] {
            for rest in ['0', '9', '~'] {
                let hash = hash(&filled(first, rest));
                for (width, height) in [(0, 0), (1, 1), (32, 32), (1, 32), (u32::MAX, u32::MAX)] {
                    let image = hash.decode(width, height);
                    assert_eq!(
                        image.dimensions(),
                        (width.clamp(1, 32), height.clamp(1, 32))
                    );
                    assert!(image.pixels().all(|pixel| pixel.0[3] == 255));
                }
            }
        }
        // `~~~~` is 47458320, a red of 724: as much red as there is, and the rest as said.
        assert_pixels(
            &hash("0~~~~~").decode(2, 1),
            &[[255, (47_458_320 >> 8 & 255) as u8, (47_458_320 & 255) as u8]; 2],
        );
    }

    fn picture(width: u32, height: u32) -> DynamicImage {
        DynamicImage::ImageRgba8(RgbaImage::from_fn(width, height, |x, y| {
            let blue = if (x / 8 + y / 8) % 2 == 0 { 128 } else { 32 };
            Rgba([
                (x * 255 / (width - 1)) as u8,
                (y * 255 / (height - 1)) as u8,
                blue,
                255,
            ])
        }))
    }

    /// What the reference's encoder makes of the same pixels (`TypeScript/src/encode.ts` of
    /// commit 712a47f, copied line by line into Python; the largest wave taken by its
    /// absolute value, as `C/encode.c` and `Swift/BlurHashEncode.swift` do).
    #[test]
    fn a_picture_is_encoded_as_the_reference_does() {
        let of = |image: &DynamicImage| BlurHash::of(image).unwrap().as_str().to_owned();
        assert_eq!(of(&picture(32, 24)), "L$Hev*2swxX9l|WDjte;gJflfQfm");
        assert_eq!(of(&picture(24, 32)), "T$HoEO2rwxl}WDjvgJfjfQnnWpjw");
        let flat = RgbaImage::from_pixel(32, 24, Rgba([200, 30, 90, 255]));
        assert_eq!(of(&flat.into()), "L7M^#v]VfQ]V|zo2fQo2fQfQfQfQ");
    }

    /// A smooth picture comes back near what it was, also one that is made smaller first.
    /// Not nearer: the waves are measured at each pixel's edge, not its middle, so some of
    /// the average gets into them, towards the corners and the more the smaller the
    /// picture is. The reference is off by as much (up to 9 with 64 by 48 pixels, and 27
    /// with 24 by 32, which is why nothing smaller than what `of` measures is asked here).
    #[test]
    fn a_smooth_picture_comes_back_near_what_it_was() {
        let smooth = |width: u32, height: u32| {
            RgbaImage::from_fn(width, height, |x, y| {
                let across = (PI * x as f32 / width as f32).cos();
                let down = (PI * y as f32 / height as f32).cos();
                Rgba([
                    to_srgb(0.4 + 0.2 * across),
                    to_srgb(0.3 + 0.2 * down),
                    to_srgb(0.5),
                    255,
                ])
            })
        };
        for (width, height) in [(64, 48), (48, 64), (64, 64), (640, 480), (900, 1200)] {
            let hash = BlurHash::of(&smooth(width, height).into()).unwrap();
            let portrait = height > width;
            assert_eq!(
                waves_of(digit(hash.as_str().as_bytes()[0]).unwrap()),
                if portrait { (3, 4) } else { (4, 3) }
            );
            let (back, wanted) = (hash.decode(16, 16), smooth(16, 16));
            for (is, wanted) in back.pixels().zip(wanted.pixels()) {
                assert!(
                    is.0.iter()
                        .zip(wanted.0)
                        .all(|(is, wanted)| is.abs_diff(wanted) <= 12),
                    "{width}x{height}: {is:?}, not {wanted:?}"
                );
            }
        }
    }

    #[test]
    fn a_picture_of_any_shape_gets_a_hash_and_one_without_pixels_none() {
        for (width, height) in [(1, 1), (1, 2000), (2000, 1), (65, 1), (3, 5)] {
            let image = RgbaImage::from_pixel(width, height, Rgba([9, 200, 40, 255]));
            assert!(
                BlurHash::of(&image.into()).is_some(),
                "{width} by {height} pixels"
            );
        }
        assert!(BlurHash::of(&RgbaImage::new(0, 0).into()).is_none());
        assert!(BlurHash::of(&RgbaImage::new(0, 4).into()).is_none());
        // What shows through is black, whatever colour is under it.
        let clear = RgbaImage::from_pixel(8, 8, Rgba([255, 255, 255, 0]));
        let black = RgbaImage::from_pixel(8, 8, Rgba([0, 0, 0, 255]));
        assert_eq!(
            BlurHash::of(&clear.into()).unwrap(),
            BlurHash::of(&black.into()).unwrap()
        );
        // A canvas's bytes, and bytes that are not as many as it says.
        assert!(BlurHash::of_rgba(2, 2, vec![7; 16]).is_some());
        assert!(BlurHash::of_rgba(2, 2, vec![7; 15]).is_none());
        assert!(BlurHash::of_rgba(0, 0, Vec::new()).is_none());
        assert!(BlurHash::of_rgba(u32::MAX, u32::MAX, vec![7; 16]).is_none());
    }

    #[test]
    fn a_hash_says_nothing_of_the_picture_in_debug() {
        assert_eq!(format!("{:?}", hash(EXAMPLE)), "BlurHash");
        assert_eq!(format!("{:?}", Some(hash(KOTLIN))), "Some(BlurHash)");
    }

    /// Drawn again, a preview is not decoded again; those not drawn for longest go.
    #[test]
    fn the_previews_drawn_last_are_kept_and_no_more_than_that() {
        let mut previews = Previews::default();
        let one = hash(EXAMPLE);
        let grid = previews.get(&one, (40, 12)).unwrap().clone();
        assert_eq!(grid.size(), (40, 12));
        assert_eq!(previews.get(&one, (40, 12)), Some(&grid));
        assert_eq!(previews.len(), 1);
        // Another size, another picture.
        previews.get(&one, (20, 6)).unwrap();
        previews.get(&hash(KOTLIN), (40, 12)).unwrap();
        assert_eq!(previews.len(), 3);
        // The first is drawn all along, among many others.
        for n in 0..3 * PREVIEWS as u32 {
            let mut other = String::from("00");
            write(&mut other, n, 4);
            previews.get(&hash(&other), (4, 2)).unwrap();
            previews.get(&one, (40, 12)).unwrap();
            assert!(previews.len() <= PREVIEWS);
        }
        assert!(
            previews
                .0
                .iter()
                .any(|kept| kept.hash == one && kept.size == (40, 12))
        );
        assert!(!previews.0.iter().any(|kept| kept.hash == hash(KOTLIN)));
        assert!(previews.get(&one, (0, 3)).is_none());
        previews.clear();
        assert_eq!(previews.len(), 0);
    }

    /// What a preview costs: decoded and made cells, drawn again from what is kept, and
    /// the hash of a picture of our own made from its small version.
    #[test]
    #[ignore = "a measurement: run alone and in release, see crate::measure"]
    fn measure_a_blurred_preview() {
        use crate::measure::time_runs;
        if !crate::measure::wanted() {
            return;
        }
        const RUNS: usize = 1000;
        let most = hash(&filled("|", 'k'));
        for (what, hash) in [("4 by 3 waves", hash(EXAMPLE)), ("9 by 9 waves", most)] {
            let decode = time_runs(RUNS, || {
                std::hint::black_box(hash.decode(32, 24));
            });
            println!("[blurhash] {what}, decoded to 32 by 24 pixels: {decode}");
            let fresh = time_runs(RUNS, || {
                std::hint::black_box(Previews::default().get(&hash, (40, 12)));
            });
            println!("[blurhash] {what}, decoded and made 40 by 12 cells: {fresh}");
            let mut previews = Previews::default();
            previews.get(&hash, (40, 12));
            let kept = time_runs(RUNS, || {
                std::hint::black_box(previews.get(&hash, (40, 12)));
            });
            println!("[blurhash] {what}, found among those kept: {kept}");
        }
        let small = picture(800, 600);
        let encode = time_runs(100, || {
            std::hint::black_box(BlurHash::of(&small));
        });
        println!("[blurhash] made from 800 by 600 pixels: {encode}");
    }
}
