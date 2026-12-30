//! What the user does: types, sends, takes back, runs commands, and opens conversations. With each step
//! it is written down what is to become of every word.

use std::collections::HashSet;
use std::time::Duration;

use super::{Fate, OF_BOB, ROOMS, World, words_of};
use crate::action::{Action, Pane};
use crate::app::drafts::aside::is_slash_command;
use crate::app::drafts::{App, ComposeMode, Scope, starts_with_slash};
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::{ManageEvent, MatrixEvent};
use crate::modal::Modal;
use crate::model::{ItemRef, Message};

impl World {
    pub(super) fn key(&mut self, code: KeyCode, mods: KeyModifiers) {
        self.app
            .on_event(InputEvent::Key(KeyEvent::new(code, mods)));
        self.drain();
    }

    pub(super) fn type_text(&mut self, text: &str) {
        for c in text.chars() {
            if self.field {
                let mut text = self.app.composer.text().to_owned();
                let at = self.app.composer.cursor();
                text.insert(at, c);
                let cursor = at + c.len_utf8();
                self.app.on_event(InputEvent::Edit { text, cursor });
                self.drain();
            } else {
                self.key(KeyCode::Char(c), KeyModifiers::NONE);
            }
        }
    }

    fn perform(&mut self, action: Action) {
        self.app.perform(action);
        // (As after every click and key: `App::on_event`.)
        self.app.note_draft();
        self.drain();
    }

    /// What is in the composer is the user's from now on, also where the drafts file, which
    /// was not read yet, has something newer.
    pub(super) fn see(&mut self) {
        let text = self.app.composer.text();
        if text.contains(OF_BOB) {
            self.fail("another account's draft is shown");
        }
        if let Some(word) = words_of(text).find(|word| !self.words.contains_key(*word)) {
            self.fail(&format!("{word} is there, and was never written"));
        }
        for word in words_of(self.app.composer.text()) {
            let fate = &mut self.words.get_mut(word).expect("a word").1;
            if *fate == Fate::Replaced {
                *fate = Fate::Open;
            }
            self.in_view.insert(word.to_owned());
        }
    }

    pub(super) fn editing(&self) -> bool {
        matches!(self.app.compose_mode, ComposeMode::Edit(_))
    }

    /// A word into the composer: one that is no draft if an edit or a command is there, unless
    /// it goes below the command.
    pub(super) fn type_word(&mut self) {
        let Some(scope) = self.app.attach_scope() else {
            return;
        };
        self.perform(Action::Focus(Pane::Composer));
        let before = self.app.composer.text().to_owned();
        let text = before.as_str();
        let below = !text.is_empty() && self.dice.one_in(4) && !self.editing();
        let elsewhere = self.editing() || is_slash_command(text) && !below;
        let n = self.words.len();
        let word = format!("{}{n}", if elsewhere { 'c' } else { 'w' });
        if below {
            self.perform(Action::Newline);
            self.perform(Action::Newline);
        } else if !text.is_empty() && !text.ends_with(char::is_whitespace) {
            self.type_text(" ");
        }
        self.type_text(&word);
        if self.dice.one_in(3) {
            self.type_text(" ");
        }
        self.written(&scope, &before, &[word]);
    }

    /// Two paragraphs from the clipboard, or one.
    fn paste(&mut self) {
        let Some(scope) = self.app.attach_scope() else {
            return;
        };
        self.perform(Action::Focus(Pane::Composer));
        let before = self.app.composer.text().to_owned();
        let n = self.words.len();
        let below = self.dice.one_in(2);
        let between = if below { "\n\n" } else { " " };
        let elsewhere = self.editing() || is_slash_command(&before) && !below;
        let kind = if elsewhere { 'c' } else { 'w' };
        let words = [format!("{kind}{n}"), format!("{kind}{}", n + 1)];
        if !before.is_empty() && !before.ends_with(char::is_whitespace) {
            self.type_text(" ");
        }
        self.app.on_event(InputEvent::Paste(words.join(between)));
        self.drain();
        self.written(&scope, &before, &words);
    }

    /// `words` were written into the composer, where `before` was.
    fn written(&mut self, scope: &Scope, before: &str, words: &[String]) {
        for word in words {
            // (Where the app has just moved the keys, nothing is typed.)
            let mut there = self.app.composer.text().split_whitespace();
            let there = there.any(|there| there == word);
            self.steps.push(format!("  {word} there: {there}"));
            if there && word.starts_with('w') {
                self.in_view.insert(word.clone());
                self.words
                    .insert(word.clone(), (scope.clone(), Fate::Written));
            }
        }
        if self.app.composer.text() != before {
            self.see();
            self.beside_what_came_back(scope, &[]);
        }
        self.part_of_a_command();
    }

