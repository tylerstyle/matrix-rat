use std::io::{Cursor, Read};
use std::time::Duration;

use base64::Engine;
use gif::DisposalMethod;
use image::{Delay, RgbaImage};

use super::native::{gap, smaller, transmission};
use super::*;
use crate::images::store::pixels_of_cells;
use crate::images::testing::{kitty, kitty_that_plays, remote_image};
use crate::images::tests::{
    ANIMATED, FIRST, SECOND, animated_gif, animated_png, animated_webp, same_colour,
};

/// The colours the test files are made of, by their number.
const PALETTE: [[u8; 3]; 4] = [[0, 0, 0], [220, 30, 30], [30, 30, 220], [30, 200, 30]];
const NOTHING: [u8; 4] = [0; 4];
/// The size of most of them: the pixels of the one cell they are shown in, so that nothing
/// is scaled.
const CANVAS: (u16, u16) = (10, 20);

/// A frame of one colour.
struct Part {
    at: (u16, u16),
    size: (u16, u16),
    colour: u8,
    /// This colour is a hole.
    hole: Option<u8>,
    left: DisposalMethod,
    /// In hundredths of a second.
    delay: u16,
}

impl Default for Part {
    fn default() -> Self {
        Self {
            at: (0, 0),
            size: CANVAS,
            colour: 1,
            hole: None,
            left: DisposalMethod::Keep,
            delay: 10,
        }
    }
}

fn gif_of(canvas: (u16, u16), parts: impl IntoIterator<Item = Part>) -> Vec<u8> {
    let mut file = Vec::new();
    {
        let mut encoder =
            gif::Encoder::new(&mut file, canvas.0, canvas.1, &PALETTE.concat()).unwrap();
        for part in parts {
            let pixels = usize::from(part.size.0) * usize::from(part.size.1);
            encoder
                .write_frame(&gif::Frame {
                    delay: part.delay,
                    dispose: part.left,
                    transparent: part.hole,
                    left: part.at.0,
                    top: part.at.1,
                    width: part.size.0,
                    height: part.size.1,
                    buffer: vec![part.colour; pixels].into(),
                    ..gif::Frame::default()
                })
                .unwrap();
        }
    }
    file
}

/// One cell.
fn job() -> Job {
    Job {
        id: 77,
        size: (1, 1),
        graphics: kitty_that_plays(),
    }
}

fn refused(file: &[u8]) -> Option<Refused> {
    prepare(file, job()).err()
}

/// What the escape sequences of one frame say and hold.
struct Sent {
    /// The keys of each sequence.
    keys: Vec<String>,
    /// The characters of data of each.
    lengths: Vec<usize>,
    pixels: RgbaImage,
}

fn read(bytes: &[u8]) -> Sent {
    let text = std::str::from_utf8(bytes).unwrap();
    let mut keys = Vec::new();
    let mut lengths = Vec::new();
    let mut data = String::new();
    for sequence in text.split_inclusive("\x1b\\") {
        let inner = sequence
            .strip_prefix("\x1b_G")
            .and_then(|rest| rest.strip_suffix("\x1b\\"))
            .unwrap_or_else(|| panic!("not a sequence of its own: {sequence:?}"));
        let (head, body) = inner.split_once(';').unwrap();
        keys.push(head.to_owned());
        lengths.push(body.len());
        data.push_str(body);
    }
    let value = |key: &str| {
        keys[0]
            .split(',')
            .find_map(|part| part.strip_prefix(key)?.strip_prefix('='))
            .map(str::to_owned)
    };
    let mut raw = base64::engine::general_purpose::STANDARD
        .decode(data)
        .unwrap();
    if value("o").as_deref() == Some("z") {
        let mut unpacked = Vec::new();
        flate2::read::ZlibDecoder::new(&raw[..])
            .read_to_end(&mut unpacked)
            .unwrap();
        raw = unpacked;
    }
    let (width, height) = (value("s").unwrap(), value("v").unwrap());
    let pixels = RgbaImage::from_raw(width.parse().unwrap(), height.parse().unwrap(), raw).unwrap();
    Sent {
        keys,
        lengths,
        pixels,
    }
}

fn colour(number: u8) -> [u8; 4] {
    let [red, green, blue] = PALETTE[usize::from(number)];
    [red, green, blue, 255]
}

