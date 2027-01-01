//! The two windows of a poll: the form that makes or changes one, and the one to vote in.
//!
//! What is sent from them is in `app/poll.rs`.

use crate::lineedit::LineEdit;

pub const MAX_POLL_ANSWERS: usize = 20;
pub const MIN_POLL_ANSWERS: usize = 2;
/// A question or an answer may be this long; a paste is cut there.
pub const POLL_TEXT_MAX_BYTES: usize = 500;

fn poll_field() -> LineEdit {
    LineEdit::new().with_max_bytes(POLL_TEXT_MAX_BYTES)
}

/// A poll form's question, answers, whether votes are shown while it is open, and
/// how many answers each voter may pick.
pub type ValidPoll = (String, Vec<String>, bool, u32);

/// Logical slots inside [`PollFormPopup`], matching Tab order top-to-bottom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PollFormSlot {
    Question,
    Answer(usize),
    AddAnswer,
    Kind,
    MaxSelections,
    Submit,
    Cancel,
}

/// Modal form for creating a new Matrix poll or editing an unvoted poll of ours.
#[derive(Clone)]
pub struct PollFormPopup {
    pub room_id: String,
    pub editing: Option<crate::model::ItemRef>,
    pub question: LineEdit,
    pub answers: Vec<LineEdit>,
    pub disclosed: bool,
    pub max_selections: usize,
    pub focus: usize,
    pub scroll: usize,
    pub error: Option<String>,
}

impl std::fmt::Debug for PollFormPopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PollFormPopup")
            .field("editing", &self.editing.is_some())
            .field("answers", &self.answers.len())
            .field("disclosed", &self.disclosed)
            .field("max_selections", &self.max_selections)
            .field("focus", &self.focus)
            .finish_non_exhaustive()
    }
}

impl PollFormPopup {
    pub fn create(room_id: String, initial_question: &str) -> Self {
        let mut question = poll_field();
        let initial = crate::text::sanitize_line(initial_question.trim());
        let focus = if initial.is_empty() { 0 } else { 1 };
        question.set(initial);
        Self {
            room_id,
            editing: None,
            question,
            answers: vec![poll_field(), poll_field()],
            disclosed: true,
            max_selections: 1,
            focus,
            scroll: 0,
            error: None,
        }
    }

    pub fn edit(
        room_id: String,
        target: crate::model::ItemRef,
        poll: &crate::model::PollInfo,
    ) -> Self {
        let mut question = poll_field();
        question.set(poll.question.clone());
        let mut answers: Vec<LineEdit> = poll
            .answers
            .iter()
            .take(MAX_POLL_ANSWERS)
            .map(|a| {
                let mut edit = poll_field();
                edit.set(a.text.clone());
                edit
            })
            .collect();
        while answers.len() < MIN_POLL_ANSWERS {
            answers.push(poll_field());
        }
        let max_selections = usize::try_from(poll.max_selections)
            .unwrap_or(1)
            .clamp(1, answers.len());
        Self {
            room_id,
            editing: Some(target),
            question,
            answers,
            disclosed: poll.disclosed,
            max_selections,
            focus: 0,
            scroll: 0,
            error: None,
        }
    }

    pub fn slots(&self) -> Vec<PollFormSlot> {
        let mut out = Vec::with_capacity(self.answers.len() + 6);
        out.push(PollFormSlot::Question);
        for i in 0..self.answers.len() {
            out.push(PollFormSlot::Answer(i));
        }
        if self.answers.len() < MAX_POLL_ANSWERS {
            out.push(PollFormSlot::AddAnswer);
        }
        out.push(PollFormSlot::Kind);
        out.push(PollFormSlot::MaxSelections);
        out.push(PollFormSlot::Submit);
        out.push(PollFormSlot::Cancel);
        out
    }

    pub fn current_slot(&self) -> PollFormSlot {
        let slots = self.slots();
        slots
            .get(self.focus.min(slots.len().saturating_sub(1)))
            .copied()
            .unwrap_or(PollFormSlot::Question)
    }

    pub fn step(&mut self, delta: isize) {
        let len = self.slots().len();
        if len == 0 {
            return;
        }
        self.focus = (self.focus as isize + delta).rem_euclid(len as isize) as usize;
    }

    pub fn add_answer(&mut self) -> bool {
        if self.answers.len() >= MAX_POLL_ANSWERS {
            return false;
        }
        let new_idx = self.answers.len();
        self.answers.push(poll_field());
        self.focus = 1 + new_idx;
        self.error = None;
        true
    }