    /// What is in the composer is no draft if it is a command now.
    fn part_of_a_command(&mut self) {
        if !self.editing() && is_slash_command(self.app.composer.text()) {
            for word in words_of(self.app.composer.text()) {
                self.words.get_mut(word).expect("a word").1 = Fate::Open;
            }
        }
    }

    /// The last word is taken away again, or a command from its beginning: so much of it, or
    /// it all, that it is none any more.
    fn take_back(&mut self) {
        if self.app.attach_scope().is_none() {
            return;
        }
        self.perform(Action::Focus(Pane::Composer));
        let text = self.app.composer.text().to_owned();
        // (What came by itself in this moment is not meant.)
        if !words_of(&text).all(|word| self.in_view.contains(word)) {
            return;
        }
        let command = !self.editing() && starts_with_slash(&text);
        let gone = if command && self.dice.one_in(2) {
            for _ in text.chars() {
                self.key(KeyCode::Left, KeyModifiers::NONE);
            }
            let front = text.split("\n\n").next().unwrap_or_default();
            let front = match self.dice.below(3) {
                0 => 1,
                1 => front.len(),
                _ => (front.len() + 2).min(text.len()),
            };
            for _ in 0..front {
                self.key(KeyCode::Delete, KeyModifiers::NONE);
            }
            for _ in text.chars() {
                self.key(KeyCode::Right, KeyModifiers::NONE);
            }
            text[..front].to_owned()
        } else {
            let left = text.trim_end();
            let left = left.rfind(char::is_whitespace).map_or(0, |at| at + 1);
            // Maybe with the line breaks before it.
            let left = match self.dice.one_in(2) {
                true => text[..left].trim_end().len(),
                false => left,
            };
            for _ in text.chars() {
                self.key(KeyCode::Right, KeyModifiers::NONE);
            }
            for _ in left..text.len() {
                self.key(KeyCode::Backspace, KeyModifiers::NONE);
            }
            text[left..].to_owned()
        };
        self.steps.push(format!("  {gone:?} is taken away"));
        let there: HashSet<&str> = words_of(self.app.composer.text()).collect();
        let gone = words_of(&gone).filter(|word| !there.contains(word));
        let gone: Vec<String> = gone.map(str::to_owned).collect();
        self.given_up(&gone, Fate::Deleted);
        self.part_of_a_command();
    }

    /// The words in the composer, or waiting there for a command, that `what` takes away.
    /// (None if it goes to another conversation, as Enter does in the list of rooms: what was
    /// in this one waits there.)
    fn taken_by(&mut self, what: impl FnOnce(&mut Self)) -> Vec<String> {
        let there = |app: &App| {
            let waits = app.attach_scope().map_or_else(String::new, |scope| {
                let aside = app.drafts.aside.get(&scope);
                let aside = aside.map_or("", |aside| aside.text.as_str());
                crate::app::drafts::above(aside, app.attach.stashed(&scope))
            });
            crate::app::drafts::above(&waits, app.composer.text())
        };
        let place = self.app.attach_scope();
        let before = there(&self.app);
        what(self);
        if self.app.attach_scope() != place {
            return Vec::new();
        }
        let after = there(&self.app);
        let after: HashSet<&str> = words_of(&after).collect();
        words_of(&before)
            .filter(|word| !after.contains(word))
            .map(str::to_owned)
            .collect()
    }

    pub(super) fn enter(&mut self) {
        // (Also one with a text below it, or a stored draft above that has just come.)
        let text = self.app.composer.text();
        let above = self.app.unseen_draft_in_composer().unwrap_or_default();
        let command = starts_with_slash(text) || starts_with_slash(&text[above.len()..]);
        let command = command && !self.editing();
        let taken = self.taken_by(|world| world.key(KeyCode::Enter, KeyModifiers::NONE));
        self.app.modal = None;
        if command {
            self.given_up(&taken, Fate::Open);
            self.part_of_a_command();
        }
    }

    pub(super) fn ctrl_c(&mut self) {
        let control = KeyModifiers::CONTROL;
        let edit = self.editing();
        let taken = self.taken_by(|world| world.key(KeyCode::Char('c'), control));
        if !edit {
            self.given_up(&taken, Fate::Deleted);
        }
    }