/// A frame that changes a corner, one with a hole in it, one that is to be taken away
/// again: what is sent is the whole picture each time.
#[test]
fn each_frame_is_sent_as_the_whole_picture_it_makes() {
    let file = gif_of(
        CANVAS,
        [
            Part::default(),
            // The lower right quarter in blue, to be cleared when its time is over.
            Part {
                at: (5, 10),
                size: (5, 10),
                colour: 2,
                left: DisposalMethod::Background,
                ..Part::default()
            },
            // All of it a hole: what is behind is seen.
            Part {
                colour: 0,
                hole: Some(0),
                ..Part::default()
            },
            // The left half in green, for this frame only.
            Part {
                size: (5, 20),
                colour: 3,
                left: DisposalMethod::Previous,
                ..Part::default()
            },
            Part {
                at: (9, 0),
                size: (1, 1),
                colour: 2,
                ..Part::default()
            },
        ],
    );
    let animation = prepare(&file, job()).unwrap();
    let frames: Vec<RgbaImage> = animation
        .frames
        .iter()
        .map(|frame| read(frame).pixels)
        .collect();
    assert_eq!(frames.len(), 4);
    let at = |frame: usize, x: u32, y: u32| frames[frame].get_pixel(x, y).0;
    assert_eq!(frames[0].dimensions(), (10, 20));
    assert_eq!((at(0, 0, 0), at(0, 9, 19)), (colour(1), colour(2)));
    assert_eq!((at(1, 0, 0), at(1, 9, 19)), (colour(1), NOTHING));
    assert_eq!((at(2, 0, 0), at(2, 9, 0)), (colour(3), colour(1)));
    assert_eq!((at(3, 0, 0), at(3, 9, 0)), (colour(1), colour(2)));
    // Four bytes for each pixel of all five.
    assert_eq!(animation.bytes, 5 * 4 * 10 * 20);
}

#[test]
fn a_gif_a_webp_and_a_png_that_move_are_prepared() {
    for (kind, file) in [
        ("gif", animated_gif()),
        ("png", animated_png()),
        ("webp", animated_webp()),
    ] {
        assert!(may_move(&file), "{kind}");
        let animation = prepare(&file, job()).unwrap_or_else(|why| panic!("{kind}: {why:?}"));
        assert_eq!(animation.frames.len(), 1, "{kind}");
        let frame = read(&animation.frames[0]);
        let last = frame.pixels.get_pixel(ANIMATED.0 - 1, ANIMATED.1 - 1).0;
        assert!(same_colour(last, SECOND), "{kind}: {last:?}");
        // The first one is a picture like any other, under the id it was given.
        assert_eq!(animation.first.kitty_id, Some(77), "{kind}");
        assert_eq!(animation.first.size, (1, 1), "{kind}");
    }
}

#[test]
fn a_picture_with_one_frame_is_still() {
    let one = gif_of(CANVAS, [Part::default()]);
    assert_eq!(refused(&one), Some(Refused::Still));
    // A GIF says what it is at its end, not at its start.
    assert!(may_move(&one));

    let pixels = RgbaImage::from_pixel(4, 4, FIRST);
    for format in [
        image::ImageFormat::Png,
        image::ImageFormat::WebP,
        image::ImageFormat::Bmp,
    ] {
        let mut file = Vec::new();
        pixels
            .write_to(&mut Cursor::new(&mut file), format)
            .unwrap();
        assert!(!may_move(&file), "{format:?}");
        assert_eq!(refused(&file), Some(Refused::Still), "{format:?}");
    }
}

/// As browsers do it: nothing is meant to be shown for no time at all.
#[test]
fn a_frame_shown_for_no_time_is_shown_for_a_tenth_of_a_second() {
    let shown = |milliseconds: u32| gap(Delay::from_numer_denom_ms(milliseconds, 1));
    assert_eq!((shown(0), shown(10), shown(19)), (100, 100, 100));
    assert_eq!((shown(20), shown(80), shown(5000)), (20, 80, 5000));
    assert_eq!(shown(u32::MAX), i32::MAX as u32);

    let file = gif_of(
        CANVAS,
        [0, 1, 2, 7].map(|delay| Part {
            delay,
            ..Part::default()
        }),
    );
    let animation = prepare(&file, job()).unwrap();
    assert_eq!(animation.gap, 100);
    let gaps: Vec<String> = animation
        .frames
        .iter()
        .map(|frame| read(frame).keys[0].clone())
        .collect();
    assert!(gaps[0].contains(",z=100,"), "{}", gaps[0]);
    assert!(gaps[1].contains(",z=20,"), "{}", gaps[1]);
    assert!(gaps[2].contains(",z=70,"), "{}", gaps[2]);
}

