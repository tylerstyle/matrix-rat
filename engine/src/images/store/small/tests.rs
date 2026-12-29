use std::collections::HashMap;

use super::{Answer, AvatarScaleError, BrowserAvatar, Rules, SmallCache, SmallState, retry_wait};
use crate::app::OsRequest;
use crate::images::Graphics;
use crate::images::store::placements::BrowserAvatarRetry;
use crate::images::store::{AvatarKind, ImageStore, avatars, emotes};
use crate::images::testing::{decoded, kitty};
use crate::platform::Platform;
use ratatui::layout::Rect;

const BOTH: [(&str, Rules); 2] = [
    ("room pictures", avatars::RULES),
    ("custom emoji", emotes::RULES),
];

#[test]
fn the_pause_before_a_failed_picture_is_asked_for_again_doubles_up_to_a_limit() {
    let minutes = |failures| retry_wait(failures).as_secs() / 60;
    assert_eq!(
        (1..=7).map(minutes).collect::<Vec<_>>(),
        [1, 2, 4, 8, 16, 30, 30]
    );
    assert_eq!(minutes(u32::MAX), 30);
}

/// A cache, and what the store holds for it.
struct Kept {
    cache: SmallCache,
    browser: bool,
    frame: u64,
    garbage: Vec<u32>,
    retries: HashMap<u64, BrowserAvatarRetry>,
    next_file: u64,
    next_job: u64,
}

fn url(n: usize) -> String {
    format!("mxc://example.org/{n}")
}

impl Kept {
    fn new(rules: Rules, browser: bool) -> Self {
        Self {
            cache: SmallCache::new(rules),
            browser,
            frame: 1,
            garbage: Vec::new(),
            retries: HashMap::new(),
            next_file: 1,
            next_job: 1,
        }
    }

    /// Draws one in the current frame. True if it was asked for.
    fn draws(&mut self, url: &str) -> bool {
        let asked = self.cache.request([url], self.frame);
        self.evict();
        asked
    }

    fn arrives(&mut self, url: &str) {
        if self.browser {
            let file = BrowserAvatar {
                bytes: vec![1; 8],
                mime: "image/png",
            };
            let (next_file, next_job) = (&mut self.next_file, &mut self.next_job);
            let answer = self
                .cache
                .on_file(url, file, (8, 8), self.frame, next_file, next_job);
            assert!(matches!(answer, Answer::Kept));
        } else {
            self.cache
                .on_fetched(url, Ok(decoded(8, 8)), self.frame, false);
        }
        self.evict();
    }

    fn evict(&mut self) {
        self.cache.evict(
            self.frame,
            self.browser,
            &mut self.garbage,
            &mut self.retries,
        );
    }

    fn limit(&self) -> usize {
        let rules = &self.cache.rules;
        let limits = if self.browser {
            rules.browser
        } else {
            rules.terminal
        };
        limits.entries
    }

    fn has(&self, n: usize) -> bool {
        self.cache.items.contains_key(&url(n))
    }
}

/// Each kind in the terminal and in the browser.
fn each(mut check: impl FnMut(&str, Kept)) {
    for (kind, rules) in BOTH {
        for browser in [false, true] {
            check(
                &format!("{kind}, browser: {browser}"),
                Kept::new(rules, browser),
            );
        }
    }
}

