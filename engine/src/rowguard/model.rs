//! [`RowGuard`] against somebody who looks at the screen: lists that change at random, and
//! after everything that happens the question whom a key or a click would act on, and whom the
//! user means with it.
//!
//! What they mean is worked out from what was on the screen, not from what the guard knows.
//! Each drawing is kept with all that the user has done since. For [`GUARD`] after it was
//! replaced they may still go by it, so what they did is played through again in the list of
//! that drawing, from the row that was highlighted there. After a click that was not taken they
//! mean whom they have clicked on, and no key may act on whoever is highlighted instead.
//!
//! In half of the games something else comes over the list at times. They go by the list of
//! before it then, until they see another one; the same one they look at anew, wherever its
//! rows stand now.

use std::time::Duration;

use super::*;
use crate::time::given::GivenClock;

/// Entries that come and go have letters. This one opens and closes two rows below it, as
/// "Room settings" does, and is always there where a list has it.
const TOGGLE: char = 'T';
const OPENED: [char; 2] = ['1', '2'];
const LETTERS: &str = "abcdefgh";
/// How many games of each kind are played each time. After a change of the guard, once with 100,000.
const GAMES: u64 = 3_000;
/// What happens in a game.
const MOVES: usize = 40;
/// How many lines the window has for the list and what stands above it.
const WINDOW: usize = 4;

/// The same numbers again for the same seed (splitmix64). It stays as it is: the seeds that
/// are kept would mean other games.
struct Dice(u64);

impl Dice {
    fn below(&mut self, sides: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % sides as u64) as usize
    }

    fn of<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())]
    }
}

/// What the user has done to the list themselves.
#[derive(Clone, Debug)]
struct Shown {
    filter: String,
    open: bool,
}

impl Shown {
    /// What is in the list of `all`.
    fn of(&self, all: &str) -> Vec<char> {
        let mut shown = Vec::new();
        for entry in all.chars() {
            if entry == TOGGLE {
                shown.push(entry);
                shown.extend(OPENED.iter().filter(|_| self.open));
            } else if self.filter.contains(entry) {
                shown.push(entry);
            }
        }
        shown
    }
}

/// The highlight: on a row, or on nobody, with this many rows above its place.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Mark {
    At(usize),
    Gap(usize),
}

impl Mark {
    /// Row by row, as one would count on the screen.
    fn go(mut self, delta: isize, len: usize) -> Self {
        for _ in 0..delta.unsigned_abs().min(50) {
            self = match (self, delta > 0) {
                _ if len == 0 => self,
                (Self::At(row), true) if row + 1 < len => Self::At(row + 1),
                (Self::At(row), true) => Self::At(row.min(len - 1)),
                (Self::At(row), false) => Self::At(row.saturating_sub(1)),
                (Self::Gap(above), true) if above < len => Self::At(above),
                (Self::Gap(_), true) => Self::At(len - 1),
                (Self::Gap(above), false) => Self::At(above.saturating_sub(1)),
            };
        }
        self
    }

    fn on(self, shown: &[char]) -> Option<char> {
        match self {
            Self::At(row) => shown.get(row).copied(),
            Self::Gap(_) => None,
        }
    }

    /// Where the filter has just been typed: on the first one it finds.
    fn found(self, shown: &[char]) -> Self {
        let first = shown.iter().position(|entry| entry.is_ascii_lowercase());
        let (Self::At(row) | Self::Gap(row)) = self;
        Self::At(first.unwrap_or(row.min(shown.len().saturating_sub(1))))
    }
}

#[derive(Clone, Debug)]
enum Did {
    Went(isize),
    /// This many times the height of the list.
    Paged(isize),
    /// Clicked on this one, on this line.
    Clicked(char, usize),
    /// This is in the filter now, and these are the entries that it picks from.
    Typed(String, String),
    Toggled,
}

