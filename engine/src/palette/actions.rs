//! The palette's entries for actions: which are listed, what each is called now, whether it can
//! be done now, and what else it is found by.

use super::context::{NoteOffer, PaletteContext};
use super::{Category, Entry, Target, audio_is_stop, push_entry};
use crate::action::{Action, Pane};
use crate::app::ComposeMode;
use crate::identity::{Offer, Warning};
use crate::keymap;
use std::borrow::Cow;

/// Listed above already or handled dynamically below, whether a key is bound to them or not.
pub(super) const ELSEWHERE: &[Action] = &[
    Action::AcceptInvite,
    Action::DeclineInvite,
    Action::WithdrawKnock,
    Action::CloseThread,
    Action::EditLast,
    // With the settings, where it says the state as well.
    Action::StartVerification,
    Action::ToggleUnread,
    Action::MarkAllRead,
    Action::CloseChat,
    Action::PinMessage,
    Action::ForwardMessage,
    Action::DeleteWithReason,
    Action::UserInfo,
    Action::MessageDetails,
    Action::SaveForLater,
    Action::RemindMe,
    Action::OpenSaved,
    Action::CreatePoll,
    Action::OpenStickers,
    // Named after the space, with the spaces.
    Action::SpaceInfo,
    Action::Doctor,
    Action::OpenGallery,
    Action::ArchiveRoom,
    Action::CatchUp,
    Action::LeaveRoom,
    Action::InviteUser,
    Action::CancelCompose,
    Action::DeclineCall,
    Action::GoToNewRoom,
    Action::GoToOldRoom,
    // Named after the person, and only while someone's identity changed.
    Action::IdentityChanges,
    Action::AcceptIdentity,
    Action::WithdrawVerification,
];

/// Listed without a key, too.
pub(super) const WITHOUT_A_KEY: [Action; 5] = [
    Action::JumpToOldest,
    Action::SidebarTop,
    Action::SidebarBottom,
    Action::JumpToDate,
    Action::SendNotice,
];

