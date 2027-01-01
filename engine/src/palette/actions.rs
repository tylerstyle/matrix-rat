//! The palette's entries for actions: which are listed and in which order, what each is called
//! now, and whether it can be done now.
//!
//! What is true of an action at any time stands in its row of the table (`action::table`), the
//! words it is found by as well. An action that is `Listed` there needs nothing here but its arm
//! in `why_not`.

use super::context::{NoteOffer, PaletteContext};
use super::title::Title;
use super::{Category, Entry, Target, audio_is_stop, push_entry};
use crate::action::table::{About, InPalette};
use crate::action::{Action, Pane};
use crate::app::ComposeMode;
use crate::identity::{Offer, Warning};
use crate::keymap::{self, Context};

pub(super) fn collect_actions(ctx: &PaletteContext, out: &mut Vec<Entry>) {
    for action in [
        Action::ApplyUpdate,
        Action::RestartWorker,
        Action::ReadNotice,
        Action::ShowCrashNote,
        Action::AcceptInvite,
        Action::DeclineInvite,
        Action::WithdrawKnock,
    ] {
        push_at_times(ctx, out, action);
    }
    if action_enabled(Action::CancelCompose, ctx) {
        let key = ctx
            .keymap
            .label_in(Context::Composer, Action::CancelCompose)
            .or_else(|| ctx.keymap.label_in(Context::Composer, Action::Back))
            .map(str::to_owned);
        push_action(ctx, out, Action::CancelCompose, key, 0);
    }
    // Esc closes a thread that is open.
    let key = ctx
        .keymap
        .label_for(Action::CloseThread)
        .or_else(|| ctx.keymap.label_in(Context::Timeline, Action::Back))
        .map(str::to_owned);
    push_action(ctx, out, Action::CloseThread, key, 0);

    collect_listed(ctx, out);

    for (action, group) in [
        (Action::EditLast, 0),
        (Action::ToggleUnread, 1),
        (Action::MarkAllRead, 1),
        (Action::PinMessage, 0),
        (Action::ForwardMessage, 0),
        (Action::DeleteWithReason, 0),
        (Action::UserInfo, 0),
        (Action::MessageDetails, 0),
        (Action::SaveForLater, 0),
        (Action::RemindMe, 0),
        (Action::OpenSaved, 0),
        (Action::CreatePoll, 0),
        (Action::OpenStickers, 0),
    ] {
        push_action(ctx, out, action, key_of(ctx, action), group);
    }
    // While the composer has the text focus only (a phone's keyboard is up then, and a
    // long press belongs to the system's text selection): the menu's "Line break" here,
    // where the palette keeps the keyboard and the field's focus.
    if action_enabled(Action::Newline, ctx) {
        let key = if ctx.platform.is_browser() {
            // The key a phone can latch on its key bar, as the composer's menu shows it.
            ctx.keymap
                .labels_from(Context::Composer, Action::Newline)
                .into_iter()
                .next_back()
        } else {
            ctx.keymap.label_in(Context::Composer, Action::Newline)
        };
        push_action(ctx, out, Action::Newline, key.map(str::to_owned), 0);
    }
    for action in [Action::CloseChat, Action::Doctor] {
        push_action(ctx, out, action, key_of(ctx, action), 1);
    }
    for action in [
        Action::DeclineCall,
        Action::GoToNewRoom,
        Action::GoToOldRoom,
        // With one person, only the way that fits them is offered.
        Action::AcceptIdentity,
        Action::WithdrawVerification,
        Action::IdentityChanges,
    ] {
        push_at_times(ctx, out, action);
    }
    for action in [Action::OpenGallery, Action::ArchiveRoom, Action::CatchUp] {
        push_action(ctx, out, action, key_of(ctx, action), 1);
    }
}

