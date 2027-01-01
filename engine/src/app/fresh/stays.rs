//! What of an app may differ from a new one after its session has ended, and why: the list
//! [`STAYS`].
//!
//! Whoever comes here because a test told of a field that is left: either `App::reset_session`
//! forgot it, or it stays for a reason, and that reason goes into the list. A field that is in the
//! list and does not differ is told, too.

use super::runs::{BROWSER_PART, Report, TERMINAL_PART};
use super::stage::End;

/// When a field may differ from that of a new app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum When {
    Always,
    /// Until somebody logs in.
    UntilALogin,
    /// Only once somebody has: at the login screen there is none of it.
    SinceALogin,
    /// Where the server ended the session, and the account may come back to it: its own
    /// login finds it again, and no other. A logout takes it.
    ForItsAccount,
}

/// Fields that may differ, and why.
pub(super) struct Stays {
    pub(super) when: When,
    pub(super) why: &'static str,
    pub(super) fields: &'static [&'static str],
}

impl Stays {
    pub(super) fn allows(&self, path: &str, end: End, later: bool) -> bool {
        let now = match self.when {
            When::Always => true,
            When::UntilALogin => !later,
            When::SinceALogin => later,
            When::ForItsAccount => end == End::ByTheServer,
        };
        now && self.fields.contains(&path)
    }

    /// Whether `path` still differs as long as it is said to.
    pub(super) fn is_true_of(&self, path: &str) -> bool {
        let lasts = matches!(self.when, When::Always | When::SinceALogin);
        [TERMINAL_PART, BROWSER_PART].into_iter().any(|part| {
            Report::of(part).left.get(path).is_some_and(|(_, places)| {
                places
                    .keys()
                    .any(|(end, later)| self.allows(path, *end, *later) && (*later || !lasts))
            })
        })
    }
}