/// The number of frames is not in a GIF's header: they are counted as they come.
#[test]
fn a_file_with_endless_frames_is_given_up_on() {
    let frames = |count: usize| gif_of(CANVAS, std::iter::repeat_with(Part::default).take(count));
    let most = prepare(&frames(300), job()).unwrap();
    assert_eq!(most.frames.len(), 299);
    assert_eq!(refused(&frames(301)), Some(Refused::TooMuch));
}

/// The limits, with so many bytes for all frames.
fn bytes(bytes: usize) -> Caps {
    Caps {
        bytes,
        ..Caps::USUAL
    }
}

/// The sizes of the later frames, in pixels.
fn sizes(animation: &Animation) -> Vec<(u32, u32)> {
    let frames = animation.later_frames();
    frames
        .map(|frame| read(frame).pixels.dimensions())
        .collect()
}

#[test]
fn frames_that_take_too_much_memory_or_time_are_given_up_on() {
    let file = gif_of(CANVAS, [0, 1, 2].map(|_| Part::default()));
    let within = |caps: Caps| prepare_within(&file, job(), caps);
    // Half of the 10 by 20 pixels in each direction is as small as they get.
    let least = 3 * 4 * 5 * 10;
    let animation = within(bytes(least)).unwrap();
    assert_eq!(sizes(&animation), [(5, 10), (5, 10)]);
    assert_eq!(animation.bytes(), least);
    assert_eq!(within(bytes(least - 1)).err(), Some(Refused::TooMuch));
    // The time is for all of it, the second pass too.
    for bytes in [least, usize::MAX] {
        let caps = Caps {
            bytes,
            time: Duration::ZERO,
            ..Caps::USUAL
        };
        assert_eq!(within(caps).err(), Some(Refused::TooMuch));
    }
}

/// Too much memory at the size it is shown at: all frames are made smaller then, the first
/// too, and nobody is told anything else about where the picture goes.
#[test]
fn a_picture_that_takes_too_much_memory_gets_smaller_frames() {
    let colours = [1, 2, 3, 1];
    let file = gif_of(
        CANVAS,
        colours.map(|colour| Part {
            colour,
            ..Part::default()
        }),
    );
    // Forty by sixty pixels.
    let job = Job {
        size: (4, 3),
        ..job()
    };
    let full = 4 * 4 * 40 * 60;
    let whole = prepare_within(&file, job, bytes(full)).unwrap();
    assert_eq!(sizes(&whole), [(40, 60); 3]);
    assert_eq!(whole.bytes(), full);

    // A little less room than that: one pixel less in each row of cells.
    let barely = prepare_within(&file, job, bytes(full - 1)).unwrap();
    assert_eq!(sizes(&barely), [(38, 57); 3]);
    let less = prepare_within(&file, job, bytes(barely.bytes() - 1)).unwrap();
    // The first of them travels in the cells, like the picture that stands still.
    let first = |animation: &Animation| {
        let cell = animation.first_cell();
        let head = cell.split_once(';').unwrap().0;
        let key = |key: &str| {
            let mut keys = head.split("\x1b_G").last().unwrap().split(',');
            let value = keys.find_map(|part| part.strip_prefix(key)?.strip_prefix('='));
            value.unwrap().parse::<u32>().unwrap()
        };
        [key("s"), key("v"), key("c"), key("r")]
    };
    assert_eq!(first(&whole), [40, 60, 4, 3]);
    assert_eq!(first(&less), [36, 54, 4, 3]);
    assert_eq!((less.first.size, less.gap), ((4, 3), 100));
    assert_eq!(sizes(&less), [(36, 54); 3]);
    assert_eq!(less.bytes(), 4 * 4 * 36 * 54);
    // All of them, in their order, each filling as much of the picture as before.
    for (frames, height) in [(&whole, 60), (&less, 54)] {
        for (frame, number) in frames.later_frames().zip([2, 3, 1]) {
            let pixels = read(frame).pixels;
            // The file is half as wide as it is high.
            let filled = |x: u32, y: u32| pixels.get_pixel(x, y).0 == colour(number);
            assert!(filled(0, 0) && filled(height / 2 - 1, height - 1));
            assert_eq!(pixels.get_pixel(height / 2, 0).0, NOTHING);
        }
    }
}

