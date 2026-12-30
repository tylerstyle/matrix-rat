//! Looking for people in the server's directory, while somebody types a name to invite or to write
//! to. Who is ignored is left out. Rooms are looked for in `matrix/directory.rs`, messages in
//! `matrix/search.rs`.

use std::time::Duration;

use matrix_sdk::Client;
use tokio::sync::watch;

use super::ignored::{IgnoredSet, is_ignored_in};
use super::safe_mxc;
use crate::matrix::answer::answer_within;
use crate::matrix::{MatrixEvent, UserMatch};
use crate::rt::{self, JoinHandle};
use crate::text::{is_blank, sanitize_line};

const USER_SEARCH_LIMIT: u64 = 10;

pub(in crate::matrix) struct UserSearcher {
    client: Client,
    events: crate::matrix::MatrixEventTx,
    ignored: watch::Receiver<IgnoredSet>,
    task: Option<JoinHandle<()>>,
    /// How long a search may take: the popup says "Searching…" until it is answered,
    /// and the browser's SDK bounds no request.
    budget: Duration,
}

impl UserSearcher {
    pub(in crate::matrix) fn new(
        client: Client,
        events: crate::matrix::MatrixEventTx,
        ignored: watch::Receiver<IgnoredSet>,
    ) -> Self {
        Self {
            client,
            events,
            ignored,
            task: None,
            budget: crate::matrix::requests::STEP,
        }
    }

    pub(in crate::matrix) fn start(&mut self, generation: u64, query: String) {
        self.cancel();
        let trimmed = query.trim().to_owned();
        if trimmed.is_empty() {
            let _ = self.events.send(MatrixEvent::UserSearchResults {
                generation,
                results: Vec::new(),
                more: false,
            });
            return;
        }
        let client = self.client.clone();
        let ignored = self.ignored.clone();
        let search = async move {
            let response = match client.search_users(&trimmed, USER_SEARCH_LIMIT).await {
                Ok(response) => response,
                Err(err) => {
                    // User directory may be disabled on the homeserver; degrade silently.
                    tracing::debug!(why = %crate::logsafe::kind(&err), generation, "user directory search failed");
                    return (Vec::new(), false);
                }
            };
            // By what the server gave, not by what is left of it below: it was asked for no
            // more than that. (Some servers fill the list and do not say that it was cut.)
            let more = response.limited || response.results.len() as u64 >= USER_SEARCH_LIMIT;
            let results = response
                .results
                .into_iter()
                .filter(|user| !is_ignored_in(&ignored, &user.user_id))
                .map(|user| UserMatch {
                    user_id: user.user_id.to_string(),
                    display_name: user
                        .display_name
                        .map(|name| sanitize_line(&name))
                        .filter(|name| !is_blank(name)),
                    avatar: user.avatar_url.as_deref().and_then(safe_mxc),
                })
                .collect();
            (results, more)
        };
        // Without a result nobody is found: the popup stops saying "Searching…", and an address
        // typed in full is still taken.
        self.task = Some(rt::spawn(answer_within(
            "safety::user_search",
            self.budget,
            self.events.clone(),
            move |(results, more)| MatrixEvent::UserSearchResults {
                generation,
                results,
                more,
            },
            |_| (Vec::new(), false),
            search,
        )));
    }

    pub(in crate::matrix) fn cancel(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }

    pub(in crate::matrix) fn stop(&mut self) {
        self.cancel();
    }
}

impl Drop for UserSearcher {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests;