#[test]
fn the_one_unseen_for_longest_makes_room_and_none_on_screen_does() {
    each(|kind, mut kept| {
        let limit = kept.limit();
        for n in 0..limit {
            kept.frame += 1;
            assert!(kept.draws(&url(n)), "{kind}");
            kept.arrives(&url(n));
        }
        assert_eq!(kept.cache.items.len(), limit, "{kind}");
        // The oldest of them is on screen again, together with a new one.
        kept.frame += 1;
        assert!(!kept.draws(&url(0)), "{kind}");
        assert!(kept.draws(&url(limit)), "{kind}");
        assert!(kept.has(0) && kept.has(limit), "{kind}");
        assert!(!kept.has(1), "{kind}");
        assert!(kept.has(2), "{kind}");
        assert_eq!(kept.cache.items.len(), limit, "{kind}");
        if kept.browser {
            // Its file went with it, and is not counted any more.
            assert_eq!(kept.cache.files.len(), limit - 1, "{kind}");
            assert_eq!(kept.cache.file_bytes, 8 * (limit - 1), "{kind}");
        }
        // Everything is on screen: more than the limit is kept then, and nothing flickers.
        kept.frame += 1;
        kept.arrives(&url(limit));
        for n in [0].into_iter().chain(2..=limit) {
            assert!(!kept.draws(&url(n)), "{kind}");
        }
        assert!(kept.draws(&url(1)), "{kind}");
        assert_eq!(kept.cache.items.len(), limit + 1, "{kind}");
    });
}

#[test]
fn one_on_its_way_is_dropped_only_where_nothing_else_limits_how_many_there_are() {
    each(|kind, mut kept| {
        let limit = kept.limit();
        assert!(kept.draws(&url(0)), "{kind}");
        for n in 1..=limit {
            kept.frame += 1;
            assert!(kept.draws(&url(n)), "{kind}");
            kept.arrives(&url(n));
        }
        let limited = kept.cache.rules.in_flight.is_some();
        assert_eq!(kept.has(0), limited, "{kind}");
        assert_eq!(kept.has(1), !limited, "{kind}");
        assert_eq!(kept.cache.items.len(), limit, "{kind}");
    });
}

#[test]
fn a_file_larger_than_all_may_be_is_not_kept_nor_handed_to_the_page() {
    for (kind, rules) in BOTH {
        let most = rules.browser.bytes.unwrap();
        let mut kept = Kept::new(rules, true);
        let failed = |kept: &Kept, n| {
            matches!(
                kept.cache.items[url(n).as_str()].state,
                SmallState::Failed { .. }
            )
        };
        // As it comes from the worker.
        kept.draws(&url(0));
        let file = BrowserAvatar {
            bytes: vec![1; most + 1],
            mime: "image/png",
        };
        let answer = kept.cache.on_file(&url(0), file, (8, 8), 1, &mut 1, &mut 1);
        assert!(matches!(answer, Answer::Failed), "{kind}");
        assert!(failed(&kept, 0), "{kind}");
        // As it comes back from the page, or nothing in it.
        for (n, size) in [(1, most + 1), (2, 0)] {
            kept.draws(&url(n));
            let file = BrowserAvatar {
                bytes: b"GIF89a".to_vec(),
                mime: "image/gif",
            };
            let answer = kept.cache.on_file(&url(n), file, (8, 8), 1, &mut 1, &mut 7);
            assert!(
                matches!(
                    answer,
                    Answer::ToScale(OsRequest::DownscaleAvatar { id: 7, .. })
                ),
                "{kind}"
            );
            let scaled = Ok((vec![1; size], "image/png"));
            let answer = kept.cache.on_scaled(7, scaled, 1, &mut 1);
            assert!(matches!(answer, Answer::Failed), "{kind}");
            assert!(failed(&kept, n), "{kind}");
        }
        assert_eq!(kept.cache.file_bytes, 0, "{kind}");
        assert!(kept.cache.files.is_empty() && kept.cache.scaling.is_empty());
    }
}