pub(super) fn collect_actions(ctx: &PaletteContext, out: &mut Vec<Entry>) {
    if ctx.platform.is_browser() && ctx.update_offer {
        push_entry(
            out,
            Target::Action(Action::ApplyUpdate),
            Category::Action,
            "Reload for new build",
            None,
            "Reload for new build",
            &["reload", "update", "new build", "refresh"],
            true,
            0,
        );
    }
    if ctx.worker_can_restart {
        push_entry(
            out,
            Target::Action(Action::RestartWorker),
            Category::Action,
            "Restart connection",
            None,
            "Restart connection",
            &[
                "restart",
                "reconnect",
                "connection",
                "worker",
                "stopped",
                "crash",
            ],
            true,
            0,
        );
    }
    if ctx.notice_waits {
        push_entry(
            out,
            Target::Action(Action::ReadNotice),
            Category::Action,
            "Read the waiting notice",
            None,
            "Read the waiting notice",
            &["message", "invitation", "answer"],
            true,
            0,
        );
    }
    if ctx.has_crash_note {
        push_entry(
            out,
            Target::Action(Action::ShowCrashNote),
            Category::Action,
            "View last crash note",
            None,
            "View last crash note",
            &[
                "crash",
                "crash note",
                "last crash",
                "bug report",
                "diagnostics",
            ],
            true,
            0,
        );
    }
    // Listed while there is something to answer or withdraw; who has given one a key finds
    // it at any time, greyed.
    let key_of = |action| ctx.keymap.label_for(action).map(str::to_owned);
    if ctx.in_invite || key_of(Action::AcceptInvite).is_some() {
        push_entry(
            out,
            Target::Action(Action::AcceptInvite),
            Category::Action,
            "Accept invite",
            key_of(Action::AcceptInvite),
            "Accept invite",
            &["join room"],
            ctx.in_invite,
            0,
        );
    }
    if ctx.in_invite || key_of(Action::DeclineInvite).is_some() {
        push_entry(
            out,
            Target::Action(Action::DeclineInvite),
            Category::Action,
            "Decline invite…",
            key_of(Action::DeclineInvite),
            "Decline invite",
            &["reject invite", "leave room"],
            ctx.in_invite,
            0,
        );
    }
    if ctx.in_knock || key_of(Action::WithdrawKnock).is_some() {
        push_entry(
            out,
            Target::Action(Action::WithdrawKnock),
            Category::Action,
            "Withdraw join request…",
            key_of(Action::WithdrawKnock),
            "Withdraw join request",
            &["cancel knock", "withdraw request", "leave room"],
            ctx.in_knock,
            0,
        );
    }
    let cancel_hint = ctx
        .keymap
        .label_in(keymap::Context::Composer, Action::CancelCompose)
        .or_else(|| ctx.keymap.label_in(keymap::Context::Composer, Action::Back))
        .map(str::to_owned);
    match ctx.compose_mode {
        ComposeMode::Reply(_) => push_entry(
            out,
            Target::Action(Action::CancelCompose),
            Category::Action,
            "Cancel reply",
            cancel_hint.clone(),
            "Cancel reply",
            &[],
            true,
            0,
        ),
        ComposeMode::Edit(_) => push_entry(
            out,
            Target::Action(Action::CancelCompose),
            Category::Action,
            "Cancel edit",
            cancel_hint,
            "Cancel edit",
            &[],
            true,
            0,
        ),
        ComposeMode::Normal => {}
    }
    // Thread closing is bound via Esc/back when a thread is open rather than its own entry in
    // DEFAULT, so expose it here with state-based availability.
    let close_thread_hint = ctx
        .keymap
        .label_for(Action::CloseThread)
        .or_else(|| ctx.keymap.label_in(keymap::Context::Timeline, Action::Back))
        .map(str::to_owned);
    push_entry(
        out,
        Target::Action(Action::CloseThread),
        Category::Action,
        "Close thread",
        close_thread_hint,
        "Close thread",
        &["back to room", "leave thread", "exit thread"],
        ctx.thread_open,
        0,
    );

    let active_bindings = ctx.keymap.bindings();
    let multi_filter = active_bindings
        .iter()
        .filter(|b| b.action == Action::FocusRoomFilter)
        .count()
        > 1;
    let multi_open = active_bindings
        .iter()
        .filter(|b| b.action == Action::Open)
        .count()
        > 1;

    let mut seen: Vec<Action> = ELSEWHERE.to_vec();
    for binding in active_bindings {
        if include_keymap_action(binding.action) == ActionInclusion::Skip {
            continue;
        }
        // Prefer the clearer binding when two default keys share an action: Ctrl-K over Alt-R
        // for finding/filtering rooms, and `o` over `v` for opening links/pictures/files.
        if binding.action == Action::FocusRoomFilter && binding.label == "Alt-R" && multi_filter {
            continue;
        }
        if binding.action == Action::Open && binding.label == "v" && multi_open {
            continue;
        }
        if seen.contains(&binding.action) {
            continue;
        }
        seen.push(binding.action);

        let (title, aliases) = action_meta(binding.action, binding.description, ctx);

        let enabled = action_enabled(binding.action, ctx);
        let group = if action_contextual(binding.action, ctx) {
            0
        } else {
            1
        };

        push_entry(
            out,
            Target::Action(binding.action),
            Category::Action,
            title.clone(),
            Some(binding.label.to_string()),
            title,
            aliases,
            enabled,
            group,
        );
    }

    // Keep core actions reachable in the palette even if their keys were unbound.
    for binding in keymap::DEFAULT {
        if include_keymap_action(binding.action) == ActionInclusion::Skip
            || seen.contains(&binding.action)
        {
            continue;
        }
        seen.push(binding.action);
        let (title, aliases) = action_meta(binding.action, binding.description, ctx);
        let enabled = action_enabled(binding.action, ctx);
        let group = if action_contextual(binding.action, ctx) {
            0
        } else {
            1
        };
        push_entry(
            out,
            Target::Action(binding.action),
            Category::Action,
            title.clone(),
            None,
            title,
            aliases,
            enabled,
            group,
        );
    }

    // Keep jump-to-extremes actions reachable in the palette even without the Vim preset,
    // and unbound navigation actions always reachable.
    for action in WITHOUT_A_KEY {
        if seen.contains(&action) {
            continue;
        }
        seen.push(action);
        let description = keymap::action_spec(action).map_or("", |spec| spec.description);
        let (title, aliases) = action_meta(action, description, ctx);
        let enabled = action_enabled(action, ctx);
        let group = if action_contextual(action, ctx) { 0 } else { 1 };
        push_entry(
            out,
            Target::Action(action),
            Category::Action,
            title.clone(),
            None,
            title,
            aliases,
            enabled,
            group,
        );
    }

    push_entry(
        out,
        Target::Action(Action::EditLast),
        Category::Action,
        "Edit your last message",
        key_of(Action::EditLast),
        "Edit your last message",
        &["edit last", "correct", "fix typo"],
        ctx.can_edit_last,
        0,
    );

    // Marking rooms has no key by default; named for what it would do right now.
    let toggle_title = match ctx.open_unread {
        Some(true) => "Mark this room as read",
        _ => "Mark this room as unread",
    };
    push_entry(
        out,
        Target::Action(Action::ToggleUnread),
        Category::Action,
        toggle_title,
        key_of(Action::ToggleUnread),
        toggle_title,
        &["mark as read", "mark as unread", "mark read", "mark unread"],
        ctx.open_unread.is_some(),
        1,
    );
    push_entry(
        out,
        Target::Action(Action::MarkAllRead),
        Category::Action,
        "Mark all rooms as read",
        key_of(Action::MarkAllRead),
        "Mark all rooms as read",
        &["mark all as read", "mark everything read", "catch up"],
        true,
        1,
    );
    let pin_title = if ctx.selection.pinned {
        "Unpin message"
    } else {
        "Pin message"
    };
    push_entry(
        out,
        Target::Action(Action::PinMessage),
        Category::Action,
        pin_title,
        key_of(Action::PinMessage),
        pin_title,
        &["pin", "unpin", "pinned message"],
        action_enabled(Action::PinMessage, ctx),
        0,
    );
    push_entry(
        out,
        Target::Action(Action::ForwardMessage),
        Category::Action,
        "Forward message…",
        key_of(Action::ForwardMessage),
        "Forward message…",
        &["forward", "share message", "send to room"],
        action_enabled(Action::ForwardMessage, ctx),
        0,
    );
    // No key by default: Del deletes one's own message at once, without a reason.
    let with_reason =
        keymap::action_spec(Action::DeleteWithReason).map_or("", |spec| spec.description);
    push_entry(
        out,
        Target::Action(Action::DeleteWithReason),
        Category::Action,
        with_reason,
        key_of(Action::DeleteWithReason),
        with_reason,
        &["delete", "redact", "remove message", "reason"],
        action_enabled(Action::DeleteWithReason, ctx),
        0,
    );
    push_entry(
        out,
        Target::Action(Action::UserInfo),
        Category::Action,
        "User info",
        key_of(Action::UserInfo),
        "User info",
        &["profile", "sender", "member", "author", "identity"],
        action_enabled(Action::UserInfo, ctx),
        0,
    );
    push_entry(
        out,
        Target::Action(Action::MessageDetails),
        Category::Action,
        "Message details",
        key_of(Action::MessageDetails),
        "Message details",
        &[
            "details", "source", "json", "event id", "info", "read by", "when",
        ],
        action_enabled(Action::MessageDetails, ctx),
        0,
    );
    let keep_title = if ctx.selection.kept {
        "Remove message from saved"
    } else {
        "Save message for later"
    };
    push_entry(
        out,
        Target::Action(Action::SaveForLater),
        Category::Action,
        keep_title,
        key_of(Action::SaveForLater),
        keep_title,
        &["save", "unsave", "bookmark", "later", "mark message"],
        action_enabled(Action::SaveForLater, ctx),
        0,
    );
    push_entry(
        out,
        Target::Action(Action::RemindMe),
        Category::Action,
        "Remind me of this message…",
        key_of(Action::RemindMe),
        "Remind me of this message…",
        &["reminder", "remind", "later", "snooze", "alarm"],
        action_enabled(Action::RemindMe, ctx),
        0,
    );
    push_entry(
        out,
        Target::Action(Action::OpenSaved),
        Category::Action,
        "Saved messages and reminders",
        key_of(Action::OpenSaved),
        "Saved messages and reminders",
        &[
            "saved",
            "bookmarks",
            "reminders",
            "later",
            "marked messages",
        ],
        true,
        0,
    );
    push_entry(
        out,
        Target::Action(Action::CreatePoll),
        Category::Action,
        "Start a poll…",
        key_of(Action::CreatePoll),
        "Start a poll…",
        &["poll", "vote", "question", "survey"],
        action_enabled(Action::CreatePoll, ctx),
        0,
    );
    push_entry(
        out,
        Target::Action(Action::OpenStickers),
        Category::Action,
        "Send a sticker…",
        key_of(Action::OpenStickers),
        "Send a sticker…",
        &["sticker", "image pack", "emote"],
        action_enabled(Action::OpenStickers, ctx),
        0,
    );
    // While the composer has the text focus only (a phone's keyboard is up then, and a
    // long press belongs to the system's text selection): the menu's "Line break" here,
    // where the palette keeps the keyboard and the field's focus.
    if action_enabled(Action::Newline, ctx) {
        let line_break =
            keymap::action_spec(Action::Newline).map_or("Line break", |spec| spec.description);
        let hint = if ctx.platform.is_browser() {
            // The key a phone can latch on its key bar, as the composer's menu shows it.
            ctx.keymap
                .labels_from(keymap::Context::Composer, Action::Newline)
                .into_iter()
                .next_back()
                .map(str::to_owned)
        } else {
            ctx.keymap
                .label_in(keymap::Context::Composer, Action::Newline)
                .map(str::to_owned)
        };
        push_entry(
            out,
            Target::Action(Action::Newline),
            Category::Action,
            line_break,
            hint,
            line_break,
            &["newline", "new line", "insert line break", "return"],
            true,
            0,
        );
    }
    // No key by default: the "Rooms" label of the rooms bar is its usual way.
    let close_chat = keymap::action_spec(Action::CloseChat).map_or("", |spec| spec.description);
    push_entry(
        out,
        Target::Action(Action::CloseChat),
        Category::Action,
        close_chat,
        key_of(Action::CloseChat),
        close_chat,
        &["rooms", "room list", "back to the rooms", "no chat open"],
        action_enabled(Action::CloseChat, ctx),
        1,
    );
    // No key by default: it is looked for when something does not work.
    let doctor = keymap::action_spec(Action::Doctor).map_or("", |spec| spec.description);
    let doctor_aliases: &[&str] = if ctx.platform.is_browser() {
        &[
            "doctor",
            "diagnostics",
            "troubleshooting",
            "bug report",
            "browser",
            "does not work",
        ]
    } else {
        &[
            "doctor",
            "diagnostics",
            "troubleshooting",
            "bug report",
            "terminal",
            "does not work",
        ]
    };
    push_entry(
        out,
        Target::Action(Action::Doctor),
        Category::Action,
        doctor,
        key_of(Action::Doctor),
        doctor,
        doctor_aliases,
        true,
        1,
    );
    if ctx.ringing_call || ctx.keymap.label_for(Action::DeclineCall).is_some() {
        push_entry(
            out,
            Target::Action(Action::DeclineCall),
            Category::Action,
            "Decline call",
            key_of(Action::DeclineCall),
            "Decline call",
            &["decline call", "reject call", "hang up", "ringing"],
            action_enabled(Action::DeclineCall, ctx),
            0,
        );
    }
    // A replaced room, and the room that replaced it: where it is one of them, or
    // where the user gave the action a key.
    for (action, there) in [
        (Action::GoToNewRoom, ctx.has_successor),
        (Action::GoToOldRoom, ctx.has_predecessor),
    ] {
        if there || ctx.keymap.label_for(action).is_some() {
            let description = keymap::action_spec(action).map_or("", |spec| spec.description);
            let (title, aliases) = action_meta(action, description, ctx);
            push_entry(
                out,
                Target::Action(action),
                Category::Action,
                &*title,
                key_of(action),
                &*title,
                aliases,
                action_enabled(action, ctx),
                0,
            );
        }
    }
    collect_identity_actions(ctx, out);
    collect_gallery_action(ctx, out);
    collect_room_text_actions(ctx, out);
}