/// What was on the screen, and all that the user has done since.
#[derive(Clone, Debug)]
struct Screen {
    all: String,
    /// The same as far as they know now: see [`Game::type_filter`].
    known: String,
    shown: Shown,
    mark: Mark,
    page: usize,
    /// Who stood on which line, with the number of the row then.
    lines: Vec<Option<(usize, char)>>,
    /// The same without those who were still there in the next drawing, or were back in one
    /// later. Where somebody else is there after that, it is because the user has scrolled,
    /// and that goes for this screen as well.
    moved: Vec<Option<char>>,
    did: Vec<Did>,
    /// Who has left the list since, though they may be back.
    left: String,
    /// When the next one was drawn, where the list may have changed in between.
    replaced: Option<Duration>,
}

/// Whom somebody means who goes by a screen.
struct Meant {
    entry: Option<char>,
    /// They have done what the guard does not play through: it may refuse more than it had to.
    vague: bool,
}

impl Screen {
    /// None where they cannot be going by it, by what they have clicked on, or where it is not
    /// known.
    fn meant(&self) -> Option<Meant> {
        let mut all = &self.all;
        let mut shown = self.shown.clone();
        let mut mark = self.mark;
        let mut own = false;
        let mut vague = false;
        for did in &self.did {
            let list = shown.of(all);
            match did {
                Did::Went(delta) => mark = mark.go(*delta, list.len()),
                // How high the list would be here after what they have done to it.
                Did::Paged(_) if own => return None,
                Did::Paged(times) => {
                    mark = mark.go(times * self.page as isize, list.len());
                    vague = true;
                }
                Did::Clicked(entry, line) => {
                    // Where nobody stood they have seen that the list is another one.
                    self.lines[*line]?;
                    let row = list.iter().position(|other| other == entry)?;
                    mark = Mark::At(row);
                }
                Did::Typed(filter, known) => {
                    let on = mark.on(&list);
                    all = known;
                    shown.filter.clone_from(filter);
                    let list = shown.of(all);
                    mark = after_typing(on, mark, filter, &list);
                    own = true;
                }
                Did::Toggled => {
                    // Only where they are on it; it stays on its row.
                    if mark.on(&list) == Some(TOGGLE) {
                        shown.open = !shown.open;
                    }
                    own = true;
                }
            }
        }
        let entry = mark.on(&shown.of(all));
        let vague = vague || own;
        Some(Meant { entry, vague })
    }
}

/// An emptied filter leaves the highlight where it was, any other finds somebody.
fn after_typing(on: Option<char>, mark: Mark, filter: &str, list: &[char]) -> Mark {
    let same = list.iter().position(|entry| Some(*entry) == on);
    match same {
        Some(row) if filter == LETTERS => Mark::At(row),
        _ => mark.found(list),
    }
}

/// One game: a list, its guard, and the user before it.
struct Game {
    clock: GivenClock,
    now: Duration,
    dice: Dice,
    /// Whether something comes over the list at times.
    covers: bool,
    guard: RowGuard,
    at: usize,
    all: String,
    shown: Shown,
    /// Where the highlight has to be.
    mark: Mark,
    /// How far down the first row stands, and how many are scrolled out above.
    top: usize,
    scroll: usize,
    screens: Vec<Screen>,
    /// Something has come from outside since the last drawing.
    changed: bool,
    /// The list is another one than on the screen, by that or by what the user did.
    others: bool,
    /// Since when something else is on the screen in its place.
    hidden: Option<Duration>,
    /// Who stood on which line when the list was covered, and when it was back.
    back: Option<(Vec<Option<char>>, Duration)>,
    /// When the last click was, if it was not taken.
    in_vain: Option<Duration>,
    story: Vec<String>,
    /// What went wrong first.
    wrong: Option<&'static str>,
    /// How often a key was taken, and how often it was refused where that had to be; and the
    /// same for a click; and how often a key was refused only because a click had been. Then
    /// how often a click was taken where another one had stood until the list was covered.
    taken: [usize; 6],
}

