//! The palette's entries for actions: which are listed and in which order, what each is called
//! now, and whether it can be done now.
//!
//! What is true of an action at any time stands in its row of the table (`action::table`), the
//! words it is found by as well. An action that is `Listed` there needs nothing here but its arm
//! in `action_enabled`.

use super::context::{NoteOffer, PaletteContext};
use super::{Category, Entry, Target, audio_is_stop, push_entry};
use crate::action::table::{About, InPalette};
use crate::action::{Action, Pane};
use crate::app::ComposeMode;
use crate::identity::{Offer, Warning};
use crate::keymap::{self, Context};
use std::borrow::Cow;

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
    description: &str,
    key: Option<String>,
    group: u8,
) {
    let title = title(action, description, ctx);
    // What is typed is compared with the subject, and the shorter one comes first: for these two
    // the dots do not count.
    let subject = match matches!(action, Action::DeclineInvite | Action::WithdrawKnock) {
        true => title.trim_end_matches('…'),
        false => &title,
    };
    push_entry(
        out,
        Target::Action(action),
        Category::Action,
        &*title,
        key,
        subject,
        words(action, ctx),
        action_enabled(action, ctx),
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
///
/// Every action is named, so that a new one has to be placed.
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
        Action::TranscribeAgain => ctx.notes.transcribe_again.possible(),
        Action::TranslateAgain => ctx.notes.translate_again.possible(),
        Action::Translate => ctx.notes.translate.possible(),
        Action::Open => sel.can_open,
        Action::OpenThread => sel.can_open_thread,
        Action::JumpToReply => sel.can_jump_to_reply,
        Action::CloseThread => ctx.thread_open,
        Action::EditLast => ctx.can_edit_last,
        Action::ToggleUnread => ctx.open_unread.is_some(),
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
        Action::GoToNotSent => ctx.has_not_sent,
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
        | Action::MarkAllRead
        | Action::Devices(_)
        | Action::SeekAudio(_)
        | Action::OpenSaved
        | Action::Doctor => true,
    }
}

/// What an action is called now. `description` is what its key or its row calls it.
#[expect(
    clippy::wildcard_enum_match_arm,
    reason = "every action is called something in the table; here are those that are called \
              otherwise at times"
)]
pub(super) fn title<'a>(
    action: Action,
    description: &'a str,
    ctx: &PaletteContext,
) -> Cow<'a, str> {
    let on_or_not = |on: bool| match on {
        true => Cow::Owned(format!("{description} (on)")),
        false => Cow::Borrowed(description),
    };
    match action {
        // They have no key, so the table does not say what they are called.
        Action::ApplyUpdate => "Reload for new build".into(),
        Action::RestartWorker => "Restart connection".into(),
        Action::ReadNotice => "Read the waiting notice".into(),
        Action::ShowCrashNote => "View last crash note".into(),

        Action::AcceptInvite => "Accept invite".into(),
        Action::DeclineInvite => "Decline invite…".into(),
        Action::WithdrawKnock => "Withdraw join request…".into(),
        Action::ForwardMessage => "Forward message…".into(),
        Action::GoToNewRoom => "Go to new room".into(),
        Action::GoToOldRoom => "Go to old room".into(),
        Action::CancelCompose => match ctx.compose_mode {
            ComposeMode::Reply(_) => "Cancel reply".into(),
            ComposeMode::Edit(_) => "Cancel edit".into(),
            ComposeMode::Normal => Cow::Borrowed(description),
        },
        Action::Reply if ctx.selection.failed_retry => "Try sending again".into(),
        Action::PinMessage => match ctx.selection.pinned {
            true => "Unpin message".into(),
            false => "Pin message".into(),
        },
        Action::SaveForLater => match ctx.selection.kept {
            true => "Remove message from saved".into(),
            false => "Save message for later".into(),
        },
        Action::ToggleUnread => match ctx.open_unread {
            Some(true) => "Mark this room as read".into(),
            Some(false) | None => "Mark this room as unread".into(),
        },
        Action::FilterUnread => on_or_not(ctx.filter_unread),
        Action::FilterPeople => on_or_not(ctx.filter_people),
        // Stopping where something plays and `x` would stop it.
        Action::PlayAudio => match audio_is_stop(ctx.audio) {
            true => "Stop audio".into(),
            false => "Play voice or audio message".into(),
        },
        Action::PauseAudio => match ctx.audio.paused {
            true => "Resume audio".into(),
            false => "Pause audio".into(),
        },
        Action::PlaybackSpeed => Cow::Owned(match ctx.audio.speed_refused {
            Some(why) => format!("{description} ({why})"),
            None => format!("{description} ({})", ctx.audio.speed.label()),
        }),
        // Greyed with the reason where it is not set up.
        Action::Transcribe => note_title(ctx.notes.transcribe, crate::notes::NoteKind::Transcript),
        Action::Translate => note_title(ctx.notes.translate, crate::notes::NoteKind::Translation),
        Action::TranscribeAgain => again_title(ctx.notes.transcribe_again, description),
        Action::TranslateAgain => again_title(ctx.notes.translate_again, description),
        // Greyed with the reason where there is no summary command.
        Action::CatchUp => match ctx.no_summary {
            Some(why) => Cow::Owned(format!("Catch up on unread messages ({why})")),
            None => "Catch up on unread messages (summary)".into(),
        },
        // Stopping while one runs; otherwise greyed with the reason where the machine
        // has nothing to record with.
        Action::RecordVoice if ctx.recording => "Stop recording".into(),
        Action::RecordVoice => match ctx.record_refused {
            Some(why) => Cow::Owned(format!("{description} ({why})")),
            None => Cow::Borrowed(description),
        },
        Action::PlayVoiceNote if ctx.playing_voice_note => "Stop waiting voice message".into(),
        Action::ContextMenu if ctx.focus == Pane::Timeline && !ctx.selection.has_selection => {
            Cow::Owned(format!("{description} (no message is selected)"))
        }
        Action::AcceptIdentity => match &ctx.identity {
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
        Action::WithdrawVerification => match &ctx.identity {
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
        _ => Cow::Borrowed(description),
    }
}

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

/// The same for making a transcript or a translation anew: it keeps its name, with the reason where
/// it is not set up.
fn again_title(offer: NoteOffer, description: &str) -> Cow<'_, str> {
    match offer {
        NoteOffer::Unavailable(why) => Cow::Owned(format!("{description} ({why})")),
        NoteOffer::NotThis
        | NoteOffer::Run
        | NoteOffer::Stop
        | NoteOffer::Hide
        | NoteOffer::Show => Cow::Borrowed(description),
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