/// However many frames follow: how small they have to be is only known at the end, and that
/// they are too many also counts there.
#[test]
fn a_picture_with_too_many_frames_is_not_helped_by_smaller_ones() {
    let frames = |count: usize| gif_of(CANVAS, std::iter::repeat_with(Part::default).take(count));
    let within = |file: &[u8], most: usize, bytes: usize| {
        let caps = Caps {
            frames: most,
            bytes,
            ..Caps::USUAL
        };
        prepare_within(file, job(), caps)
    };
    let one = 4 * 10 * 20;
    let animation = within(&frames(12), 12, 5 * one).unwrap();
    assert_eq!(animation.frame_count(), 12);
    assert_eq!(
        within(&frames(13), 12, 5 * one).err(),
        Some(Refused::TooMuch)
    );
    // So many do not fit at half the size either: no need to count them all.
    assert_eq!(
        within(&frames(21), 300, 5 * one).err(),
        Some(Refused::TooMuch)
    );
    assert!(within(&frames(20), 300, 5 * one).is_ok());
}

/// The terminal scales the picture up to the cells it is placed in. For that to look like
/// the picture it takes the place of, and like one picture, the smaller one has the shape
/// of those cells and whole pixels for each row of them.
#[test]
fn smaller_frames_have_the_shape_of_the_cells_they_are_shown_in() {
    const MOST: usize = 32 * 1024 * 1024;
    let mut seen = 0;
    for font in [
        (7, 15),
        (8, 16),
        (9, 19),
        (10, 20),
        (10, 22),
        (10, 24),
        (17, 34),
    ] {
        for size in [
            (1, 1),
            (3, 2),
            (13, 12),
            (34, 12),
            (40, 9),
            (40, 12),
            (110, 40),
        ] {
            for frames in [2, 40, 90, 130, 180, 240, 300] {
                let job = Job {
                    size,
                    graphics: Graphics {
                        font,
                        ..kitty_that_plays()
                    },
                    ..job()
                };
                let (width, height) = pixels_of_cells(size, font);
                let needed = (width * height * 4) as usize * frames;
                if needed <= MOST {
                    continue;
                }
                let case = format!("{frames} frames of {size:?} cells of {font:?}");
                let Some((less_wide, less_high)) = smaller(job, frames, MOST) else {
                    assert!(needed > MOST * 7 / 2, "{case}");
                    continue;
                };
                seen += 1;
                assert!(
                    (less_wide * less_high * 4) as usize * frames <= MOST,
                    "{case}"
                );
                assert!(less_wide * 2 >= width && less_high * 2 >= height, "{case}");
                assert_eq!(less_high % u32::from(size.1), 0, "{case}");
                // Scaled up it is as wide as the cells, to a pixel at most.
                let shown = f64::from(less_wide) * f64::from(height) / f64::from(less_high);
                let off = (shown - f64::from(width)).abs();
                assert!(off <= 1.0, "{case}: {off}");
                // And it is not much smaller than it has to be: the memory is there.
                let could = (MOST as f64 / needed as f64).sqrt();
                let is = f64::from(less_high) / f64::from(height);
                let step = 1.0 / f64::from(font.1);
                assert!(is >= could * 7.0 / 8.0 - step, "{case}: {is}, not {could}");
            }
        }
    }
    assert!(seen > 40, "{seen}");
}