impl Game {
    fn new(seed: u64, covers: bool) -> Self {
        let mut dice = Dice(seed);
        let mut all: String = LETTERS.chars().take(1 + dice.below(5)).collect();
        if dice.below(2) == 0 {
            all.insert(dice.below(all.len() + 1), TOGGLE);
        }
        let shown = Shown {
            filter: LETTERS.into(),
            open: false,
        };
        let at = dice.below(all.len());
        let mut game = Self {
            clock: GivenClock::start(),
            now: Duration::ZERO,
            dice,
            covers,
            guard: RowGuard::default(),
            at,
            all,
            shown,
            mark: Mark::At(at),
            top: 0,
            scroll: 0,
            screens: Vec::new(),
            changed: false,
            others: false,
            hidden: None,
            back: None,
            in_vain: None,
            story: Vec::new(),
            wrong: None,
            taken: [0; 6],
        };
        game.draw();
        game
    }

    fn list(&self) -> Vec<char> {
        self.shown.of(&self.all)
    }

    fn tell(&mut self, what: String) {
        let list: String = self.list().iter().collect();
        let line = format!("{:?} {what}: {list} {:?}", self.now, self.mark);
        self.story.push(line);
    }

    fn did(&mut self, did: Did) {
        for screen in &mut self.screens {
            screen.did.push(did.clone());
        }
    }

    fn draw(&mut self) {
        let list = self.list();
        let last = list.len().saturating_sub(1);
        self.scroll = self.scroll.min(last);
        self.guard.drawn();
        let mut lines = vec![None; WINDOW];
        // As low as the list, if that is short.
        let height = (WINDOW - self.top).min(list.len()).max(1);
        let window = list.iter().enumerate().skip(self.scroll).take(height);
        for (row, entry) in window {
            let line = self.top + row - self.scroll;
            lines[line] = Some((row, *entry));
            self.guard.row_at(Rect::new(3, line as u16, 20, 1), row);
        }
        // Without a change from outside they have done it themselves, and see it at once.
        if let Some(last) = self.screens.last_mut()
            && self.changed
        {
            let went = self.hidden.filter(|_| !self.others);
            last.replaced = went.or(Some(self.now));
            last.moved = last.lines.iter().map(|on| on.map(|(_, who)| who)).collect();
            if went.is_some() {
                self.back = Some((last.moved.clone(), self.now));
            }
        } else {
            self.screens.pop();
        }
        self.hidden = None;
        let now = self.now;
        self.screens
            .retain(|screen| screen.replaced.is_some_and(|at| now - at < GUARD));
        for (on, line) in self
            .screens
            .iter_mut()
            .flat_map(|s| s.moved.iter_mut().zip(&lines))
        {
            on.take_if(|who| line.is_some_and(|(_, is)| is == *who));
        }
        self.changed = false;
        self.others = false;
        self.screens.push(Screen {
            all: self.all.clone(),
            known: self.all.clone(),
            shown: self.shown.clone(),
            mark: self.mark,
            page: height,
            lines,
            moved: Vec::new(),
            did: Vec::new(),
            left: String::new(),
            replaced: None,
        });
        self.tell(format!("drawn, {} up, {} down", self.scroll, self.top));
    }

    /// Something comes from outside.
    fn change(&mut self) {
        let times = self.dice.of(&[0, 1, 1, 1, 2, 3]);
        self.change_times(times);
    }

