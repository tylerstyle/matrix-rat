//! What is said of an entry that cannot be done, where that takes more than a demo to come by.

use super::*;
use crate::identity::{Offer, Warning};
use crate::manage::Click;
use crate::model::RoomKind;

type Case = (fn(&mut PaletteContext), Action, &'static str);

/// What is said of the entry of `action` when it is chosen.
fn said(ctx: &PaletteContext, action: Action) -> Option<String> {
    let palette = Palette::open(ctx.clone());
    let mut entries = palette.entries.iter();
    let entry = entries.find(|entry| entry.target == Target::Action(action));
    let entry = entry.unwrap_or_else(|| panic!("{action:?} is not in the palette"));
    entry.refusal()
}

fn with_an_account() -> PaletteContext {
    let mut ctx = sample_context();
    ctx.connected = true;
    ctx.no_summary = None;
    ctx.focus = Pane::Timeline;
    // (So that those are listed as well which otherwise only show when they can be done.)
    ctx.keymap = a_key_for_every_action();
    ctx
}

fn all_say(cases: &[Case]) {
    let mut wrong = Vec::new();
    for (arrange, action, expected) in cases {
        let mut ctx = with_an_account();
        arrange(&mut ctx);
        let said = said(&ctx, *action);
        if said.as_deref() != Some(*expected) {
            wrong.push(format!("{said:?} instead of {expected:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

fn selected(ctx: &mut PaletteContext) {
    ctx.selection.has_selection = true;
}

fn alice_has_changed(ctx: &mut PaletteContext, warning: Warning) {
    let name = "Alice".to_owned();
    ctx.identity = Some(Offer::One { name, warning });
}

#[test]
fn what_may_not_be_done_with_a_room_or_a_message_is_told_apart() {
    fn in_a_space_of_others(ctx: &mut PaletteContext) {
        ctx.space_facts.selected = Some(("Rats".to_owned(), false));
        ctx.space_facts.in_selected = true;
        ctx.spaces.push(SpaceItem {
            index: 0,
            id: "!rats:x".to_owned(),
            name: "Rats".to_owned(),
            unread: SpaceUnread::default(),
            active: true,
        });
    }
    all_say(&[
        (
            |ctx| ctx.may_not_invite = true,
            Action::InviteUser,
            "Invite someone to rust: you are not allowed to invite people here",
        ),
        (
            in_a_space_of_others,
            Action::Manage(Click::AddRoomToSpace),
            "Add a room to Rats: you may not change this space",
        ),
        (
            in_a_space_of_others,
            Action::Manage(Click::RemoveFromSpace),
            "Remove rust from Rats: you may not change this space",
        ),
        (
            |ctx| {
                selected(ctx);
                ctx.selection.can_redact = true;
            },
            Action::DeleteWithReason,
            "Delete with a reason: with this message, \"Delete message\" asks for one",
        ),
        (
            selected,
            Action::DeleteWithReason,
            "Delete with a reason: you cannot delete this message",
        ),
        (
            selected,
            Action::SaveForLater,
            "Save message for later: this message cannot be saved for later",
        ),
        (
            selected,
            Action::RemindMe,
            "Remind me of this message: you cannot be reminded of this message",
        ),
    ]);
}

#[test]
fn why_a_message_opens_no_thread_goes_by_what_is_in_the_way() {
    all_say(&[
        (
            |_| {},
            Action::OpenThread,
            "Open the message's thread: select a message first",
        ),
        (
            selected,
            Action::OpenThread,
            "Open the message's thread: this message cannot have a thread now",
        ),
        (
            |ctx| {
                selected(ctx);
                ctx.thread_open = true;
            },
            Action::OpenThread,
            "Open the message's thread: this is already a thread",
        ),
        // (A room that one is invited to can show some of its messages.)
        (
            |ctx| {
                selected(ctx);
                ctx.in_invite = true;
            },
            Action::OpenThread,
            "Open the message's thread: you are not in this room yet",
        ),
    ]);
}

#[test]
fn what_is_said_of_a_changed_identity_reads_as_one_sentence() {
    all_say(&[
        (
            |ctx| {
                alice_has_changed(ctx, Warning::VerifiedChanged);
                ctx.own_replaced = true;
            },
            Action::WithdrawVerification,
            "Withdraw the verification of Alice: your own identity has changed, and that comes \
             first",
        ),
        (
            |ctx| alice_has_changed(ctx, Warning::VerifiedChanged),
            Action::AcceptIdentity,
            "Accept a changed identity: they were verified; withdraw that, or verify them again",
        ),
        (
            |ctx| alice_has_changed(ctx, Warning::Changed),
            Action::WithdrawVerification,
            "Withdraw a verification: they were not verified",
        ),
    ]);
}

/// With a voice message selected it was "select a voice or audio message first", where there was no
/// player for it or no account to fetch it with.
#[test]
fn a_sound_is_asked_for_only_where_one_could_be_played_or_transcribed() {
    const DEMO: &str = "the demo has no account to do this with";
    const SELECT: &str = "select a voice or audio message first";
    let no_player = Some("no audio player found");
    let no_command = NoteOffer::Unavailable("set transcribe_command first");
    for (connected, missing, plays, transcribes) in [
        (false, false, DEMO, DEMO),
        (false, true, DEMO, DEMO),
        (
            true,
            true,
            "no audio player found",
            "set transcribe_command first",
        ),
        (true, false, SELECT, SELECT),
    ] {
        let mut ctx = with_an_account();
        ctx.connected = connected;
        if missing {
            ctx.audio.play_refused = no_player;
            ctx.notes.transcribe = no_command;
            ctx.notes.transcribe_again = no_command;
        }
        let at = format!("connected: {connected}, something is missing: {missing}");
        let why = |action| said(&ctx, action).expect("it cannot be done");
        assert_eq!(
            why(Action::PlayAudio),
            format!("Play voice or audio message: {plays}"),
            "{at}"
        );
        assert_eq!(
            why(Action::Transcribe),
            format!("Transcribe voice or audio message: {transcribes}"),
            "{at}"
        );
        // One that has a transcript is what the other one wants.
        let again = why(Action::TranscribeAgain);
        let wants = transcribes.replace("voice or audio message", "message that has a transcript");
        assert_eq!(again, format!("Transcribe again: {wants}"), "{at}");

        // What plays can be stopped whatever is missing by now, and what there is can be shown.
        ctx.audio.active = true;
        ctx.notes.transcribe = NoteOffer::Show;
        assert_eq!(said(&ctx, Action::PlayAudio), None, "{at}");
        assert_eq!(said(&ctx, Action::Transcribe), None, "{at}");
    }
}

#[test]
fn what_is_missing_on_this_machine_is_named_unless_it_would_not_help() {
    all_say(&[
        (
            |ctx| ctx.audio.speed_refused = Some("needs mpv or ffplay"),
            Action::PlaybackSpeed,
            "Audio playback speed: needs mpv or ffplay",
        ),
        (
            |ctx| ctx.record_refused = Some("no microphone found"),
            Action::RecordVoice,
            "Record a voice message: no microphone found",
        ),
        (
            |ctx| ctx.no_summary = Some("set summary_command first"),
            Action::CatchUp,
            "Catch up on unread messages: set summary_command first",
        ),
        (
            |ctx| {
                ctx.no_summary = Some("set summary_command first");
                ctx.connected = false;
            },
            Action::CatchUp,
            "Catch up on unread messages: the demo has no account to do this with",
        ),
    ]);
}

/// The end of a room's name was taken for the reason that stands after the title, or for its dots,
/// and was left out.
#[test]
fn a_room_is_named_whole_however_its_name_ends() {
    let not_in_it = "you are not in this room yet";
    for name in [
        "x (not allowed)",
        "x (you are not in this room yet)",
        "Wait for it…",
        "A room with far more letters than there is room for",
    ] {
        let mut ctx = with_an_account();
        ctx.target = Some((name.to_owned(), RoomKind::Invite));
        // (As the title has it, where that is shorter.)
        let shown = crate::text::truncate(name, 30);
        for (action, called) in [
            (Action::Manage(Click::Favourite), "Favourite on/off for"),
            (
                Action::Manage(Click::LowPriority),
                "Low priority on/off for",
            ),
            (Action::InviteUser, "Invite someone to"),
        ] {
            let expected = format!("{called} {shown}: {not_in_it}");
            assert_eq!(said(&ctx, action), Some(expected));
        }
        ctx.target = Some((name.to_owned(), RoomKind::Room));
        ctx.may_not_invite = true;
        let expected =
            format!("Invite someone to {shown}: you are not allowed to invite people here");
        assert_eq!(said(&ctx, Action::InviteUser), Some(expected));
        let title = format!(
            "Invite someone to {}… (not allowed)",
            shown.trim_end_matches('…')
        );
        assert_eq!(listed(&ctx, Action::InviteUser), (title, false));
    }
}