/// The demo's one, wherever it is looked at: more than there is memory for, but less than
/// four times that.
#[test]
fn the_large_picture_of_the_demo_plays_in_smaller_frames_with_every_usual_font() {
    use crate::images::demo::demo_animation_frames;
    use crate::images::{demo_animation_pixels, fit_cells, inline_limit};
    use crate::model::{DEMO_ANIMATION, DEMO_LARGE_ANIMATION, DEMO_LONG_ANIMATION};

    let of = |key: &str| {
        let frames = usize::from(demo_animation_frames(key).unwrap());
        (demo_animation_pixels(key).unwrap(), frames)
    };
    let most = Caps::USUAL;
    for font in [(8, 16), (9, 19), (10, 20), (10, 22), (10, 24), (17, 34)] {
        for limit in [inline_limit(100), (100, 40)] {
            let needs = |key: &str| {
                let (pixels, frames) = of(key);
                let size = fit_cells(pixels, font, limit);
                let (width, height) = pixels_of_cells(size, font);
                (size, frames, (width * height * 4) as usize * frames)
            };
            let (size, frames, needed) = needs(DEMO_LARGE_ANIMATION);
            assert!(frames <= most.frames && needed > most.bytes, "{font:?}");
            let job = Job {
                size,
                graphics: Graphics {
                    font,
                    ..kitty_that_plays()
                },
                ..job()
            };
            assert!(smaller(job, frames, most.bytes).is_some(), "{font:?}");
            // The other two: one is no trouble, one has too many frames whatever they take.
            let (_, frames, needed) = needs(DEMO_ANIMATION);
            assert!(frames <= most.frames && needed <= most.bytes, "{font:?}");
        }
    }
    assert_eq!(of(DEMO_LONG_ANIMATION).1, most.frames + 1);
}

/// Its frames are composed at the size of the whole picture, however small they are.
#[test]
fn an_enormous_canvas_is_refused_before_anything_is_decoded() {
    let file = gif_of((16_000, 16_000), [Part::default(), Part::default()]);
    assert!(file.len() < 1000);
    assert_eq!(refused(&file), Some(Refused::TooMuch));

    let mut webp = animated_webp();
    webp[24..27].copy_from_slice(&16_383u32.to_le_bytes()[..3]);
    webp[27..30].copy_from_slice(&16_383u32.to_le_bytes()[..3]);
    assert_eq!(refused(&webp), Some(Refused::TooMuch));

    let mut png = animated_png();
    png[16..20].copy_from_slice(&60_000u32.to_be_bytes());
    png[20..24].copy_from_slice(&60_000u32.to_be_bytes());
    assert!(prepare(&png, job()).is_err());
}

#[test]
fn a_frame_outside_the_picture_changes_nothing_and_harms_nothing() {
    let file = gif_of(
        CANVAS,
        [
            Part::default(),
            Part {
                at: (60_000, 60_000),
                colour: 2,
                ..Part::default()
            },
            // Half in, half out.
            Part {
                at: (5, 10),
                colour: 3,
                ..Part::default()
            },
        ],
    );
    let animation = prepare(&file, job()).unwrap();
    let frames: Vec<RgbaImage> = animation
        .frames
        .iter()
        .map(|frame| read(frame).pixels)
        .collect();
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0].get_pixel(9, 19).0, colour(1));
    assert_eq!(frames[1].get_pixel(1, 1).0, colour(1));
    assert_eq!(frames[1].get_pixel(9, 19).0, colour(3));
}

/// What came whole plays; with nothing but the first picture left it is still.
#[test]
fn a_file_that_is_cut_off_plays_as_far_as_it_goes() {
    let whole = gif_of(
        CANVAS,
        [1, 2, 3].map(|colour| Part {
            colour,
            ..Part::default()
        }),
    );
    let mut seen = Vec::new();
    for length in 0..whole.len() {
        match prepare(&whole[..length], job()) {
            Ok(animation) => seen.push(animation.frames.len() + 1),
            Err(Refused::Still) => seen.push(1),
            Err(_) => seen.push(0),
        }
    }
    // Never more than what is there, and more of the file is never less of the picture.
    assert!(seen.is_sorted(), "{seen:?}");
    for frames in [0, 1, 2] {
        assert!(seen.contains(&frames), "{seen:?}");
    }

    for file in [animated_png(), animated_webp()] {
        for length in 0..file.len() {
            if let Ok(animation) = prepare(&file[..length], job()) {
                assert_eq!(animation.frames.len(), 1);
                // Both pictures were there: what is missing is the end mark.
                assert!(length + 16 >= file.len(), "{length} of {}", file.len());
            }
        }
    }
}

