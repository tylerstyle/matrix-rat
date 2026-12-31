//! Pictures that move, from the first still picture to the last frame, on both of the ways there
//! are: the terminal, which gets every frame and plays them itself, and the browser, whose page
//! plays the file.
//!
//! What the tests share is a [`Screen`]: a window with pictures one below the other and a model of
//! the terminal it is in ([`KittyModel`]), which says in words what it was told. Its methods draw,
//! hand in the worker's answers and send frames, one or all. [`gif`] makes a file that moves, and
//! [`moving`] the message it came with.
//!
//! | File | About |
//! |---|---|
//! | `in_terminal` | what the terminal is told, and how much of its memory the frames may take |
//! | `asked_for` | of which pictures the frames are asked for: the setting, a click, what cannot play |
//! | `browser` | what the page is told of each picture, and when the whole file is fetched for it |
//! | `browser_blobs` | what becomes of a file that the page has: dropped, no room for it, not to be loaded |
//! | `browser_viewer` | the same picture in the viewer |

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;

use super::*;
use crate::images::animation::{Caps, prepare_within};
use crate::images::kitty_model::KittyModel;
use crate::images::testing::{decoded, kitty, kitty_that_plays, remote_image};
use crate::images::{Graphics, MAX_DOWNLOAD, prepare_animation};
use crate::theme::{DEFAULT_THEME, Theme};
use crate::ui::image::{Inline, draw_inline};

mod asked_for;
mod browser;
mod browser_blobs;
mod browser_viewer;
mod in_terminal;

/// The size the pictures are drawn at, in cells of ten by twenty pixels.
const SIZE: (u16, u16) = (12, 3);

/// What one frame of that size takes.
const FRAME: usize = 12 * 10 * 3 * 20 * 4;

/// A GIF of the pixels that `SIZE` has room for, each frame of a colour of its own.
fn gif(frames: u8) -> Vec<u8> {
    let (width, height) = (120, 60);
    let palette: Vec<u8> = (0..=255u8).flat_map(|shade| [shade, 40, 90]).collect();
    let mut file = Vec::new();
    let mut encoder = gif::Encoder::new(&mut file, width, height, &palette).unwrap();
    for frame in 0..frames {
        encoder
            .write_frame(&gif::Frame {
                width,
                height,
                delay: 8,
                buffer: vec![frame; usize::from(width) * usize::from(height)].into(),
                ..gif::Frame::default()
            })
            .unwrap();
    }
    drop(encoder);
    file
}

/// A message's GIF.
fn moving(name: &str) -> ImageInfo {
    ImageInfo {
        mime: Some("image/gif".to_owned()),
        ..remote_image(&format!("mxc://example.org/{name}"), Some((120, 60)))
    }
}

/// The app's window with pictures one below the other, and the terminal it is in.
struct Screen {
    images: ImageStore,
    window: Terminal<TestBackend>,
    terminal: KittyModel,
    size: (u16, u16),
    /// Of the still pictures.
    pixels: (u32, u32),
    focused: bool,
    covered: bool,
    /// Something is drawn over the first cell of each picture.
    painted_over: bool,
}

impl Screen {
    fn new() -> Self {
        Self::with(kitty_that_plays(), AnimatedImages::Auto)
    }

    fn with(graphics: Graphics, mode: AnimatedImages) -> Self {
        let mut images = ImageStore::new(graphics);
        images.set_animated_images(mode);
        images.playing.rest = Duration::ZERO;
        // So that they are easy to tell: 1, 2, 3.
        images.next_id = 0;
        Self {
            images,
            window: Terminal::new(TestBackend::new(40, 24)).unwrap(),
            terminal: KittyModel::default(),
            size: SIZE,
            pixels: (120, 60),
            focused: true,
            covered: false,
            painted_over: false,
        }
    }