/// The actions that the table lists: those with a key in the order of the key map, then the
/// others.
fn collect_listed(ctx: &PaletteContext, out: &mut Vec<Entry>) {
    let bindings = ctx.keymap.bindings();
    let has_two = |action: Action| bindings.iter().filter(|b| b.action == action).count() > 1;
    let two_to_filter = has_two(Action::FocusRoomFilter);
    let two_to_open = has_two(Action::Open);
    let mut seen: Vec<Action> = Vec::new();
    for binding in bindings {
        let action = binding.action;
        let listed = action.facts().palette == InPalette::Listed;
        // Prefer the clearer binding when two default keys share an action: Ctrl-K over Alt-R
        // for finding/filtering rooms, and `o` over `v` for opening links/pictures/files.
        let clearer_one_comes =
            (action == Action::FocusRoomFilter && binding.label == "Alt-R" && two_to_filter)
                || (action == Action::Open && binding.label == "v" && two_to_open);
        if !listed || clearer_one_comes || seen.contains(&action) {
            continue;
        }
        seen.push(action);
        let key = Some(binding.label.to_string());
        let group = group_of(action, ctx);
        push_called(ctx, out, action, binding.description, key, group);
    }

    // Without a key: those whose default key the user took away, then those that never had one,
    // with the ones of a single pane before those that hold everywhere.
    let lost_theirs = keymap::DEFAULT.iter().map(|b| (b.action, b.description));
    let never_had_one = Context::ALL.into_iter().rev().flat_map(|context| {
        keymap::ACTIONS
            .iter()
            .filter(move |spec| spec.default_context == context)
            .map(|spec| (spec.action, spec.description))
    });
    for (action, description) in lost_theirs.chain(never_had_one) {
        if action.facts().palette != InPalette::Listed || seen.contains(&action) {
            continue;
        }
        seen.push(action);
        let group = group_of(action, ctx);
        push_called(ctx, out, action, description, None, group);
    }
}

/// The key an action is shown with.
fn key_of(ctx: &PaletteContext, action: Action) -> Option<String> {
    ctx.keymap.label_for(action).map(str::to_owned)
}

/// An action that is on offer only at times, and at the top then. Who has given it a key finds it
/// at any time, greyed.
fn push_at_times(ctx: &PaletteContext, out: &mut Vec<Entry>, action: Action) {
    let key = key_of(ctx, action);
    if key.is_some() || action_enabled(action, ctx) {
        push_action(ctx, out, action, key, 0);
    }
}

/// The entry of an action. `group` is its place while nothing is typed, 0 the top one; what is
/// greyed goes to the end.
fn push_action(
    ctx: &PaletteContext,
    out: &mut Vec<Entry>,
    action: Action,
    key: Option<String>,
    group: u8,
) {
    let description = keymap::action_spec(action).map_or("", |spec| spec.description);
    push_called(ctx, out, action, description, key, group);
}

/// The same with the description of its key, which may say it in other words than its row:
/// "View picture" for one of the two keys of "Open link, picture or file".
fn push_called(
    ctx: &PaletteContext,
    out: &mut Vec<Entry>,
    action: Action,
    description: &'static str,
    key: Option<String>,
    group: u8,
) {
    let title = title(action, description, ctx);
    // What is typed is compared with the subject, and the shorter one comes first: for these two
    // the dots do not count.
    let subject = match matches!(action, Action::DeclineInvite | Action::WithdrawKnock) {
        true => title.name().to_owned(),
        false => title.to_string(),
    };
    push_entry(
        out,
        Target::Action(action),
        Category::Action,
        title,
        key,
        subject,
        words(action, ctx),
        why_not(action, ctx),
        group,
    );
}

/// What an entry is found by besides its title: the words of its row, but for two that depend on
/// what is there now.
fn words(action: Action, ctx: &PaletteContext) -> &'static [&'static str] {
    if action == Action::Reply && ctx.selection.failed_retry {
        &["retry failed message", "reply"]
    } else if action == Action::Doctor && ctx.platform.is_browser() {
        &[
            "doctor",
            "diagnostics",
            "troubleshooting",
            "bug report",
            "browser",
            "does not work",
        ]
    } else {
        action.facts().words
    }
}

/// Whether the action can be done now. What cannot is listed greyed.
pub(super) fn action_enabled(action: Action, ctx: &PaletteContext) -> bool {
    why_not(action, ctx).is_none()
}

pub(super) const NO_ACCOUNT: &str = "the demo has no account to do this with";
const NO_ROOM: &str = "no room is open";
const NO_CHAT: &str = "no chat is open";
const NOT_IN_IT: &str = "you are not in this room yet";
const SELECT: &str = "select a message first";
const NONE_SELECTED: &str = "no message is selected";

/// Why nothing can be done with the room that room info would show, if so.
pub(super) fn why_not_this_room(ctx: &PaletteContext) -> Option<&'static str> {
    match &ctx.target {
        None => Some(NO_ROOM),
        Some((_, kind)) => kind.is_pending().then_some(NOT_IN_IT),
    }
}

