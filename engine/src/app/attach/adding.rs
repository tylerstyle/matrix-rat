//! Files that join those waiting in the composer, and leave them again: picked in the browser, dropped,
//! or pasted as paths or a picture. The typed `/upload` command is in `upload_command.rs`.

use super::{BROWSER_MAX_PENDING_BYTES, Scope};
use crate::action::Pane;
use crate::app::{App, ComposeMode};
use crate::upload::{self, Chosen, Source};

impl App {
    /// Whether files can be attached here; says why not.
    pub(in crate::app) fn can_attach(&mut self) -> bool {
        if matches!(self.compose_mode, ComposeMode::Edit(_)) {
            self.show_toast("Finish editing before attaching a file");
            false
        } else if let Some(hint) = self
            .room()
            .filter(|room| room.is_pending())
            .map(|room| room.kind.pending_hint())
        {
            self.show_toast(hint);
            false
        } else {
            self.room().is_some()
        }
    }

    /// Adds files to the open room's waiting ones and returns how many were taken.
    /// A refusal is explained.
    pub(in crate::app) fn attach_files(&mut self, files: Vec<Chosen>) -> usize {
        let Some(scope) = self.attach_scope() else {
            return 0;
        };
        let taken = self.attach_files_to(&scope, files);
        if taken > 0 {
            self.fs_queries.pending_send = None;
            self.set_focus(Pane::Composer);
        }
        taken
    }

    /// [`Self::attach_files`] for any conversation, open or not; what is on screen stays.
    pub(in crate::app) fn attach_files_to(&mut self, scope: &Scope, files: Vec<Chosen>) -> usize {
        let mut taken = 0;
        let mut refusal = None;
        let mut videos = Vec::new();
        let mut in_memory = if self.platform.is_browser() {
            self.pending_browser_bytes()
        } else {
            0
        };
        for file in files {
            let too_large = self.size_refusal(&file.name, file.size);
            let bytes_len = match &file.source {
                Source::Bytes { data, .. } => Some(data.len() as u64),
                Source::Path(_) | Source::Picked(_) => None,
            };
            let waiting = self.attach.pending.entry(scope.clone()).or_default();
            // The same file (including when the second pick spilled past the in-memory
            // batch budget to `Source::Picked`), or a video converted from it.
            let converted = &self.attach.converted;
            let same = |other: &Chosen| {
                other.source == file.source
                    || same_picked_attachment(other, &file)
                    || converted.iter().any(|kept| kept.made_of(other, &file))
            };
            if waiting.iter().any(same) {
                refusal = Some(format!("{} is already attached", file.name));
            } else if let Some(reason) = too_large {
                refusal = Some(reason);
            } else if self.platform.is_browser()
                && let Some(len) = bytes_len
                && in_memory.saturating_add(len) > BROWSER_MAX_PENDING_BYTES
            {
                refusal =
                    Some("Too many files waiting in memory — send or remove some first".to_owned());
            } else {
                if let Some(len) = bytes_len {
                    in_memory = in_memory.saturating_add(len);
                }
                if let Some(path) = file.path() {
                    videos.push((path.to_owned(), file.name.clone()));
                }
                waiting.push(file);
                taken += 1;
            }
        }
        if taken > 0 {
            self.attach.leaving_anyway = false;
        }
        for (path, name) in videos {
            self.look_at_video(scope, path, name);
        }
        if let Some(reason) = refusal {
            self.show_toast(reason);
        }
        taken
    }