#[test]
fn a_picture_drawn_at_many_sizes_keeps_few_once_they_are_not_drawn_any_more() {
    for (kind, rules) in BOTH {
        let mut kept = Kept::new(rules, false);
        kept.draws(&url(0));
        kept.arrives(&url(0));
        let mut next_id = 0;
        let mut draw = |kept: &mut Kept, frame, cells| {
            kept.cache.make(&url(0), cells, kitty(), &mut next_id);
            let made = kept
                .cache
                .made(&url(0), cells, false, frame, &mut kept.garbage);
            assert!(made.is_some(), "{kind}");
        };
        let sizes = [(2, 1), (4, 2), (6, 3), (3, 1), (8, 4)];
        for cells in sizes {
            draw(&mut kept, 1, cells);
        }
        assert!(kept.garbage.is_empty(), "{kind}: all of them are on screen");
        draw(&mut kept, 2, (8, 4));
        assert!(
            kept.garbage.is_empty(),
            "{kind}: the others may still be drawn"
        );
        draw(&mut kept, 3, (8, 4));
        // Those drawn first went, and three stay.
        assert_eq!(kept.garbage, [1, 2], "{kind}");
        // Made is told apart from kept: only what is new takes memory.
        let mut makes = |cells| kept.cache.make(&url(0), cells, kitty(), &mut 9);
        assert!(!makes((8, 4)) && makes((2, 1)), "{kind}");
    }
}

/// One that stays without its file is neither shown nor asked for.
#[test]
fn pictures_whose_files_went_with_the_browser_are_asked_for_again_there() {
    let (room, emoji) = ("mxc://example.org/room", "mxc://example.org/emoji");
    let mut store = ImageStore::new(Graphics::halfblocks());
    store.set_platform(Platform::Browser);
    let draw = |store: &mut ImageStore| {
        store.begin_frame();
        store.request_emotes([emoji]);
        let placed = store.place_avatar(room, Rect::new(0, 0, 2, 1), 0, 1, AvatarKind::Room, false);
        let asked = [store.take_avatar_requests(), store.take_emote_requests()];
        (placed, asked.concat())
    };
    let all = vec![room.to_owned(), emoji.to_owned()];
    assert_eq!(draw(&mut store), (false, all.clone()));
    store.on_avatar_bytes(room, vec![1; 8], "image/png", (8, 8));
    store.on_emote_bytes(emoji, vec![1; 8], "image/png", (8, 8));
    assert_eq!(draw(&mut store), (true, Vec::new()));
    assert!(store.emote_ready(emoji));

    store.set_platform(Platform::Terminal);
    store.set_platform(Platform::Browser);
    assert_eq!(draw(&mut store), (false, all));
    assert!(!store.emote_ready(emoji));
}

#[test]
fn the_page_answers_for_the_picture_that_its_job_was_for() {
    let (room, emoji) = ("mxc://example.org/room", "mxc://example.org/emoji");
    let mut store = ImageStore::new(Graphics::halfblocks());
    store.set_platform(Platform::Browser);
    store.begin_frame();
    let _ = store.request_avatar(room);
    store.request_emotes([emoji]);
    store.on_avatar_bytes(room, b"GIF89a".to_vec(), "image/gif", (64, 32));
    store.on_emote_bytes(emoji, b"GIF89a".to_vec(), "image/gif", (64, 32));
    let jobs: Vec<_> = store
        .take_os_requests()
        .into_iter()
        .map(|request| match request {
            OsRequest::DownscaleAvatar { id, crop, .. } => (id, crop),
            other => panic!("only pictures to scale: {other:?}"),
        })
        .collect();
    let [(room_job, true), (emoji_job, false)] = jobs[..] else {
        panic!("a room picture is cut to fill its tile, an emoji stays whole: {jobs:?}");
    };
    assert!(store.has_pending_avatar_rescale(room_job));
    assert!(store.on_browser_avatar_scaled(emoji_job, Ok((vec![2; 4], "image/png"))));
    let (id, bytes, _) = store.emote_image(emoji).unwrap();
    assert_eq!(bytes, [2; 4]);
    assert_eq!(
        store.avatar_bytes(id),
        Some(([2_u8; 4].as_slice(), "image/png"))
    );
    // Answered once, it is nobody's any more; the other still waits.
    assert!(!store.on_browser_avatar_scaled(emoji_job, Err(AvatarScaleError::Failed)));
    assert!(store.emote_ready(emoji));
    assert!(store.has_pending_avatar_rescale(room_job));
    assert!(store.on_browser_avatar_scaled(room_job, Ok((vec![3; 4], "image/png"))));
    assert!(!store.has_pending_avatar_rescale(room_job));
}