/// Why the action cannot be done here, whatever is open or selected, if that is so: something is
/// missing on this machine, which the title says as well. In the demo, what needs an account comes
/// first: with what is missing it would still not go.
fn not_here(action: Action, ctx: &PaletteContext) -> Option<&'static str> {
    let without = |missing: Option<&'static str>| match ctx.connected {
        true => missing,
        false => Some(NO_ACCOUNT),
    };
    let missing = |offer: NoteOffer| match offer {
        NoteOffer::Unavailable(why) => Some(why),
        NoteOffer::NotThis
        | NoteOffer::Run
        | NoteOffer::Stop
        | NoteOffer::Hide
        | NoteOffer::Show => None,
    };
    let transcript = |offer: NoteOffer| match offer.possible() {
        true => None,
        false => without(missing(offer)),
    };
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "few actions need something installed"
    )]
    match action {
        // One that plays is stopped.
        Action::PlayAudio if ctx.audio.can_play || ctx.audio.active => None,
        Action::PlayAudio => without(ctx.audio.play_refused),
        Action::PlaybackSpeed => ctx.audio.speed_refused,
        Action::CatchUp => without(ctx.no_summary),
        // One that runs is stopped, whatever became of the recorder since.
        Action::RecordVoice if ctx.recording => None,
        Action::RecordVoice => ctx.record_refused,
        Action::Transcribe => transcript(ctx.notes.transcribe),
        Action::TranscribeAgain => transcript(ctx.notes.transcribe_again),
        // (The demo translates.)
        Action::Translate => missing(ctx.notes.translate),
        Action::TranslateAgain => missing(ctx.notes.translate_again),
        _ => None,
    }
}