/// The room's gallery of pictures, videos and files: listed whether a key is bound
/// to it or not (none is by default).
/// What to do about people whose identity changed: offered while the open room says
/// so (or a key is bound to it), the one person named.
fn collect_identity_actions(ctx: &PaletteContext, out: &mut Vec<Entry>) {
    for action in [
        Action::AcceptIdentity,
        Action::WithdrawVerification,
        Action::IdentityChanges,
    ] {
        let key = ctx.keymap.label_for(action).map(str::to_owned);
        if ctx.identity.is_none() && key.is_none() {
            continue;
        }
        let description = keymap::action_spec(action).map_or("", |spec| spec.description);
        let (title, aliases) = action_meta(action, description, ctx);
        let enabled = action_enabled(action, ctx);
        // With one person, only the way that fits them is offered.
        if !enabled && key.is_none() {
            continue;
        }
        push_entry(
            out,
            Target::Action(action),
            Category::Action,
            title.clone(),
            key,
            title,
            aliases,
            enabled,
            u8::from(!action_contextual(action, ctx)),
        );
    }
}

fn collect_gallery_action(ctx: &PaletteContext, out: &mut Vec<Entry>) {
    let action = Action::OpenGallery;
    let description = keymap::action_spec(action).map_or("", |spec| spec.description);
    let (title, aliases) = action_meta(action, description, ctx);
    push_entry(
        out,
        Target::Action(action),
        Category::Action,
        title.clone(),
        ctx.keymap.label_for(action).map(str::to_owned),
        title,
        aliases,
        action_enabled(action, ctx),
        1,
    );
}