    fn given_up(&mut self, words: &[String], fate: Fate) {
        for word in words {
            if !self.in_view.contains(word) {
                self.fail(&format!("{word} was deleted and never in view"));
            }
            self.words.get_mut(word).expect("a word").1 = fate;
        }
        if let Some(scope) = self.app.attach_scope() {
            self.beside_what_came_back(&scope, words);
        }
        self.one_of_two(words);
    }

    /// The open conversation has messages, one of them the user's.
    fn messages(&mut self) -> bool {
        if self.app.thread_open() {
            return false;
        }
        let Some(open) = self.app.open_index() else {
            return false;
        };
        let message = |n: usize, own: bool| Message {
            id: n.to_string(),
            item: Some(ItemRef::Event(format!("$e{n}"))),
            sender: if own { "me" } else { "ann" }.to_owned(),
            body: format!("line {n}"),
            own,
            ..Message::default()
        };
        self.app.rooms[open].messages = vec![message(0, false), message(1, true)];
        true
    }

    pub(super) fn open(&mut self, scope: &Scope) -> bool {
        let Some(at) = self.app.rooms.iter().position(|room| room.id == scope.0) else {
            return false;
        };
        self.perform(Action::OpenRoom(at));
        if scope.1.is_some() && self.messages() {
            self.app.open_thread(0);
        }
        self.app.note_draft();
        self.drain();
        self.see();
        self.app.attach_scope().as_ref() == Some(scope)
    }

    /// The user writes and sends what they have written there once before, and have not seen
    /// yet: it is the stored draft, or in the drafts file.
    fn send_again(&mut self) {
        let Some(scope) = self.app.attach_scope() else {
            return;
        };
        let file = self.file.iter().flat_map(|file| &file.drafts);
        let file = file.filter(|it| (&it.room_id, &it.thread) == (&scope.0, &scope.1));
        let there = self.store.get(&scope).into_iter();
        let there = there.chain(file.map(|it| &it.text));
        let word = there
            .map(|text| text.trim())
            .find(|text| self.words.contains_key(*text) && !self.in_view.contains(*text));
        let normal = self.app.compose_mode == ComposeMode::Normal;
        let Some(word) = word.map(str::to_owned) else {
            return;
        };
        let empty = self.app.composer.text().is_empty() && self.app.draft_text(&scope).is_empty();
        if !normal || !empty || self.twice.contains(&word) {
            return;
        }
        self.perform(Action::Focus(Pane::Composer));
        self.type_text(&word);
        if self.app.composer.text() != word {
            return;
        }
        self.steps.push(format!("  {word}"));
        self.words.get_mut(&word).expect("a word").1 = Fate::Open;
        self.may_double.insert(word.clone());
        self.may_return.insert(word.clone());
        self.in_view.insert(word.clone());
        self.twice.insert(word.clone());
        self.key(KeyCode::Enter, KeyModifiers::NONE);
        if self.app.composer.text() != word {
            // It went. What is there as well has still not been seen.
            self.in_view.remove(&word);
        }
    }

    /// The user writes, and does not send, what waits there and they have not seen yet, or the
    /// last of it: they had written it before the session ended, and miss it.
    pub(super) fn write_again(&mut self) {
        let Some(scope) = self.app.attach_scope() else {
            return;
        };
        let there = self.store.get(&scope).cloned().unwrap_or_default();
        let unseen = |word: &str| !self.in_view.contains(word) && !self.twice.contains(word);
        let normal = self.app.compose_mode == ComposeMode::Normal;
        let empty = self.app.composer.text().is_empty() && self.app.draft_text(&scope).is_empty();
        if !normal || !empty || there.is_empty() || !words_of(&there).all(unseen) {
            return;
        }
        let last = there.rsplit("\n\n").next().unwrap_or_default().to_owned();
        let text = if self.waiting_rolls(2) { there } else { last };
        self.perform(Action::Focus(Pane::Composer));
        self.app.on_event(InputEvent::Paste(text.clone()));
        self.drain();
        self.steps.push(format!("  {text:?}"));
        if !self.app.composer.text().contains(&text) {
            return;
        }
        for word in words_of(&text) {
            let fate = &mut self.words.get_mut(word).expect("a word").1;
            if *fate == Fate::Replaced {
                *fate = Fate::Open;
            }
            for words in [
                &mut self.may_double,
                &mut self.may_return,
                &mut self.in_view,
                &mut self.twice,
            ] {
                words.insert(word.to_owned());
            }
        }
        if self.waiting_rolls(2) {
            self.app.save_idle_draft(Duration::ZERO);
            self.drain();
        }
    }