/// Why the action cannot be done now, in a few words as they stand after what it is called; `None`
/// where it can. What cannot is listed greyed, and says this when it is chosen.
///
/// Every action is named, so that a new one has to be placed.
pub(super) fn why_not(action: Action, ctx: &PaletteContext) -> Option<&'static str> {
    if let Some(why) = not_here(action, ctx) {
        return Some(why);
    }
    let sel = ctx.selection;
    let in_pending = ctx.in_invite || ctx.in_knock;
    // With no chat open, nothing about the open chat would be performed; what the
    // picture viewer shows, or the video that plays over the chat, is not about it.
    let viewer = matches!(action, Action::Save | Action::OpenExternal) && ctx.viewer_saves;
    if ctx.chat_closed && action.needs_open_chat() && !viewer {
        return Some(NO_CHAT);
    }
    let unless = |can: bool, why: &'static str| (!can).then_some(why);
    // Of the selected message. That there is none comes before what is wrong with it.
    let message = |can: bool, why| unless(can, if sel.has_selection { why } else { SELECT });
    let in_open_room = || match ctx.has_room {
        true => in_pending.then_some(NOT_IN_IT),
        false => Some(NO_ROOM),
    };
    let to_write = || {
        let editing = matches!(ctx.compose_mode, ComposeMode::Edit(_));
        in_open_room().or(editing.then_some("finish or cancel the edit first"))
    };
    let note = |offer: NoteOffer, why| unless(offer.possible(), why);
    match action {
        Action::Reply => message(
            sel.has_selection && !sel.send_lost,
            "this message was not sent, and its file is gone",
        ),
        Action::Edit => message(
            sel.can_edit,
            match sel.own {
                true => "this message cannot be edited",
                false => "you can only edit your own messages",
            },
        ),
        Action::React | Action::MessageDetails => unless(sel.has_selection, SELECT),
        Action::Delete => message(
            sel.has_selection && sel.can_redact,
            "you cannot delete this message",
        ),
        // Where Delete is offered, on one's own messages: others' ask for a reason anyway.
        Action::DeleteWithReason => message(
            sel.has_selection && sel.can_redact && sel.own,
            match sel.can_redact {
                true => "with this message, \"Delete message\" asks for one",
                false => "you cannot delete this message",
            },
        ),
        Action::PinMessage => message(sel.can_pin, "this message cannot be pinned"),
        Action::ForwardMessage => message(sel.can_forward, "this message cannot be forwarded"),
        Action::RetryDecryption => {
            message(sel.undecryptable, "this message is not waiting for its key")
        }
        Action::UserInfo => message(sel.can_user_info, "it is not known who sent this message"),
        Action::SaveForLater => message(sel.can_keep, "this message cannot be saved for later"),
        Action::RemindMe => message(sel.can_keep, "you cannot be reminded of this message"),
        Action::OpenPinned | Action::Search | Action::ComposeInEditor => in_open_room(),
        // About the room that room info would show, as in the room's menu.
        Action::OpenThreads | Action::OpenGallery => why_not_this_room(ctx),
        Action::InviteUser => why_not_this_room(ctx).or(ctx
            .may_not_invite
            .then_some("you are not allowed to invite people here")),
        // (A summary needs its command too: `not_here`.)
        Action::ArchiveRoom | Action::CatchUp => {
            why_not_this_room(ctx).or(unless(ctx.connected, NO_ACCOUNT))
        }
        Action::Copy => message(sel.can_copy, "there is nothing to copy in this message"),
        Action::CopyCode => message(sel.can_copy_code, "there is no code in this message"),
        Action::Save | Action::OpenExternal => message(
            sel.can_save || ctx.viewer_saves,
            "there is no picture or file in this message",
        ),
        Action::PlayAudio => unless(
            ctx.audio.can_play || ctx.audio.active,
            "select a voice or audio message first",
        ),
        Action::PauseAudio => unless(
            ctx.audio.can_pause,
            match ctx.audio.active {
                true => "what plays cannot be paused",
                false => "nothing is playing",
            },
        ),
        Action::Transcribe => note(
            ctx.notes.transcribe,
            "select a voice or audio message first",
        ),
        Action::TranscribeAgain => note(
            ctx.notes.transcribe_again,
            "select a message that has a transcript first",
        ),
        Action::Translate => note(ctx.notes.translate, "select a message with text first"),
        Action::TranslateAgain => note(
            ctx.notes.translate_again,
            "select a message that has a translation first",
        ),
        Action::Open => message(sel.can_open, "there is nothing to open in this message"),
        Action::OpenThread => message(
            sel.can_open_thread,
            match (ctx.thread_open, in_pending) {
                (true, _) => "this is already a thread",
                (false, true) => NOT_IN_IT,
                (false, false) => "this message cannot have a thread now",
            },
        ),
        Action::JumpToReply => message(sel.can_jump_to_reply, "this message is not a reply"),
        Action::CloseThread => unless(ctx.thread_open, "no thread is open"),
        Action::EditLast => unless(
            ctx.can_edit_last,
            "there is no message of yours to edit here",
        ),
        Action::ToggleUnread => match ctx.open_unread {
            Some(_) => None,
            None => in_open_room().or(Some(NO_ROOM)),
        },
        Action::Attach | Action::PastePicture | Action::CreatePoll | Action::OpenStickers => {
            to_write()
        }
        // As attaching a file, except that one that runs is stopped.
        Action::RecordVoice => match ctx.recording {
            true => None,
            false => to_write(),
        },
        Action::PlayVoiceNote => unless(
            ctx.playing_voice_note || ctx.can_play_voice_note,
            "no recorded voice message waits here",
        ),
        Action::JumpToNewest | Action::JumpToOldest | Action::JumpToUnread => {
            unless(ctx.has_room, NO_ROOM).or(unless(ctx.has_messages, "there are no messages here"))
        }
        Action::CancelCompose => unless(
            !matches!(ctx.compose_mode, ComposeMode::Normal),
            "there is no reply or edit to cancel",
        ),
        // Only where the composer takes the text: it breaks the line there.
        Action::Newline => unless(
            ctx.focus == Pane::Composer && ctx.has_room && !ctx.chat_closed && !in_pending,
            "only while you write a message",
        ),
        Action::AcceptInvite | Action::DeclineInvite => {
            unless(ctx.in_invite, "no invitation is open")
        }
        Action::WithdrawKnock => unless(ctx.in_knock, "no request to join is open"),
        Action::RoomInfo | Action::LeaveRoom => unless(ctx.target.is_some(), NO_ROOM),
        Action::SpaceNext | Action::SpacePrev => {
            unless(!ctx.spaces.is_empty(), "you are not in any space")
        }
        Action::ApplyUpdate => unless(
            ctx.platform.is_browser() && ctx.update_offer,
            "there is no new build",
        ),
        Action::ShowCrashNote => unless(ctx.has_crash_note, "there is no crash note"),
        Action::ReadNotice => unless(ctx.notice_waits, "no notice is waiting"),
        Action::RestartWorker => unless(ctx.worker_can_restart, "the connection has not stopped"),
        Action::OpenCall => unless(ctx.can_open_call, "no call in progress"),
        Action::DeclineCall => unless(ctx.ringing_call, "no call is ringing"),
        Action::IdentityChanges | Action::AcceptIdentity | Action::WithdrawVerification => {
            why_not_identity(action, ctx)
        }
        // (Of the window about them, never listed.)
        Action::Identity(_) => Some(NO_CHANGED_IDENTITY),
        Action::LastRoom => unless(ctx.has_last_room, "no previous room"),
        Action::GoToNewRoom => unless(
            ctx.has_successor,
            "this room does not continue in another one",
        ),
        Action::GoToOldRoom => unless(
            ctx.has_predecessor,
            "this room does not continue an older one",
        ),
        Action::GoToNotSent => unless(
            ctx.has_not_sent,
            "nothing is held up here by something that was not sent",
        ),
        Action::JumpToDate | Action::SendNotice => {
            to_write().or(ctx.chat_closed.then_some(NO_CHAT))
        }
        Action::ContextMenu => unless(
            ctx.focus != Pane::Timeline || sel.has_selection,
            NONE_SELECTED,
        ),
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
        | Action::MarkAllRead
        | Action::Devices(_)
        | Action::SeekAudio(_)
        | Action::OpenSaved
        | Action::PlaybackSpeed
        | Action::Doctor => None,
    }
}