/// The two room-level entries that work on a room's text: an archive, and a summary
/// of what is unread. Without a summary command the second is greyed and says why.
fn collect_room_text_actions(ctx: &PaletteContext, out: &mut Vec<Entry>) {
    let key_of = |action| ctx.keymap.label_for(action).map(str::to_owned);
    let archive = keymap::action_spec(Action::ArchiveRoom).map_or("", |spec| spec.description);
    push_entry(
        out,
        Target::Action(Action::ArchiveRoom),
        Category::Action,
        archive,
        key_of(Action::ArchiveRoom),
        archive,
        &[
            "archive",
            "export",
            "save room",
            "markdown",
            "backup",
            "history",
        ],
        action_enabled(Action::ArchiveRoom, ctx),
        1,
    );
    let catch_up = match ctx.no_summary {
        Some(why) => format!("Catch up on unread messages ({why})"),
        None => "Catch up on unread messages (summary)".to_owned(),
    };
    push_entry(
        out,
        Target::Action(Action::CatchUp),
        Category::Action,
        catch_up.clone(),
        key_of(Action::CatchUp),
        catch_up,
        &[
            "catch up",
            "summary",
            "summarise",
            "summarize",
            "unread",
            "tl;dr",
        ],
        action_enabled(Action::CatchUp, ctx),
        1,
    );
}

#[derive(PartialEq, Eq)]
pub(super) enum ActionInclusion {
    Include,
    Skip,
}

pub(super) fn include_keymap_action(action: Action) -> ActionInclusion {
    match action {
        // Movement, line-by-line cursor stepping, raw compose keys, room-list stepping,
        // and the palette itself do not make sense to trigger from inside the command palette.
        Action::OpenPalette
        | Action::FocusNext
        | Action::FocusPrev
        | Action::FocusDir(_)
        | Action::PageUp
        | Action::PageDown
        | Action::Back
        | Action::SidebarUp
        | Action::SidebarDown
        | Action::SidebarOpen
        | Action::SelectOlder
        | Action::SelectNewer
        | Action::RoomPrev
        | Action::RoomNext
        | Action::Send
        // "Line break" is pushed in `collect_actions`, only while the composer has the
        // text focus: never listed twice, never offered in the messages or the room list.
        | Action::Newline
        | Action::SeekAudio(_)
        // "Reload for new build" is pushed in `collect_actions` only when offered.
        | Action::ShowCrashNote
        | Action::ReadNotice
        | Action::RestartWorker
        | Action::ApplyUpdate => ActionInclusion::Skip,
        Action::Quit
        | Action::Suspend
        | Action::Focus(_)
        | Action::FocusRoomFilter
        | Action::ToggleHelp
        | Action::CycleTheme
        | Action::ToggleSidebar
        | Action::CloseChat
        | Action::JumpToNewest
        | Action::Reply
        | Action::Edit
        | Action::React
        | Action::Delete
        | Action::DeleteWithReason
        | Action::Copy
        | Action::CopyCode
        | Action::Open
        | Action::OpenExternal
        | Action::JumpToReply
        | Action::CancelCompose
        | Action::EditLast
        | Action::ComposeInEditor
        | Action::OpenEmoji
        | Action::AcceptInvite
        | Action::DeclineInvite
        | Action::WithdrawKnock
        | Action::LoginSubmit
        | Action::LoginBrowser
        | Action::LoginQr
        | Action::LoginLogout
        | Action::LoginRetry
        | Action::RecoverySubmit
        | Action::CloseModal
        | Action::OpenSettings
        | Action::StartVerification
        | Action::RoomActive
        | Action::Search
        | Action::SearchEverywhere
        | Action::SpaceNext
        | Action::SpacePrev
        | Action::SpaceInfo
        | Action::FilterUnread
        | Action::FilterPeople
        | Action::Save
        | Action::Verify(_)
        | Action::OpenThread
        | Action::CloseThread
        | Action::Attach
        | Action::RecordVoice
        | Action::PastePicture
        | Action::OpenRoom(_)
        | Action::SelectTheme(_)
        | Action::Setting(_)
        | Action::NewRoom
        | Action::RoomInfo
        | Action::LeaveRoom
        | Action::InviteUser
        | Action::Manage(_)
        | Action::ContextMenu
        | Action::JumpToOldest
        | Action::SidebarTop
        | Action::SidebarBottom
        | Action::JumpToUnread
        | Action::ToggleUnread
        | Action::MarkAllRead
        | Action::PinMessage
        | Action::OpenPinned
        | Action::OpenThreads
        | Action::OpenGallery
        | Action::ForwardMessage
        | Action::Devices(_)
        | Action::RetryDecryption
        | Action::UserInfo
        | Action::MessageDetails
        | Action::CreatePoll
        | Action::OpenStickers
        | Action::PlayAudio
        | Action::PlayVoiceNote
        | Action::PauseAudio
        | Action::PlaybackSpeed
        | Action::Transcribe
        | Action::Translate
        | Action::TranscribeAgain
        | Action::TranslateAgain
        | Action::SaveForLater
        | Action::RemindMe
        | Action::OpenSaved
        | Action::Doctor
        | Action::ArchiveRoom
        | Action::CatchUp
        | Action::OpenCall
        | Action::DeclineCall
        | Action::LastRoom
        | Action::JumpToDate
        | Action::SendNotice
        | Action::GoToNewRoom
        | Action::GoToOldRoom
        | Action::IdentityChanges
        | Action::AcceptIdentity
        | Action::WithdrawVerification => ActionInclusion::Include,
        // The list's own controls, for its rows.
        Action::Identity(_) => ActionInclusion::Skip,
    }
}