#[test]
fn junk_is_refused() {
    assert_eq!(refused(b""), Some(Refused::Failed));
    assert_eq!(refused(b"not a picture at all"), Some(Refused::Failed));
    assert_eq!(refused(b"GIF89a"), Some(Refused::Failed));
    for file in [
        &b""[..],
        b"GIF",
        b"RIFF\0\0\0\0WEBPVP8X",
        b"\x89PNG\r\n\x1a\n",
    ] {
        assert!(!may_move(file), "{file:?}");
    }
    // Every byte of a good file changed in turn: an answer, and no panic.
    let mut answers = [0, 0];
    for good in [
        gif_of(CANVAS, [Part::default(), Part::default()]),
        animated_png(),
        animated_webp(),
    ] {
        for at in 0..good.len() {
            for value in [0, 0x7f, 0xff] {
                let mut bad = good.clone();
                bad[at] = value;
                answers[usize::from(prepare(&bad, job()).is_ok())] += 1;
            }
        }
    }
    let [refused, played] = answers;
    assert!(refused > 50 && played > 50, "{refused} and {played}");
}

/// A terminal that shows pictures and cannot play them, or that shows none.
#[test]
fn nothing_is_prepared_for_a_terminal_that_cannot_play() {
    for graphics in [kitty(), Graphics::halfblocks(), Graphics::off()] {
        let job = Job { graphics, ..job() };
        assert_eq!(
            prepare(&animated_gif(), job).err(),
            Some(Refused::Failed),
            "{graphics:?}"
        );
    }
}

/// The protocol's limit of 4096 characters in a sequence, and what each has to say.
#[test]
fn a_frame_is_cut_into_sequences_that_stand_alone() {
    // Every pixel its own: nothing to squeeze out of it.
    let noise = RgbaImage::from_fn(60, 40, |x, y| {
        let mixed = (x * 7919 + y * 104_729).wrapping_mul(2_654_435_761);
        image::Rgba(mixed.to_be_bytes())
    });
    let sent = read(&transmission(9, &noise, 80, false));
    assert_eq!(sent.keys[0], "a=f,q=2,i=9,t=d,z=80,f=32,s=60,v=40,m=1");
    let (last, middle) = sent.keys[1..].split_last().unwrap();
    assert!(!middle.is_empty());
    assert!(middle.iter().all(|keys| keys == "a=f,q=2,m=1"));
    assert_eq!(last, "a=f,q=2,m=0");
    let (last, full) = sent.lengths.split_last().unwrap();
    assert!(full.iter().all(|length| *length == 4096));
    assert!((1..=4096).contains(last));
    assert_eq!(sent.pixels, noise);

    // A small one fits into a single sequence.
    let small = RgbaImage::from_pixel(10, 20, FIRST);
    let sent = read(&transmission(9, &small, 80, true));
    assert_eq!(sent.keys, ["a=f,q=2,i=9,t=d,z=80,f=32,s=10,v=20,m=0"]);
    assert_eq!(sent.pixels, small);
}

#[test]
fn large_frames_are_compressed_where_the_terminal_takes_it() {
    let plain = RgbaImage::from_pixel(400, 240, FIRST);
    let packed = transmission(9, &plain, 80, true);
    assert!(packed.len() < 10_000, "{}", packed.len());
    let sent = read(&packed);
    assert_eq!(
        sent.keys[0],
        "a=f,q=2,i=9,t=d,z=80,f=32,s=400,v=240,o=z,m=0"
    );
    assert_eq!(sent.pixels, plain);
    assert!(transmission(9, &plain, 80, false).len() > 400 * 240 * 4);
}