    /// The chat with somebody is there already: it opens with what was begun.
    fn begin_a_chat(&mut self) {
        let at = self.dice.below(ROOMS.len());
        let scope = (ROOMS[at].to_owned(), None);
        if !self.app.worker_live() || !self.app.rooms.iter().any(|room| room.id == scope.0) {
            return;
        }
        let direct = crate::manage::Click::Stage(crate::manage::Stage::Direct);
        self.perform(Action::Manage(direct));
        self.type_text("@ann:x");
        self.key(KeyCode::Enter, KeyModifiers::NONE);
        let word = format!("w{}", self.words.len());
        self.type_text(&word);
        // (Where the app has just moved the keys, nothing is typed.)
        if !matches!(&self.app.modal, Some(Modal::New(popup)) if popup.message == word) {
            self.app.modal = None;
            return;
        }
        self.words
            .insert(word.clone(), (scope.clone(), Fate::Written));
        self.app.on_matrix(MatrixEvent::Manage(ManageEvent::Opened {
            request: self.app.manage.requests_for_test(),
            result: Ok(scope.0),
        }));
        self.drain();
        self.app.modal = None;
        self.steps.push(format!("  {word} in {}", ROOMS[at]));
        self.in_view.insert(word);
        self.beside_what_came_back(&(ROOMS[at].to_owned(), None), &[]);
        // An Enter within a second is still for the window.
        self.app.time_passes(Duration::from_secs(1));
    }

    pub(super) fn user(&mut self) {
        let empty = self.app.composer.text().is_empty();
        let step = match empty && self.commands_often && self.dice.one_in(3) {
            _ if self.waiting_rolls(6) => 30,
            true => 15,
            false => self.dice.below(30),
        };
        let said = match step {
            0..6 => "type a word",
            6..9 => "look",
            9..11 => "Enter",
            11..14 => "open a conversation",
            14 => "edit",
            15 | 16 => "command",
            17 => "Ctrl-C",
            18 => "Esc",
            19 => "reply",
            20 => "a message begun in the New chat window",
            21 | 22 => "Alt-A",
            23 | 24 => "paste",
            25 | 26 => "take the last word back, or the command",
            27 | 28 => "send what is there already",
            30 => "write what waits there",
            _ => "stored after a second",
        };
        self.steps.push(said.to_owned());
        let place = self.app.attach_scope();
        let before = self.drafts();
        match step {
            0..6 => self.type_word(),
            6..9 => self.time_passes(),
            9..11 => self.enter(),
            11..14 => {
                let at = self.dice.below(3);
                let scope = &Self::scopes()[at];
                let there = self.open(scope);
                self.steps.push(format!("  {scope:?} there: {there}"));
            }
            14 => {
                if self.messages() {
                    self.app.timeline.selected = Some(1);
                    self.perform(Action::Edit);
                }
            }
            15 | 16 => {
                let text = self.app.composer.text();
                if self.app.attach_scope().is_some() && !self.editing() && !is_slash_command(text) {
                    // (The last one may also be what became of another command.)
                    let command = ["/poll ", "/me ", "/upload "][self.dice.below(3)];
                    self.app.stash_draft_for_command(command);
                    self.type_word();
                }
            }
            17 => self.ctrl_c(),
            18 => {
                let command = is_slash_command(self.app.composer.text()) && !self.editing();
                let taken = self.taken_by(|world| world.key(KeyCode::Esc, KeyModifiers::NONE));
                if command && self.app.attach_scope().is_some() {
                    self.given_up(&taken, Fate::Open);
                }
            }
            19 => {
                if self.messages() {
                    self.app.timeline.selected = Some(0);
                    self.perform(Action::Reply);
                }
            }
            20 => self.begin_a_chat(),
            21 | 22 => {
                let edit = self.editing();
                self.perform(Action::Attach);
                if !edit && self.app.attach_scope().is_some() && self.dice.one_in(2) {
                    self.type_word();
                }
            }
            23 | 24 => self.paste(),
            25 | 26 => self.take_back(),
            27 | 28 => self.send_again(),
            30 => self.write_again(),
            _ => {
                self.app.save_idle_draft(Duration::ZERO);
                self.drain();
            }
        }
        // (Looking and going elsewhere change nothing, but let in what comes by itself.)
        if !(6..9).contains(&step) && !(11..14).contains(&step) {
            self.changed_since(before);
        }
        let now = self.app.attach_scope();
        if now != place {
            if let Some(now) = &now
                && self.app.composer.text().trim().is_empty()
                && !self.app.draft_text(now).is_empty()
            {
                self.fail("a draft is hidden behind an empty message box");
            }
            if step != 20 {
                // The user went there. (The chat opens by itself: what is in it is new to them.)
                self.see();
            }
        }
    }
}