    fn change_times(&mut self, times: usize) {
        let before = self.list();
        for _ in 0..times {
            let mut all: Vec<char> = self.all.chars().collect();
            let letters: Vec<usize> = (0..all.len()).filter(|at| all[*at] != TOGGLE).collect();
            let away: Vec<char> = LETTERS.chars().filter(|e| !all.contains(e)).collect();
            match self.dice.below(3) {
                0 if !letters.is_empty() => {
                    all.remove(self.dice.of(&letters));
                }
                1 if letters.len() < 6 => {
                    let entry = self.dice.of(&away);
                    all.insert(self.dice.below(all.len() + 1), entry);
                }
                _ if !all.is_empty() => {
                    let entry = all.remove(self.dice.below(all.len()));
                    all.insert(self.dice.below(all.len() + 1), entry);
                }
                _ => {}
            }
            self.all = all.into_iter().collect();
        }
        self.top = self.dice.of(&[0, 0, 0, 1]);
        let now = self.list();
        for screen in &mut self.screens {
            screen
                .left
                .extend(before.iter().filter(|e| !now.contains(e)));
        }
        let row_of = |entry: &char| now.iter().position(|other| other == entry);
        let above = |rows: &[char]| rows.iter().rev().find_map(row_of).map_or(0, |row| row + 1);
        self.mark = match self.mark {
            Mark::At(_) if before.is_empty() => Mark::At(0),
            Mark::At(row) => {
                row_of(&before[row]).map_or_else(|| Mark::Gap(above(&before[..row])), Mark::At)
            }
            Mark::Gap(place) if before == now => Mark::Gap(place),
            Mark::Gap(place) => Mark::Gap(above(&before[..place])),
        };
        self.at = self.guard.changed(&before, &now, self.at);
        self.changed = true;
        self.others |= before != now;
        self.tell("changed".into());
    }

    fn pass(&mut self, ms: &[u64]) {
        let time = Duration::from_millis(self.dice.of(ms));
        self.clock.pass(time);
        self.now += time;
    }

    /// Something comes over the list, and goes again. Until then the keys and clicks are not
    /// the list's.
    fn cover(&mut self) {
        self.tell("something comes over it".into());
        for _ in 0..self.dice.below(8) {
            match self.dice.below(6) {
                0..2 => {
                    self.guard.hidden();
                    self.hidden.get_or_insert(self.now);
                    self.tell("not drawn".into());
                }
                2 => self.change(),
                3 => self.change_times(0),
                // The phone is turned, say.
                4 => self.scroll = self.dice.below(3),
                _ => self.pass(&[50, 350, 699, 700]),
            }
        }
        self.tell("and goes".into());
        if self.dice.below(4) > 0 {
            self.draw();
        }
    }

    fn go(&mut self, delta: isize) {
        let len = self.list().len();
        self.mark = self.mark.go(delta, len);
        self.at = self.guard.step(self.at, delta, len);
        self.did(Did::Went(delta));
        self.tell(format!("{delta} rows on"));
    }

    fn page(&mut self, times: isize) {
        let len = self.list().len();
        let page = self.screens.last().map_or(1, |screen| screen.page);
        let delta = times * page as isize;
        self.mark = self.mark.go(delta, len);
        self.guard.paging();
        self.at = self.guard.step(self.at, delta, len);
        self.did(Did::Paged(times));
        self.tell(format!("a page of {delta} on"));
    }

    /// Nobody can know that somebody has come or gone whom the filter hid. Those who have the
    /// list before them as it is learn it now, with all others that they see.
    fn type_filter(&mut self) {
        let list = self.list();
        let on = self.mark.on(&list);
        for screen in &mut self.screens {
            if self.shown.of(&screen.known) == list {
                screen.known.clone_from(&self.all);
            }
        }
        let some: String = LETTERS.chars().filter(|_| self.dice.below(3) > 0).collect();
        self.shown.filter = self.dice.of(&[LETTERS, &some]).to_owned();
        let filter = self.shown.filter.clone();
        self.mark = after_typing(on, self.mark, &filter, &self.list());
        self.guard.narrowed();
        self.others = true;
        let Mark::At(row) = self.mark else {
            unreachable!("somebody is highlighted, or the first row of none");
        };
        self.at = row;
        self.tell(format!("typed {filter}"));
        for screen in &mut self.screens {
            let known = screen.known.clone();
            screen.did.push(Did::Typed(filter.clone(), known));
        }
    }

    /// Enter on the row that opens and closes others.
    fn toggle(&mut self) {
        if self.mark.on(&self.list()) != Some(TOGGLE) || !self.guard.key_counts() {
            return;
        }
        self.shown.open = !self.shown.open;
        self.guard.renumbered(self.at + 1);
        self.others = true;
        self.did(Did::Toggled);
        self.tell("opened or closed".into());
    }