const NO_CHANGED_IDENTITY: &str = "nobody's identity has changed here";

/// [`why_not`] of what is done about people whose identity changed.
fn why_not_identity(action: Action, ctx: &PaletteContext) -> Option<&'static str> {
    // With several of them, a window asks who is meant.
    let warning = match &ctx.identity {
        None => return Some(NO_CHANGED_IDENTITY),
        Some(Offer::One { warning, .. }) => Some(*warning),
        Some(Offer::Lapsed(_)) => Some(Warning::Lapsed),
        Some(Offer::Many(_)) => None,
    };
    let withdraws = action == Action::WithdrawVerification;
    if withdraws && ctx.own_replaced {
        return Some("your own identity has changed, and that comes first");
    }
    if action == Action::IdentityChanges {
        return None;
    }
    match (warning?, withdraws) {
        (Warning::VerifiedChanged, false) => {
            Some("they were verified; withdraw that, or verify them again")
        }
        (Warning::Changed, true) => Some("they were not verified"),
        (Warning::Lapsed, _) => Some("verify them again instead"),
        (Warning::VerifiedChanged, true) | (Warning::Changed, false) => None,
    }
}

/// What an action is called now, with the reason where it cannot be done for want of something.
/// `description` is what its key or its row calls it.
#[expect(
    clippy::wildcard_enum_match_arm,
    reason = "every action is called something in the table; here are those that are called \
              otherwise at times"
)]
pub(super) fn title(action: Action, description: &'static str, ctx: &PaletteContext) -> Title {
    let ours = Title::ours;
    let described = || Title::ours(description);
    let noted = |title: Title, note: Option<&'static str>| match note {
        Some(note) => title.with(note),
        None => title,
    };
    let on_or_not = |on: bool| noted(described(), on.then_some("on"));
    match action {
        // They have no key, so the table does not say what they are called.
        Action::ApplyUpdate => ours("Reload for new build"),
        Action::RestartWorker => ours("Restart connection"),
        Action::ReadNotice => ours("Read the waiting notice"),
        Action::ShowCrashNote => ours("View last crash note"),

        Action::AcceptInvite => ours("Accept invite"),
        Action::DeclineInvite => ours("Decline invite…"),
        Action::WithdrawKnock => ours("Withdraw join request…"),
        Action::ForwardMessage => ours("Forward message…"),
        Action::GoToNewRoom => ours("Go to new room"),
        Action::GoToOldRoom => ours("Go to old room"),
        Action::CancelCompose => match ctx.compose_mode {
            ComposeMode::Reply(_) => ours("Cancel reply"),
            ComposeMode::Edit(_) => ours("Cancel edit"),
            ComposeMode::Normal => described(),
        },
        Action::Reply if ctx.selection.failed_retry => ours("Try sending again"),
        Action::PinMessage => match ctx.selection.pinned {
            true => ours("Unpin message"),
            false => ours("Pin message"),
        },
        Action::SaveForLater => match ctx.selection.kept {
            true => ours("Remove message from saved"),
            false => ours("Save message for later"),
        },
        Action::ToggleUnread => match ctx.open_unread {
            Some(true) => ours("Mark this room as read"),
            Some(false) | None => ours("Mark this room as unread"),
        },
        Action::FilterUnread => on_or_not(ctx.filter_unread),
        Action::FilterPeople => on_or_not(ctx.filter_people),
        // Stopping where something plays and `x` would stop it.
        Action::PlayAudio => match audio_is_stop(ctx.audio) {
            true => ours("Stop audio"),
            false => ours("Play voice or audio message"),
        },
        Action::PauseAudio => match ctx.audio.paused {
            true => ours("Resume audio"),
            false => ours("Pause audio"),
        },
        Action::PlaybackSpeed => {
            let speed = ctx.audio.speed.label();
            described().with(ctx.audio.speed_refused.unwrap_or(speed))
        }
        // Greyed with the reason where it is not set up.
        Action::Transcribe => note_title(ctx.notes.transcribe, crate::notes::NoteKind::Transcript),
        Action::Translate => note_title(ctx.notes.translate, crate::notes::NoteKind::Translation),
        Action::TranscribeAgain => again_title(ctx.notes.transcribe_again, description),
        Action::TranslateAgain => again_title(ctx.notes.translate_again, description),
        // Greyed with the reason where there is no summary command.
        Action::CatchUp => {
            ours("Catch up on unread messages").with(ctx.no_summary.unwrap_or("summary"))
        }
        // Stopping while one runs; otherwise greyed with the reason where the machine
        // has nothing to record with.
        Action::RecordVoice if ctx.recording => ours("Stop recording"),
        Action::RecordVoice => noted(described(), ctx.record_refused),
        Action::PlayVoiceNote if ctx.playing_voice_note => ours("Stop waiting voice message"),
        Action::ContextMenu if ctx.focus == Pane::Timeline && !ctx.selection.has_selection => {
            described().with(NONE_SELECTED)
        }
        Action::AcceptIdentity => match &ctx.identity {
            Some(Offer::One {
                name,
                warning: Warning::Changed,
            }) => Title::named(format!("Accept {}'s new identity", palette_name(name))),
            Some(
                Offer::One {
                    warning: Warning::VerifiedChanged | Warning::Lapsed,
                    ..
                }
                | Offer::Many(_)
                | Offer::Lapsed(_),
            )
            | None => described(),
        },
        Action::WithdrawVerification => match &ctx.identity {
            Some(Offer::One {
                name,
                warning: Warning::VerifiedChanged,
            }) => Title::named(format!(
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
            | None => described(),
        },
        _ => described(),
    }
}

/// A person's name in an entry's title: short enough to leave the words around it.
fn palette_name(name: &str) -> String {
    crate::text::truncate(name, 32)
}

/// The palette's name for transcribing or translating: what it would do now, or why it
/// is not on offer.
fn note_title(offer: NoteOffer, kind: crate::notes::NoteKind) -> Title {
    again_title(offer, offer.title(kind))
}

/// The same for making a transcript or a translation anew: it keeps its name, with the reason where
/// it is not set up.
fn again_title(offer: NoteOffer, description: &'static str) -> Title {
    let title = Title::ours(description);
    match offer {
        NoteOffer::Unavailable(why) => title.with(why),
        NoteOffer::NotThis
        | NoteOffer::Run
        | NoteOffer::Stop
        | NoteOffer::Hide
        | NoteOffer::Show => title,
    }
}

/// The place of a listed action while nothing is typed: 0, at the top, for what has to do with
/// what has the focus, and 1 for the rest.
fn group_of(action: Action, ctx: &PaletteContext) -> u8 {
    let here = match ctx.focus {
        Pane::Timeline => {
            action.facts().about == About::Message
                || matches!(
                    action,
                    Action::PlaybackSpeed
                        | Action::OpenPinned
                        | Action::OpenThreads
                        | Action::JumpToNewest
                        | Action::JumpToOldest
                )
        }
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
                | Action::ComposeInEditor
                | Action::FocusRoomFilter
        ),
    };
    // A call that can be joined is on offer wherever the focus is.
    u8::from(!here && action != Action::OpenCall)
}
