//! What is being written in the composer, kept in the page's memory for the stopped page
//! (`unsent`, which offers it as "Copy unsent draft"), apart from the DOM so it is tested
//! natively. It is never stored and never logged.

use std::cell::RefCell;

use matrix_rat_engine::engine::MatrixEvent;

thread_local! {
    static WRITTEN: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Keeps `text`, the composer's, as what is being written; copied only when it changed.
pub fn mirror(text: &str) {
    WRITTEN.with(|written| {
        if let Ok(mut written) = written.try_borrow_mut()
            && written.as_str() != text
        {
            written.clear();
            written.push_str(text);
        }
    });
}

/// What is being written, as last kept.
pub fn text() -> String {
    WRITTEN
        .with(|written| written.try_borrow().ok().map(|written| written.clone()))
        .unwrap_or_default()
}

/// The session ended at `event`. What was being written belonged to it too: a page that
/// stops before the next look at the composer offers none of it. Unless the worker
/// stopped the page (`page::session_end_clears_unsent_draft`): then it is all the user
/// can take from it.
pub fn on_session_end(event: &MatrixEvent) {
    if crate::page::session_end_clears_unsent_draft(event) {
        mirror("");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page stopped by a worker that crashed or must start again still has what was
    /// being written to offer; a session that ended otherwise takes it with it.
    #[test]
    fn what_is_written_outlives_a_session_ended_by_its_worker_only() {
        for stops in [MatrixEvent::WorkerCrashed, MatrixEvent::WorkerNeedsRestart] {
            mirror("half a reply");
            on_session_end(&stops);
            assert_eq!(text(), "half a reply", "{stops:?}");
        }
        for ends in [
            MatrixEvent::LoggedOut,
            MatrixEvent::NeedLogin { reason: None },
        ] {
            mirror("half a reply");
            on_session_end(&ends);
            assert_eq!(text(), "", "{ends:?}");
        }
    }
}