#[test]
fn what_the_sender_says_decides_which_pictures_are_tried() {
    let stated = |mime: Option<&str>, animated: Option<bool>| {
        Stated::of(&ImageInfo {
            mime: mime.map(str::to_owned),
            animated,
            ..remote_image("mxc://example.org/a", None)
        })
    };
    for mime in ["image/gif", "image/GIF", "image/apng"] {
        assert_eq!(stated(Some(mime), None), Stated::Moves, "{mime}");
        assert_eq!(stated(Some(mime), Some(true)), Stated::Moves, "{mime}");
        // A GIF of one frame, whose sender looked.
        assert_eq!(stated(Some(mime), Some(false)), Stated::Still, "{mime}");
    }
    for mime in ["image/webp", "image/png"] {
        assert_eq!(stated(Some(mime), Some(true)), Stated::Moves, "{mime}");
        assert_eq!(stated(Some(mime), Some(false)), Stated::Still, "{mime}");
    }
    assert_eq!(stated(Some("image/webp"), None), Stated::Unknown);
    assert_eq!(stated(Some("image/png"), None), Stated::Still);
    // Nothing else moves, whatever is said about it.
    assert_eq!(stated(Some("image/jpeg"), Some(true)), Stated::Still);
    assert_eq!(stated(Some("video/mp4"), Some(true)), Stated::Still);
    assert_eq!(stated(None, None), Stated::Still);
}

#[test]
fn an_animation_prints_numbers_only() {
    let animation = prepare(&animated_gif(), job()).unwrap();
    assert_eq!(
        format!("{animation:?}"),
        "Animation { frames: 2, bytes: 1600, .. }"
    );
}

/// Like a film with the 256 colours of a GIF: every frame is another picture, dithered, so
/// that nothing in it is easy to pack.
fn film(width: u16, height: u16, frames: u16) -> Vec<u8> {
    let palette: Vec<u8> = (0..=255u8)
        .flat_map(|index| [index & 0xe0, (index & 0x1c) << 3, index << 6])
        .collect();
    let mut file = Vec::new();
    let mut encoder = gif::Encoder::new(&mut file, width, height, &palette).unwrap();
    for frame in 0..frames {
        let pixel = |x: u16, y: u16| {
            let mixed = (u32::from(x) * 7919 + u32::from(y) * 104_729 + u32::from(frame))
                .wrapping_mul(2_654_435_761);
            let dither = (mixed >> 27) as u16;
            let red = (x / 2 + frame * 3 + dither) / 32 % 8;
            let green = (y / 2 + frame + dither) / 32 % 8;
            let blue = (x + y + dither) / 64 % 4;
            (red << 5 | green << 2 | blue) as u8
        };
        let buffer: Vec<u8> = (0..height)
            .flat_map(|y| (0..width).map(move |x| pixel(x, y)))
            .collect();
        encoder
            .write_frame(&gif::Frame {
                width,
                height,
                delay: 5,
                buffer: buffer.into(),
                ..gif::Frame::default()
            })
            .unwrap();
    }
    drop(encoder);
    file
}

/// How long the frames of a large file take: made at the size they are shown at, whatever
/// memory that takes, and within the limits, where it is decoded twice.
#[test]
#[ignore = "a measurement: run alone and in release, see crate::measure"]
fn measure_frames_made_once_and_twice() {
    use crate::images::{fit_cells, inline_limit};
    use crate::measure::time_runs;
    if !crate::measure::wanted() {
        return;
    }
    for (width, height, count) in [
        (320, 240, 280),
        (480, 270, 150),
        (640, 360, 150),
        (800, 600, 120),
        (1280, 720, 100),
    ] {
        let file = film(width, height, count);
        println!(
            "{width}x{height}, {count} frames, {:.1} MiB:",
            file.len() as f64 / 1024.0 / 1024.0
        );
        for font in [(8, 16), (10, 20), (17, 34)] {
            let pixels = (u32::from(width), u32::from(height));
            let job = Job {
                size: fit_cells(pixels, font, inline_limit(120)),
                graphics: Graphics {
                    font,
                    ..kitty_that_plays()
                },
                ..job()
            };
            let unlimited = Caps {
                bytes: usize::MAX,
                time: Duration::MAX,
                ..Caps::USUAL
            };
            let once = time_runs(3, || {
                assert!(prepare_within(&file, job, unlimited).is_ok());
            });
            let usual = Caps {
                time: Duration::MAX,
                ..Caps::USUAL
            };
            let mut size = None;
            let within = time_runs(3, || {
                let made = prepare_within(&file, job, usual);
                size = made.ok().and_then(|made| sizes(&made).first().copied());
            });
            let full = pixels_of_cells(job.size, font);
            println!("  {font:?}: {full:?} once {once}; within the limits {size:?} {within}");
        }
    }
}