    /// The screens that the user may still go by, the one before them last.
    fn may_go_by(&self) -> Vec<&Screen> {
        let fresh = |at: Duration| self.now - at < GUARD;
        let screens = self.screens.iter();
        screens
            .filter(|screen| screen.replaced.is_none_or(fresh))
            .collect()
    }

    /// A click on a line, which means who stood there on the screen, on any of those the user
    /// may go by. Where it is taken it acts at once, and highlights the row.
    fn click(&mut self) {
        let line = self.dice.below(WINDOW);
        let before_them = self.screens.last().and_then(|screen| screen.lines[line]);
        let Some((row, there)) = before_them.filter(|_| self.hidden.is_none()) else {
            return;
        };
        let list = self.list();
        let counts = self.guard.click_counts(row);
        let screens = self.may_go_by();
        let stood = screens.iter().filter_map(|screen| *screen.moved.get(line)?);
        let another = stood.into_iter().any(|who| who != there);
        if !counts {
            let own = |did: &Did| matches!(did, Did::Typed(..) | Did::Toggled);
            let own = |screen: &&Screen| screen.did.iter().any(own);
            // Nor is it told apart who has been away and is back.
            let away = |screen: &&Screen| {
                let stood = screen.lines[line].map(|(_, who)| who);
                screen.left.contains(there) || stood.is_some_and(|who| screen.left.contains(who))
            };
            let known = !self.changed && !screens.iter().any(own) && !screens.iter().any(away);
            self.taken[3] += usize::from(known);
            self.check(!known || another, "a click was refused for nothing");
            self.guard.refused();
            self.in_vain = Some(self.now);
            self.tell(format!("clicked on {there} in vain"));
            return;
        }
        self.taken[2] += 1;
        let before = self.back.as_ref().filter(|(_, at)| self.now - *at < GUARD);
        let before = before.and_then(|(lines, _)| lines[line]);
        self.taken[5] += usize::from(before.is_some_and(|who| who != there));
        let right = list.get(row) == Some(&there);
        self.check(right, "a click acts on a row that is not on the screen");
        self.check(!another, "a click acts where another one stood");
        if self.wrong.is_none() {
            self.mark = Mark::At(row);
            self.at = row;
            self.guard.chosen(row);
            self.in_vain = None;
            self.did(Did::Clicked(there, line));
            self.tell(format!("clicked on {there}"));
        }
    }

    /// Whom a key acts on now, and whom the user means.
    fn look(&mut self) {
        let list = self.list();
        let highlighted = self.guard.highlighted(self.at).map(Mark::At);
        let right = match self.mark {
            Mark::At(_) => highlighted == Some(self.mark),
            Mark::Gap(_) => highlighted.is_none(),
        };
        self.check(right, "the highlight is not where it has to be");
        let counts = self.guard.key_counts();
        let Some(entry) = self.mark.on(&list) else {
            self.check(!counts || list.is_empty(), "a key acts on nobody's row");
            return;
        };
        let screens = self.may_go_by();
        let meant: Vec<Meant> = screens.iter().filter_map(|screen| screen.meant()).collect();
        let vague = screens.len() != meant.len() || meant.iter().any(|meant| meant.vague);
        let agreed = meant.iter().all(|meant| meant.entry == Some(entry));
        let known = !vague && screens.len() < MOST;
        let elsewhere = self.in_vain.is_some_and(|at| self.now - at < GUARD);
        if counts {
            self.taken[0] += 1;
        } else {
            self.taken[1] += usize::from(known);
            self.taken[4] += usize::from(known && agreed && elsewhere);
        }
        self.check(!counts || agreed, "a key acts on somebody else");
        self.check(
            !counts || !elsewhere,
            "a key acts after a click on another one",
        );
        let right = counts || !agreed || !known || elsewhere;
        self.check(right, "a key was refused for nothing");
    }

    fn check(&mut self, right: bool, what: &'static str) {
        if !right {
            self.wrong.get_or_insert(what);
        }
    }