    /// A paste that is nothing but the paths of existing files (what a terminal types
    /// when files are dropped on it) attaches them. False: it is plain text (or handled
    /// synchronously without touching the filesystem).
    ///
    /// Path-like pastes are inserted into the active input immediately so
    /// typing right after a non-existent path, pasting two paths quickly, or hitting a
    /// hung/busy disk check never drops the user's pasted text. If the async check finds
    /// local files and the pasted text is still intact, it swaps the text for attachments.
    pub(in crate::app) fn attach_pasted(&mut self, text: &str, first_line: &str) -> bool {
        // In the browser no pasted text names a file: files come through `on_files`.
        if self.platform.is_browser() {
            return false;
        }
        // Where no file can be attached (an edit, an invitation or pending knock), a path is text.
        let pending = self.room().is_none_or(|room| room.is_pending());
        if pending || matches!(self.compose_mode, ComposeMode::Edit(_)) {
            return false;
        }
        // Fast syntactic check (zero filesystem I/O): ordinary prose/URLs paste immediately.
        if !upload::looks_like_dropped_paths(text) {
            return false;
        }
        let original_focus = self.focus;
        let pre_paste_sidebar_cursor = self.sidebar.cursor;
        let (pre_paste_text, expected_after_paste, inserted_text) = match original_focus {
            Pane::Sidebar => {
                let before = self.sidebar.filter.as_str().to_owned();
                // (Not by `edit_line`: if these are files the text goes out again, and whether
                // the filter was opened to type into must be as before.)
                if self.sidebar.filter.paste(first_line).changed() {
                    self.sidebar.cursor = 0;
                    self.sidebar.reveal_cursor = true;
                }
                let after = self.sidebar.filter.as_str().to_owned();
                let inserted = after
                    .strip_prefix(&before)
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| first_line.to_owned());
                (before, after, inserted)
            }
            Pane::Timeline | Pane::Composer => {
                let before = self.composer.text().to_owned();
                self.set_focus(Pane::Composer);
                self.insert_composer_text(text);
                self.allow_text_edit_reopen_completion();
                let after = self.composer.text().to_owned();
                let inserted = after
                    .strip_prefix(&before)
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| text.to_owned());
                (before, after, inserted)
            }
        };
        let id = self.fs_queries.alloc_id();
        self.fs_queries.paste_paths = Some(crate::app::fs_query::PendingPastePaths {
            id,
            started_at: crate::time::Instant::now(),
            focus: original_focus,
            scope: self.attach_scope(),
            pre_paste_text,
            expected_after_paste,
            inserted_text,
            pre_paste_sidebar_cursor,
        });
        self.dispatch_fs_query(crate::app::fs_query::FsQuery {
            id,
            kind: crate::app::fs_query::FsQueryKind::PastePaths {
                text: text.to_owned(),
                first_line: first_line.to_owned(),
            },
        });
        true
    }

    pub(in crate::app) fn finish_paste_paths(
        &mut self,
        id: u64,
        _text: &str,
        _first_line: &str,
        dropped: Option<Vec<Result<Chosen, String>>>,
    ) {
        if self
            .fs_queries
            .paste_paths
            .as_ref()
            .is_none_or(|pending| pending.id != id)
        {
            return;
        }
        let Some(pending) = self.fs_queries.paste_paths.take() else {
            return;
        };
        let Some(results) = dropped else {
            // Not existing local files: the pasted text is already in the input.
            self.dirty = true;
            return;
        };
        let room_pending = self.room().is_none_or(|room| room.is_pending());
        if room_pending
            || matches!(self.compose_mode, ComposeMode::Edit(_))
            || self.attach_scope() != pending.scope
        {
            self.dirty = true;
            return;
        }
        // Only swap the pasted text for attachments if the text is still untouched at the
        // tail (or matches the exact post-paste snapshot). If the user typed after it, keep
        // their text untouched.
        let swapped = match pending.focus {
            Pane::Sidebar => {
                if self.sidebar.filter.as_str() == pending.expected_after_paste {
                    self.sidebar.filter.set(&pending.pre_paste_text);
                    self.sidebar.cursor = pending.pre_paste_sidebar_cursor;
                    true
                } else if !pending.inserted_text.is_empty()
                    && let Some(prefix) = self
                        .sidebar
                        .filter
                        .as_str()
                        .strip_suffix(&pending.inserted_text)
                {
                    let kept = prefix.to_owned();
                    self.sidebar.filter.set(&kept);
                    true
                } else {
                    false
                }
            }
            Pane::Timeline | Pane::Composer => {
                if self.composer.text() == pending.expected_after_paste {
                    self.composer.set_text(&pending.pre_paste_text);
                    true
                } else if !pending.inserted_text.is_empty()
                    && let Some(prefix) = self.composer.text().strip_suffix(&pending.inserted_text)
                {
                    let kept = prefix.to_owned();
                    self.composer.set_text(&kept);
                    true
                } else {
                    false
                }
            }
        };
        if !swapped {
            self.dirty = true;
            return;
        }
        let mut files = Vec::new();
        for result in results {
            match result {
                Ok(file) => files.push(file),
                // It is a file, so it is not typed out as text either.
                Err(reason) => self.show_toast(reason),
            }
        }
        // A drop answers an `/upload` command that was being typed.
        if self.attach_files(files) > 0 && upload::command_argument(self.composer.text()).is_some()
        {
            self.restore_draft();
        }
        self.dirty = true;
    }

    pub(in crate::app) fn remove_attachment(&mut self, index: usize) {
        if let Some(scope) = self.attach_scope()
            && let Some(waiting) = self.attach.pending.get_mut(&scope)
            && index < waiting.len()
        {
            let removed = waiting.remove(index);
            self.fs_queries.pending_send = None;
            self.stop_draft_audio_for(&crate::app::voice::DraftKey::from_source(&removed.source));
            self.sweep_attachments();
        }
    }

    /// Forgets the waiting files of the open conversation, and a draft put aside for
    /// an `/upload` command there. False if there was neither. Files that came back in this
    /// very moment were not meant, and stay.
    pub(in crate::app) fn clear_attachments(&mut self) -> bool {
        let Some(scope) = self.attach_scope() else {
            return false;
        };
        let had_draft = self.attach.stash.remove(&scope).is_some();
        let mut waiting = self.attach.pending.remove(&scope).unwrap_or_default();
        let had = waiting.len();
        let back = self.files_back_unseen().unwrap_or_default();
        waiting.retain(|file| back.contains(&file.source));
        let removed = waiting.len() < had;
        if !waiting.is_empty() {
            self.attach.pending.insert(scope, waiting);
        }
        if removed {
            self.fs_queries.pending_send = None;
            self.stop_draft_audio();
        }
        self.sweep_attachments();
        had_draft || had > 0
    }
}

/// Catches duplicate browser picks even when one or both copies spilled past the in-memory
/// batch budget to `Source::Picked` (`H3-8`).
fn same_picked_attachment(a: &Chosen, b: &Chosen) -> bool {
    if a.name != b.name || a.size != b.size {
        return false;
    }
    match (&a.source, &b.source) {
        (Source::Picked(pa), Source::Picked(pb)) => pa.last_modified() == pb.last_modified(),
        (Source::Picked(_), Source::Bytes { .. }) | (Source::Bytes { .. }, Source::Picked(_)) => {
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests;