pub(super) fn action_enabled(action: Action, ctx: &PaletteContext) -> bool {
    let sel = ctx.selection;
    let in_pending = ctx.in_invite || ctx.in_knock;
    // With no chat open, nothing about the open chat would be performed; what the
    // picture viewer shows, or the video that plays over the chat, is not about it.
    let viewer = matches!(action, Action::Save | Action::OpenExternal) && ctx.viewer_saves;
    if ctx.chat_closed && action.needs_open_chat() && !viewer {
        return false;
    }
    match action {
        Action::Reply => sel.has_selection && !sel.send_lost,
        Action::Edit => sel.can_edit,
        Action::React => sel.has_selection,
        Action::Delete => sel.has_selection && sel.can_redact,
        // Where Delete is offered, on one's own messages: others' ask for a reason anyway.
        Action::DeleteWithReason => sel.has_selection && sel.can_redact && sel.own,
        Action::PinMessage => sel.can_pin,
        Action::ForwardMessage => sel.can_forward,
        Action::RetryDecryption => sel.undecryptable,
        Action::UserInfo => sel.can_user_info,
        Action::MessageDetails => sel.has_selection,
        Action::SaveForLater | Action::RemindMe => sel.can_keep,
        Action::OpenPinned => ctx.has_room && !in_pending,
        // About the room that room info would show, as in the room's menu.
        Action::OpenThreads | Action::OpenGallery | Action::InviteUser => {
            ctx.target
                .as_ref()
                .is_some_and(|(_, kind)| !kind.is_pending())
                && !(action == Action::InviteUser && ctx.may_not_invite)
        }
        // About the room that room info would show; a summary needs its command too.
        Action::ArchiveRoom | Action::CatchUp => {
            ctx.target
                .as_ref()
                .is_some_and(|(_, kind)| !kind.is_pending())
                && ctx.connected
                && (action == Action::ArchiveRoom || ctx.no_summary.is_none())
        }
        Action::Copy => sel.can_copy,
        Action::CopyCode => sel.can_copy_code,
        Action::Save | Action::OpenExternal => sel.can_save || ctx.viewer_saves,
        Action::PlayAudio => ctx.audio.can_play || ctx.audio.active,
        Action::PauseAudio => ctx.audio.can_pause,
        Action::PlaybackSpeed => ctx.audio.speed_refused.is_none(),
        Action::Transcribe => ctx.notes.transcribe.possible(),
        Action::TranscribeAgain => ctx.notes.transcribe_again,
        Action::TranslateAgain => ctx.notes.translate_again,
        Action::Translate => ctx.notes.translate.possible(),
        Action::Open => sel.can_open,
        Action::OpenThread => sel.can_open_thread,
        Action::JumpToReply => sel.can_jump_to_reply,
        Action::CloseThread => ctx.thread_open,
        Action::EditLast => ctx.can_edit_last,
        Action::Attach | Action::PastePicture | Action::CreatePoll | Action::OpenStickers => {
            ctx.has_room && !in_pending && !matches!(ctx.compose_mode, ComposeMode::Edit(_))
        }
        // As attaching a file, and only where something records — except while one
        // runs, when it stops it whatever became of the recorder since.
        Action::RecordVoice => {
            ctx.recording
                || (ctx.record_refused.is_none()
                    && ctx.has_room
                    && !in_pending
                    && !matches!(ctx.compose_mode, ComposeMode::Edit(_)))
        }
        Action::PlayVoiceNote => ctx.playing_voice_note || ctx.can_play_voice_note,
        Action::ComposeInEditor => ctx.has_room && !in_pending,
        Action::JumpToNewest | Action::JumpToOldest | Action::JumpToUnread => {
            ctx.has_room && ctx.has_messages
        }
        Action::CancelCompose => !matches!(ctx.compose_mode, ComposeMode::Normal),
        // Only where the composer takes the text: it breaks the line there.
        Action::Newline => {
            ctx.focus == Pane::Composer && ctx.has_room && !ctx.chat_closed && !in_pending
        }
        Action::AcceptInvite | Action::DeclineInvite => ctx.in_invite,
        Action::WithdrawKnock => ctx.in_knock,
        Action::RoomInfo | Action::LeaveRoom => ctx.target.is_some(),
        Action::Search => ctx.has_room && !in_pending,
        Action::SpaceNext | Action::SpacePrev => !ctx.spaces.is_empty(),
        Action::ApplyUpdate => ctx.platform.is_browser() && ctx.update_offer,
        Action::ShowCrashNote => ctx.has_crash_note,
        Action::ReadNotice => ctx.notice_waits,
        Action::RestartWorker => ctx.worker_can_restart,
        Action::OpenCall => ctx.can_open_call,
        Action::DeclineCall => ctx.ringing_call,
        Action::IdentityChanges => ctx.identity.is_some(),
        Action::AcceptIdentity => !matches!(
            ctx.identity,
            None | Some(
                Offer::One {
                    warning: Warning::VerifiedChanged | Warning::Lapsed,
                    ..
                } | Offer::Lapsed(_)
            )
        ),
        Action::WithdrawVerification => {
            !ctx.own_replaced
                && !matches!(
                    ctx.identity,
                    None | Some(
                        Offer::One {
                            warning: Warning::Changed | Warning::Lapsed,
                            ..
                        } | Offer::Lapsed(_)
                    )
                )
        }
        Action::Identity(_) => false,
        Action::LastRoom => ctx.has_last_room,
        Action::GoToNewRoom => ctx.has_successor,
        Action::GoToOldRoom => ctx.has_predecessor,
        Action::JumpToDate | Action::SendNotice => {
            ctx.has_room
                && !in_pending
                && !ctx.chat_closed
                && !matches!(ctx.compose_mode, ComposeMode::Edit(_))
        }
        Action::ContextMenu => ctx.focus != Pane::Timeline || sel.has_selection,
        Action::Quit
        | Action::Suspend
        | Action::FocusNext
        | Action::FocusPrev
        | Action::Focus(_)
        | Action::FocusDir(_)
        | Action::FocusRoomFilter
        | Action::ToggleHelp
        | Action::CycleTheme
        | Action::ToggleSidebar
        | Action::Back
        | Action::CloseChat
        | Action::PageUp
        | Action::PageDown
        | Action::SidebarUp
        | Action::SidebarDown
        | Action::SidebarOpen
        | Action::SelectOlder
        | Action::SelectNewer
        | Action::Send
        | Action::OpenEmoji
        | Action::LoginSubmit
        | Action::LoginBrowser
        | Action::LoginQr
        | Action::LoginLogout
        | Action::LoginRetry
        | Action::RecoverySubmit
        | Action::CloseModal
        | Action::OpenSettings
        | Action::StartVerification
        | Action::RoomPrev
        | Action::RoomNext
        | Action::RoomActive
        | Action::SearchEverywhere
        | Action::SpaceInfo
        | Action::FilterUnread
        | Action::FilterPeople
        | Action::Verify(_)
        | Action::OpenPalette
        | Action::OpenRoom(_)
        | Action::SelectTheme(_)
        | Action::Setting(_)
        | Action::NewRoom
        | Action::Manage(_)
        | Action::SidebarTop
        | Action::SidebarBottom
        | Action::ToggleUnread
        | Action::MarkAllRead
        | Action::Devices(_)
        | Action::SeekAudio(_)
        | Action::OpenSaved
        | Action::Doctor => true,
    }
}