    /// What has the focus keeps it, and is at another place now. If that was the answer itself, the one
    /// below it gets it.
    pub fn remove_answer(&mut self, index: usize) -> bool {
        if self.answers.len() <= MIN_POLL_ANSWERS || index >= self.answers.len() {
            return false;
        }
        let focused = match self.slots().get(self.focus) {
            Some(PollFormSlot::Answer(at)) if *at > index => Some(PollFormSlot::Answer(at - 1)),
            Some(PollFormSlot::Answer(at)) if *at == index => None,
            other => other.copied(),
        };
        self.answers.remove(index);
        self.max_selections = self.max_selections.clamp(1, self.answers.len());
        let slots = self.slots();
        let moved = focused.and_then(|slot| slots.iter().position(|other| *other == slot));
        self.focus = moved
            .unwrap_or(self.focus)
            .min(slots.len().saturating_sub(1));
        self.error = None;
        true
    }

    pub fn flip_kind(&mut self) {
        self.disclosed = !self.disclosed;
        self.error = None;
    }

    pub fn step_max(&mut self, delta: i8) {
        let limit = self.answers.len().max(1);
        if delta < 0 {
            self.max_selections = self.max_selections.saturating_sub(1).max(1);
        } else if delta > 0 {
            self.max_selections = (self.max_selections + 1).min(limit);
        }
        self.error = None;
    }

    pub fn validated(&self) -> Result<ValidPoll, (usize, String)> {
        let question = crate::text::sanitize_line(self.question.trim());
        if question.is_empty() {
            return Err((0, "Enter a poll question".to_owned()));
        }
        let mut answers = Vec::new();
        let mut first_empty = None;
        for (i, field) in self.answers.iter().enumerate() {
            let clean = crate::text::sanitize_line(field.trim());
            if clean.is_empty() {
                first_empty.get_or_insert(i);
            } else {
                answers.push(clean);
            }
        }
        if answers.len() < MIN_POLL_ANSWERS {
            let slot = first_empty.map_or(1, |i| 1 + i);
            return Err((slot, "Enter at least two answers".to_owned()));
        }
        let max_sel = (self.max_selections.clamp(1, answers.len())) as u32;
        Ok((question, answers, self.disclosed, max_sel))
    }
}

/// Modal chooser for voting or changing your vote in a Matrix poll.
#[derive(Clone)]
pub struct PollVotePopup {
    pub room_id: String,
    pub poll_event_id: String,
    pub question: String,
    pub disclosed: bool,
    pub max_selections: u64,
    pub answers: Vec<crate::model::PollAnswer>,
    pub selected_ids: Vec<String>,
    pub cursor: usize,
    pub total_voters: u32,
    pub ended: bool,
    pub scroll: usize,
    pub error: Option<String>,
}

impl std::fmt::Debug for PollVotePopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PollVotePopup")
            .field("disclosed", &self.disclosed)
            .field("max_selections", &self.max_selections)
            .field("answers", &self.answers.len())
            .field("ended", &self.ended)
            .finish_non_exhaustive()
    }
}

impl PollVotePopup {
    pub fn from_poll(
        room_id: String,
        poll_event_id: String,
        poll: &crate::model::PollInfo,
    ) -> Self {
        let selected_ids = poll.own_selection_ids();
        let cursor = poll.answers.iter().position(|a| a.own).unwrap_or(0);
        Self {
            room_id,
            poll_event_id,
            question: poll.question.clone(),
            disclosed: poll.disclosed,
            max_selections: poll.max_selections,
            answers: poll.answers.clone(),
            selected_ids,
            cursor,
            total_voters: poll.total_voters,
            ended: poll.ended,
            scroll: 0,
            error: None,
        }
    }

    pub fn shows_counts(&self) -> bool {
        self.disclosed || self.ended
    }

    pub fn is_multi(&self) -> bool {
        self.max_selections > 1
    }

    pub fn effective_max(&self) -> usize {
        if self.answers.is_empty() {
            return 0;
        }
        usize::try_from(self.max_selections)
            .unwrap_or(self.answers.len())
            .clamp(1, self.answers.len())
    }

    pub fn is_selected(&self, id: &str) -> bool {
        self.selected_ids.iter().any(|s| s == id)
    }

    pub fn step(&mut self, delta: isize) {
        if self.answers.is_empty() {
            return;
        }
        let max = self.answers.len() - 1;
        self.cursor = (self.cursor as isize + delta).clamp(0, max as isize) as usize;
        self.error = None;
    }

    pub fn toggle_at(&mut self, index: usize) {
        let Some(answer) = self.answers.get(index) else {
            return;
        };
        let id = answer.id.clone();
        self.error = None;
        if !self.is_multi() {
            if self.is_selected(&id) {
                self.selected_ids.clear();
            } else {
                self.selected_ids = vec![id];
            }
            return;
        }
        if let Some(pos) = self.selected_ids.iter().position(|s| s == &id) {
            self.selected_ids.remove(pos);
            return;
        }
        let cap = self.effective_max();
        if self.selected_ids.len() >= cap {
            self.error = Some(format!("Choose at most {cap} answers"));
            return;
        }
        self.selected_ids.push(id);
    }

    pub fn ordered_selection(&self) -> Vec<String> {
        self.answers
            .iter()
            .filter(|a| self.is_selected(&a.id))
            .map(|a| a.id.clone())
            .collect()
    }
}