pub(super) const STAYS: &[Stays] = &[
    Stays {
        when: When::Always,
        why: "each app of this test has its own",
        fields: &["matrix", "probes", "storage"],
    },
    Stays {
        when: When::Always,
        why: "they count on, so that nothing late is taken for the next session's",
        fields: &[
            "attach.conversion_ids",
            "attach.readings",
            "attach.sends",
            "attach.session",
            "audio.next_id",
            "big_uploads.next",
            "big_uploads.next_deferred",
            "big_uploads.order",
            "collect.requests",
            "devices.next_request",
            "devices.next_watch",
            "dir_search_gen",
            "doctor_generation",
            "drafts.sends",
            "offline_drafts.saves",
            "fs_queries.next_id",
            "generation",
            "identities.last_number",
            "identities.next_watch",
            "images.avatars.rev",
            "images.emotes.rev",
            "images.frame",
            "images.layout_rev",
            "images.next_avatar_id",
            "images.next_bitmap_id",
            "images.next_id",
            "images.playing.next_anim_id",
            "images.spinner",
            "images.viewer_seq",
            "keywords.next_request",
            "keywords.next_watch",
            "manage.requests",
            "modal_gen",
            "next_gen",
            "next_paste_id",
            "notes.notes.rev",
            "previews.rev",
            "push.next_request",
            "search_gen",
            "theme_rev",
            "timeline_rev",
            "user_info_requests",
            "user_search_gen",
            "video.next_id",
        ],
    },
    Stays {
        when: When::Always,
        why: "numbers of the next session's own things, from the counters above",
        fields: &[
            "push.asking.number",
            "push.tidying.number",
            "row_cache.key.emote_pictures",
            "row_cache.key.images",
            "row_cache.key.messages",
            "row_cache.key.notes",
            "row_cache.key.previews",
            "timeline.generation.number",
        ],
    },
    Stays {
        when: When::Always,
        why: "settings: this device's, whoever is logged in",
        fields: &[
            "animated_images",
            "audio.speed",
            "base_theme",
            "big_emoji",
            "config_theme",
            "config_theme_dark",
            "config_theme_light",
            "date_style",
            "do_not_disturb",
            "esc_closes_chat",
            "images.playing.mode",
            "keymap",
            "link_previews",
            "mouse",
            "notes.keep",
            "notify_mode",
            "phone_enter",
            "read_markers",
            "read_receipts",
            "record_voice",
            "remove_picture_metadata",
            "room_previews",
            "rooms_bar",
            "search_history",
            "sidebar.hidden",
            "sidebar.width",
            "skin_tone",
            "text_size",
            "theme",
            "theme_dark",
            "theme_light",
            "typing_notices",
            "wanted_theme",
            "window_title",
        ],
    },
    Stays {
        when: When::Always,
        why: "where the app runs, and what was found out about it",
        fields: &[
            "attach.video_found",
            "clock_seen",
            "coarse_pointer",
            "crash_note",
            "focus_lost_at",
            "found.focus_reports",
            "key_bar",
            "today",
            "window_focused",
        ],
    },
    Stays {
        when: When::Always,
        why: "where the user's hands are: the login form, too, must know that somebody was \
              just typing or clicking",
        fields: &[
            "clicks.last",
            "enter_moved",
            "focus",
            "help_lines",
            "identities.changed_at",
            "key_bar_latch",
            "moved_by",
            "verify.last_key",
        ],
    },
    Stays {
        when: When::Always,
        why: "where the user's hands are, too, but these two hold the ids of the room, and of \
              its open thread, that the ended session was at: until the next input, and \
              nothing shows them",
        fields: &["field_place", "keys_went"],
    },
    Stays {
        when: When::Always,
        why: "they hold no id and last 0.7 s: a press within that time is still the one \
              before, and answers nothing",
        fields: &["asked", "clicks.once_more"],
    },
    Stays {
        when: When::Always,
        why: "of the last frame, by the settings and the size above: made anew with the next",
        fields: &[
            "composer_view.area",
            "composer_view.cursor",
            "composer_view.width",
            "hits",
            "row_cache.key.big",
            "row_cache.key.dates",
            "row_cache.key.theme",
            "row_cache.key.width",
            "row_cache.rows",
            "rows_seen.rows",
            "timeline.page",
            "title_written",
            "video_bottom_rows",
        ],
    },
    Stays {
        when: When::SinceALogin,
        why: "the pictures of the room list, which a user can hide: then there are none",
        fields: &["images.avatars.items"],
    },
    Stays {
        when: When::UntilALogin,
        why: "of the last frame, or of the login screen itself",
        fields: &[
            "auto_opened",
            "backdrop_dim",
            "browser_quick_react",
            "composer_view.first_row",
            "explicit_logout",
            "field_taken",
            "images.animating",
            "images.encoded_this_frame",
            "overlay_cutouts",
            "screen",
            "sidebar.reveal_cursor",
        ],
    },
    Stays {
        when: When::UntilALogin,
        why: "for the shell, which takes them at its next turn, before it hears of any event",
        fields: &[
            "audio.browser_record_control",
            "field_stale",
            "images.redraw",
            "images.released_bitmaps",
            "pending_drafts_remove_requested",
            "repaint",
        ],
    },
    Stays {
        when: When::UntilALogin,
        why: "for the shell, too: what takes something down, and what the user has just asked \
              to have (`OsRequest::outlives_the_session` says it of each kind)",
        fields: &["os_requests"],
    },
    Stays {
        when: When::ForItsAccount,
        why: "what the account wrote and has not sent, and the messages it saved",
        fields: &[
            "offline_drafts.active_owner",
            "offline_drafts.by_owner",
            "offline_drafts.file_due",
            "offline_drafts.kept_chats",
            "storage: saved",
            "storage: saved.other-account",
        ],
    },
    Stays {
        when: When::ForItsAccount,
        why: "how many files, voice messages and changes went with its session, until it is told",
        fields: &["ended.by_account"],
    },
    Stays {
        when: When::ForItsAccount,
        why: "what the store that this run began with held, as long as the account's drafts \
              file may still be read: a text that is in both was stored before",
        fields: &["offline_drafts.first_told"],
    },
    Stays {
        when: When::ForItsAccount,
        why: "what the account's new stores held of their own: no text of its drafts file, \
              which is older, may take the place of what came back there",
        fields: &["offline_drafts.new_stores"],
    },
    Stays {
        when: When::ForItsAccount,
        why: "what the store of the session that has just ended was given last: what of it that \
              has kept is said after this",
        fields: &["offline_drafts.given"],
    },
    Stays {
        when: When::ForItsAccount,
        why: "the drafts that its store has not said it holds, for the next page of the browser \
              (the terminal app has only those of its file here), and which answer to them counts",
        fields: &[
            "offline_drafts.applied_file_owner",
            "offline_drafts.file_changed",
            "offline_drafts.file_waits",
            "offline_drafts.last_saves",
        ],
    },
];