pub(super) fn action_meta<'a>(
    action: Action,
    description: &'a str,
    ctx: &PaletteContext,
) -> (Cow<'a, str>, &'static [&'static str]) {
    match action {
        Action::Reply if ctx.selection.failed_retry => (
            Cow::Borrowed("Try sending again"),
            &["retry failed message", "reply"],
        ),
        Action::SearchEverywhere => (
            Cow::Borrowed(description),
            &["search messages", "global search", "find across rooms"],
        ),
        Action::FocusRoomFilter => (Cow::Borrowed(description), &["filter rooms", "alt-r"]),
        // The room's settings are a part of that window.
        Action::RoomInfo => (
            Cow::Borrowed(description),
            &[
                "room settings",
                "guest access",
                "who can join",
                "join rule",
                "room directory",
                "public directory",
                "who can read history",
                "permissions",
                "room picture",
                "room addresses",
                "upgrade room",
            ],
        ),
        Action::FilterUnread => (
            if ctx.filter_unread {
                Cow::Owned(format!("{description} (on)"))
            } else {
                Cow::Borrowed(description)
            },
            &[
                "unread rooms only",
                "unread only",
                "quick filter",
                "unread filter",
            ],
        ),
        Action::FilterPeople => (
            if ctx.filter_people {
                Cow::Owned(format!("{description} (on)"))
            } else {
                Cow::Borrowed(description)
            },
            &[
                "direct chats only",
                "people only",
                "dm filter",
                "quick filter",
            ],
        ),
        Action::Open => (Cow::Borrowed(description), &["view picture"]),
        // Stopping where something plays and `x` would stop it.
        Action::PlayAudio => (
            Cow::Borrowed(if audio_is_stop(ctx.audio) {
                "Stop audio"
            } else {
                "Play voice or audio message"
            }),
            &["sound", "voice message", "listen", "stop audio"],
        ),
        Action::PauseAudio => (
            Cow::Borrowed(if ctx.audio.paused {
                "Resume audio"
            } else {
                "Pause audio"
            }),
            &["sound", "voice message"],
        ),
        Action::PlaybackSpeed => (
            match ctx.audio.speed_refused {
                Some(why) => Cow::Owned(format!("{description} ({why})")),
                None => Cow::Owned(format!("{description} ({})", ctx.audio.speed.label())),
            },
            &[
                "playback speed",
                "speed",
                "faster",
                "slower",
                "voice message",
                "1.25x",
                "1.5x",
                "2x",
            ],
        ),
        // Greyed with the reason where it is not set up.
        Action::Transcribe => (
            note_title(ctx.notes.transcribe, crate::notes::NoteKind::Transcript),
            &["speech to text", "voice message", "whisper", "transcript"],
        ),
        Action::Translate => (
            note_title(ctx.notes.translate, crate::notes::NoteKind::Translation),
            &["translation", "language"],
        ),
        Action::OpenThread => (Cow::Borrowed(description), &["thread", "replies"]),
        Action::JumpToReply => (Cow::Borrowed(description), &["parent", "original", "reply"]),
        Action::Attach => (
            Cow::Borrowed(description),
            &["upload", "send file", "attach"],
        ),
        // Stopping while one runs; otherwise greyed with the reason where the machine
        // has nothing to record with.
        Action::RecordVoice => (
            if ctx.recording {
                Cow::Borrowed("Stop recording")
            } else {
                match ctx.record_refused {
                    Some(why) => Cow::Owned(format!("{description} ({why})")),
                    None => Cow::Borrowed(description),
                }
            },
            &[
                "voice note",
                "microphone",
                "audio message",
                "record",
                "stop recording",
            ],
        ),
        Action::PlayVoiceNote => (
            Cow::Borrowed(if ctx.playing_voice_note {
                "Stop waiting voice message"
            } else {
                description
            }),
            &[
                "voice note",
                "listen",
                "play voice",
                "preview",
                "stop voice",
            ],
        ),
        Action::PastePicture => (
            Cow::Borrowed(description),
            &["paste image", "screenshot", "clipboard", "attach picture"],
        ),
        Action::ToggleHelp => (
            Cow::Borrowed(description),
            &["key bindings", "shortcuts", "help"],
        ),
        Action::JumpToUnread => (
            Cow::Borrowed(description),
            &["new messages", "unread line", "first new message"],
        ),
        Action::RoomActive => (
            Cow::Borrowed(description),
            &["next unread room", "active room", "go to notification"],
        ),
        Action::OpenPinned => (
            Cow::Borrowed(description),
            &["pinned messages", "pins", "bookmarks"],
        ),
        Action::OpenThreads => (
            Cow::Borrowed(description),
            &["threads", "thread list", "replies", "conversations"],
        ),
        Action::OpenGallery => (
            Cow::Borrowed(description),
            &[
                "gallery",
                "files",
                "pictures",
                "photos",
                "images",
                "videos",
                "media",
                "attachments",
                "downloads",
            ],
        ),
        Action::WithdrawKnock => (
            Cow::Borrowed("Withdraw join request…"),
            &["cancel knock", "withdraw request", "leave room"],
        ),
        Action::Delete => (
            Cow::Borrowed(description),
            &["delete", "redact", "remove message"],
        ),
        Action::Quit
        | Action::Suspend
        | Action::FocusNext
        | Action::FocusPrev
        | Action::Focus(_)
        | Action::FocusDir(_)
        | Action::CycleTheme
        | Action::ToggleSidebar
        | Action::Back
        | Action::CloseChat
        | Action::PageUp
        | Action::PageDown
        | Action::JumpToNewest
        | Action::SidebarUp
        | Action::SidebarDown
        | Action::SidebarOpen
        | Action::SelectOlder
        | Action::SelectNewer
        | Action::Reply
        | Action::Edit
        | Action::React
        | Action::DeleteWithReason
        | Action::Copy
        | Action::CopyCode
        | Action::OpenExternal
        | Action::Send
        | Action::Newline
        | Action::CancelCompose
        | Action::EditLast
        | Action::ComposeInEditor
        | Action::OpenEmoji
        | Action::AcceptInvite
        | Action::DeclineInvite
        | Action::LoginSubmit
        | Action::LoginBrowser
        | Action::LoginQr
        | Action::LoginLogout
        | Action::LoginRetry
        | Action::RecoverySubmit
        | Action::CloseModal
        | Action::OpenSettings
        | Action::StartVerification
        | Action::RoomPrev
        | Action::RoomNext
        | Action::Search
        | Action::SpaceNext
        | Action::SpacePrev
        | Action::SpaceInfo
        | Action::Verify(_)
        | Action::CloseThread
        | Action::OpenPalette
        | Action::OpenRoom(_)
        | Action::SelectTheme(_)
        | Action::Setting(_)
        | Action::NewRoom
        | Action::LeaveRoom
        | Action::InviteUser
        | Action::Manage(_)
        | Action::ToggleUnread
        | Action::MarkAllRead
        | Action::PinMessage
        | Action::ForwardMessage
        | Action::Devices(_)
        | Action::RetryDecryption
        | Action::UserInfo
        | Action::MessageDetails
        | Action::CreatePoll
        | Action::OpenStickers
        | Action::SeekAudio(_)
        | Action::TranscribeAgain
        | Action::TranslateAgain
        | Action::SaveForLater
        | Action::RemindMe
        | Action::OpenSaved
        | Action::Doctor
        | Action::ArchiveRoom
        | Action::CatchUp
        | Action::ShowCrashNote
        | Action::ReadNotice
        | Action::RestartWorker
        | Action::ApplyUpdate => (Cow::Borrowed(description), &[]),
        Action::ContextMenu => (
            if ctx.focus == Pane::Timeline && !ctx.selection.has_selection {
                Cow::Owned(format!("{description} (no message is selected)"))
            } else {
                Cow::Borrowed(description)
            },
            &[],
        ),
        Action::Save => (
            Cow::Borrowed(description),
            &["download original", "download", "save original"],
        ),
        Action::OpenCall => (
            Cow::Borrowed("Open call in browser"),
            &["call", "join call", "voice", "video", "matrix.to"],
        ),
        Action::DeclineCall => (
            Cow::Borrowed("Decline call"),
            &["decline", "reject call", "hang up", "ringing"],
        ),
        Action::JumpToOldest => (
            Cow::Borrowed(description),
            &["oldest", "first message", "top", "start of room", "history"],
        ),
        Action::SidebarTop => (
            Cow::Borrowed(description),
            &["top", "first room", "room list", "sidebar"],
        ),
        Action::SidebarBottom => (
            Cow::Borrowed(description),
            &["bottom", "last room", "room list", "sidebar"],
        ),
        Action::LastRoom => (
            Cow::Borrowed("Last visited room"),
            &[
                "previous room",
                "last room",
                "back",
                "switch back",
                "alternate room",
            ],
        ),
        Action::JumpToDate => (
            Cow::Borrowed(description),
            &["goto", "/goto", "date", "calendar", "history", "timestamp"],
        ),
        Action::SendNotice => (
            Cow::Borrowed(description),
            &["notice", "/notice", "m.notice", "muted", "bot"],
        ),
        Action::GoToNewRoom => (
            Cow::Borrowed("Go to new room"),
            &[
                "replaced",
                "upgraded",
                "tombstone",
                "continues in",
                "successor",
            ],
        ),
        Action::GoToOldRoom => (
            Cow::Borrowed("Go to old room"),
            &[
                "replaced",
                "upgraded",
                "predecessor",
                "previous room",
                "history",
            ],
        ),
        Action::IdentityChanges => (Cow::Borrowed(description), IDENTITY_ALIASES),
        Action::AcceptIdentity => (
            match &ctx.identity {
                Some(Offer::One {
                    name,
                    warning: Warning::Changed,
                }) => Cow::Owned(format!("Accept {}'s new identity", palette_name(name))),
                Some(
                    Offer::One {
                        warning: Warning::VerifiedChanged | Warning::Lapsed,
                        ..
                    }
                    | Offer::Many(_)
                    | Offer::Lapsed(_),
                )
                | None => Cow::Borrowed(description),
            },
            IDENTITY_ALIASES,
        ),
        Action::WithdrawVerification => (
            match &ctx.identity {
                Some(Offer::One {
                    name,
                    warning: Warning::VerifiedChanged,
                }) => Cow::Owned(format!(
                    "Withdraw the verification of {}",
                    palette_name(name)
                )),
                Some(
                    Offer::One {
                        warning: Warning::Changed | Warning::Lapsed,
                        ..
                    }
                    | Offer::Many(_)
                    | Offer::Lapsed(_),
                )
                | None => Cow::Borrowed(description),
            },
            IDENTITY_ALIASES,
        ),
        Action::Identity(_) => (Cow::Borrowed(description), &[]),
    }
}

/// What the entries about changed identities are found by, besides their titles.
const IDENTITY_ALIASES: &[&str] = &[
    "identity",
    "identity changed",
    "keys changed",
    "new keys",
    "trust",
    "security",
    "verification",
];

/// A person's name in an entry's title: short enough to leave the words around it.
fn palette_name(name: &str) -> String {
    crate::text::truncate(name, 32)
}

/// The palette's name for transcribing or translating: what it would do now, or why it
/// is not on offer.
fn note_title(offer: NoteOffer, kind: crate::notes::NoteKind) -> Cow<'static, str> {
    match offer {
        NoteOffer::Unavailable(why) => Cow::Owned(format!("{} ({why})", offer.title(kind))),
        offer @ (NoteOffer::NotThis
        | NoteOffer::Run
        | NoteOffer::Stop
        | NoteOffer::Hide
        | NoteOffer::Show) => Cow::Borrowed(offer.title(kind)),
    }
}