    /// Draws these pictures and nothing else. Returns what the terminal is told.
    fn draw(&mut self, pictures: &[&ImageInfo]) -> Vec<String> {
        let theme = Theme::builtin(DEFAULT_THEME).unwrap();
        let before = self.window.backend().buffer().clone();
        let images = &mut self.images;
        images.begin_frame();
        for info in pictures {
            images.request(info);
            if images.is_loading(&info.key) {
                images.on_loaded(&info.key, false, Ok(decoded(self.pixels.0, self.pixels.1)));
            }
        }
        let (size, covered, painted_over) = (self.size, self.covered, self.painted_over);
        self.window
            .draw(|frame| {
                for (row, info) in (0u16..).zip(pictures) {
                    let inline = Inline {
                        info,
                        area: Rect::new(0, row * 5, size.0, size.1),
                        skip: 0,
                        size,
                        play_mark: false,
                        covered,
                        gif_loop: false,
                    };
                    draw_inline(frame, images, &theme, inline);
                    if painted_over {
                        frame.buffer_mut()[(0, row * 5)].set_symbol("x");
                    }
                }
                let buffer = frame.buffer_mut();
                images.verify(|x, y| buffer[(x, y)].symbol().starts_with('\x1b'));
            })
            .unwrap();
        for (_, _, cell) in before.diff(self.window.backend().buffer()) {
            self.terminal.take(cell.symbol().as_bytes());
        }
        let mut tail = self.images.cleanup_sequence(false);
        let (focused, covered) = (self.focused, self.covered);
        tail.push_str(&self.images.motion_commands(focused, covered, false));
        self.terminal.take(tail.as_bytes());
        self.terminal.told()
    }

    /// The worker's answer to every request, with `file` for each. Returns how many
    /// there were.
    fn answer(&mut self, file: &[u8]) -> usize {
        let requests = self.images.take_animation_requests();
        for request in &requests {
            let result = prepare_animation(file, request.job).map(Box::new);
            self.images
                .on_animation(&request.key, request.viewer, request.job, result);
        }
        requests.len()
    }

    /// One frame goes out.
    fn send_one(&mut self) -> Vec<String> {
        if let Some(frame) = self.images.next_frame_of_motion() {
            self.terminal.take(&frame);
        }
        self.terminal.told()
    }

    /// All frames that are wanted go out.
    fn send(&mut self) -> Vec<String> {
        while let Some(frame) = self.images.next_frame_of_motion() {
            self.terminal.take(&frame);
        }
        assert!(!self.images.has_frame_of_motion());
        self.terminal.told()
    }

    /// Draws until every picture has its frames in the terminal.
    fn play(&mut self, pictures: &[&ImageInfo], file: &[u8]) {
        for _ in 0..8 {
            self.draw(pictures);
            self.answer(file);
            self.draw(pictures);
            self.send();
        }
    }

    /// The end of the last row of a picture.
    fn badge(&self, row: u16) -> String {
        self.badge_in(row, self.size.1 - 1)
    }

    /// The end of one of its rows.
    fn badge_in(&self, row: u16, line: u16) -> String {
        let buffer = self.window.backend().buffer();
        (self.size.0 - 5..self.size.0)
            .map(|x| buffer[(x, row * 5 + line)].symbol())
            .collect()
    }

    /// The frames for a picture are being made: it was last on screen in the frame `seen`.
    fn makes_frames(&mut self, info: &ImageInfo, viewer: bool, seen: u64) -> Job {
        let place = Place {
            key: info.key.clone(),
            viewer,
        };
        let id = self.images.fresh_id();
        let since = Instant::now();
        let loading = Known::Loading { since, id, seen };
        self.images.playing.known.insert(place, loading);
        Job {
            id,
            size: self.size,
            graphics: self.images.graphics,
        }
    }

    /// They are ready: three of them.
    fn comes(&mut self, info: &ImageInfo, viewer: bool, job: Job) {
        let result = prepare_animation(&gif(3), job).map(Box::new);
        self.images.on_animation(&info.key, viewer, job, result);
    }

    /// Whose frames there are.
    fn kept(&self) -> Vec<&str> {
        let motions = self.images.playing.motions.iter();
        motions.map(|motion| motion.place.key.as_str()).collect()
    }
}