    /// What went wrong, and how it came to that; or else [`Self::taken`].
    fn play(mut self) -> Result<[usize; 6], String> {
        for _ in 0..MOVES {
            if self.covers && self.dice.below(6) == 0 {
                self.cover();
            }
            match self.dice.below(16) {
                0..4 => self.change(),
                4..7 => self.draw(),
                7 => self.pass(&[50, 350, 699, 700]),
                8..12 => {
                    let delta = self.dice.of(&[1, 1, 1, -1, -1, -1, 2, -2]);
                    self.go(delta);
                }
                12 => match self.dice.below(4) {
                    0 => self.go(ALL_THE_WAY),
                    1 => self.go(-ALL_THE_WAY),
                    2 => self.page(1),
                    _ => self.page(-1),
                },
                13 => match self.dice.below(3) {
                    0 => self.type_filter(),
                    1 => self.toggle(),
                    _ => self.scroll = self.dice.below(3),
                },
                _ => self.click(),
            }
            self.look();
            if let Some(what) = self.wrong {
                self.tell("and then".into());
                return Err(format!("{what}\n{}\n", self.story.join("\n")));
            }
        }
        Ok(self.taken)
    }
}

/// Plays a game for each of the seeds, with something that covers the list or without. Of those
/// that go wrong the first one is told.
fn play_all(seeds: impl Iterator<Item = u64>, covers: bool) {
    let mut taken = [0; 6];
    let mut wrong = Vec::new();
    let mut games = 0;
    for seed in seeds {
        games += 1;
        match Game::new(seed, covers).play() {
            Ok(more) => taken.iter_mut().zip(more).for_each(|(sum, n)| *sum += n),
            Err(story) => wrong.push((seed, story)),
        }
    }
    let seeds: Vec<u64> = wrong.iter().map(|(seed, _)| *seed).take(20).collect();
    let first = wrong.first().map_or("", |(_, story)| story);
    let how_many = wrong.len();
    assert!(
        wrong.is_empty(),
        "{how_many} of {games} went wrong, seeds {seeds:?}: {first}"
    );
    // It says something only where each came often enough.
    println!(
        "{games} games; keys taken and refused, clicks taken and refused, keys refused after a \
         click, clicks taken after a cover: {taken:?}"
    );
    let least = |at: usize| if at < 5 { games / 5 } else { games / 100 };
    let often = |(at, count): (usize, &usize)| *count > least(at) || (at == 5 && !covers);
    assert!(taken.iter().enumerate().all(often), "{taken:?}");
}

#[test]
fn a_key_or_a_click_acts_on_whom_the_user_means_whatever_changes_and_when() {
    play_all(0..GAMES, false);
}

#[test]
fn nor_does_it_matter_what_stands_over_the_list_meanwhile() {
    play_all(0..GAMES, true);
}

/// Games in which something went wrong once.
#[test]
fn a_game_that_has_gone_wrong_does_not_again() {
    let seeds = [
        5111, 5380, 5516, 5570, 5810, 6251, 6630, 7294, 9322, 9398, 10844, 17192, 19802, 19822,
        20018, 20241, 22218, 23420, 25648, 28080, 29810, 35102, 37763, 40847, 41035, 43776, 46724,
        51847, 53341, 54974, 61938, 65156, 68391, 71639, 74765, 78585, 79211, 80363, 99466, 565704,
    ];
    play_all(seeds.into_iter(), false);
    let seeds = [
        6, 12, 17, 45, 46, 53, 54, 62, 70, 76, 78, 80, 95, 99, 108, 109, 112, 119, 123, 145, 197,
        205, 238, 255, 261, 268, 292, 295, 301, 305, 326, 332, 336, 370, 371, 466, 539, 540, 554,
        569, 579, 596, 621, 639, 652, 657, 668, 721, 728, 769, 781, 952, 980, 1023, 1047, 1073,
        1170, 1388, 1393, 1409, 14333, 17289, 39650, 47166, 72087, 75086, 93895,
    ];
    play_all(seeds.into_iter(), true);
}