pub(super) fn action_contextual(action: Action, ctx: &PaletteContext) -> bool {
    if action == Action::WithdrawKnock {
        return ctx.in_knock;
    }
    if action == Action::OpenCall {
        return ctx.can_open_call;
    }
    if action == Action::DeclineCall {
        return ctx.ringing_call;
    }
    if action == Action::GoToNewRoom {
        return ctx.has_successor;
    }
    if action == Action::GoToOldRoom {
        return ctx.has_predecessor;
    }
    if matches!(
        action,
        Action::IdentityChanges | Action::AcceptIdentity | Action::WithdrawVerification
    ) {
        return ctx.identity.is_some();
    }
    match ctx.focus {
        Pane::Timeline => matches!(
            action,
            Action::Reply
                | Action::Edit
                | Action::React
                | Action::Delete
                | Action::DeleteWithReason
                | Action::Copy
                | Action::CopyCode
                | Action::Save
                | Action::Open
                | Action::OpenExternal
                | Action::PlayAudio
                | Action::PauseAudio
                | Action::PlaybackSpeed
                | Action::Transcribe
                | Action::Translate
                | Action::TranscribeAgain
                | Action::TranslateAgain
                | Action::OpenThread
                | Action::JumpToReply
                | Action::PinMessage
                | Action::ForwardMessage
                | Action::RetryDecryption
                | Action::UserInfo
                | Action::MessageDetails
                | Action::SaveForLater
                | Action::RemindMe
                | Action::OpenSaved
                | Action::OpenPinned
                | Action::OpenThreads
                | Action::JumpToNewest
                | Action::JumpToOldest
        ),
        Pane::Sidebar => matches!(
            action,
            Action::FocusRoomFilter | Action::FilterUnread | Action::FilterPeople
        ),
        Pane::Composer => matches!(
            action,
            Action::OpenEmoji
                | Action::Attach
                | Action::RecordVoice
                | Action::PlayVoiceNote
                | Action::PastePicture
                | Action::CreatePoll
                | Action::OpenStickers
                | Action::Newline
                | Action::ComposeInEditor
                | Action::FocusRoomFilter
        ),
    }
}
