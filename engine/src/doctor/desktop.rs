//! The section "Desktop" of the doctor's report: the services and programs outside the app that it
//! uses, for notifications, the clipboard, opening files and links, sound, videos, transcripts,
//! translations, the summary of a room, the editor and the key of the store.
//!
//! What does not work is told with the reason, or with what to install. Where the app does without
//! (nothing is set up to translate, say) that is a remark; what a desktop should have, and what is
//! set up and is not there, counts as missing. A command of the user's own is never named.

use super::{Audio, Facts, Level, Line, Recording, Section, Summary, fine, with};
use crate::matrix::SecretStoreMode;
use crate::notify::NotifyMode;

/// The `secret_store` setting as it is written in the config.
fn secret_store_name(mode: SecretStoreMode) -> &'static str {
    match mode {
        SecretStoreMode::Auto => "auto",
        SecretStoreMode::Keyring => "keyring",
        SecretStoreMode::File => "file",
    }
}

/// Converting HEVC videos is optional: without it they go as they are, which most
/// players play, and that is a remark only.
fn video_line(found: Option<crate::transcode::Found>) -> Line {
    use crate::transcode::Found;
    const LABEL: &str = "Converting HEVC videos";
    const AS_THEY_ARE: &str = "HEVC videos go as they are, and Signal Desktop may not play them";
    match found {
        Some(Found::Ready { tone_map: true }) => fine(LABEL, "ffmpeg with libx264"),
        Some(Found::Ready { tone_map: false }) => with(
            LABEL,
            "ffmpeg with libx264",
            Level::Note,
            "without its zscale and tonemap filters, HDR videos come out pale",
        ),
        None => with(
            LABEL,
            "ffmpeg",
            Level::Fine,
            "whether it has libx264 is asked when an HEVC video is attached",
        ),
        Some(Found::NoH264) => with(
            LABEL,
            "not possible",
            Level::Note,
            &format!("ffmpeg has no libx264: {AS_THEY_ARE}"),
        ),
        Some(Found::NoFfmpeg) => with(
            LABEL,
            "not possible",
            Level::Note,
            &format!("ffmpeg was not found: {AS_THEY_ARE}"),
        ),
    }
}

/// Transcribing is optional: nothing set up is a remark, something set up wrongly is
/// worth an exclamation mark.
fn transcribe_line(found: crate::notes::TranscribeFound) -> Line {
    use crate::notes::{NoTranscriber, TranscribeFound};
    const LABEL: &str = "Transcribing voice messages";
    match found {
        TranscribeFound::Whisper { ffmpeg: true } => fine(LABEL, "whisper-cli, with ffmpeg"),
        TranscribeFound::Whisper { ffmpeg: false } => with(
            LABEL,
            "whisper-cli",
            Level::Note,
            "ffmpeg was not found: the file goes to whisper-cli as it is, which reads Ogg/Opus (most voice messages) only if built with FFmpeg support",
        ),
        TranscribeFound::Own => fine(LABEL, "a command of your own"),
        TranscribeFound::Not(why @ NoTranscriber::NoProgram) => with(
            LABEL,
            "not offered",
            Level::Note,
            &format!("{} (optional: whisper.cpp)", why.message()),
        ),
        TranscribeFound::Not(why @ NoTranscriber::NoModel) => with(
            LABEL,
            "not offered",
            Level::Note,
            &format!("whisper-cli is there; {}", why.message()),
        ),
        TranscribeFound::Not(why) => with(LABEL, "not possible", Level::Missing, why.message()),
    }
}

fn translate_line(found: crate::notes::TranslateFound) -> Line {
    use crate::notes::{NoTranslator, TranslateFound};
    const LABEL: &str = "Translating messages";
    match found {
        TranslateFound::Own => with(
            LABEL,
            "a command of your own",
            Level::Note,
            "a message's text is handed to it when you ask; if it asks a service, the text leaves this machine",
        ),
        TranslateFound::Not(NoTranslator::NotSet) => with(
            LABEL,
            "not offered",
            Level::Note,
            "translate_command names no program (optional)",
        ),
        TranslateFound::Not(why) => with(LABEL, "not possible", Level::Missing, why.message()),
    }
}

pub(super) fn desktop(facts: &Facts) -> Section {
    let mut lines = Vec::new();
    let resolved = match facts.notifications {
        NotifyMode::Auto if facts.session_bus && !facts.ssh => NotifyMode::Desktop,
        NotifyMode::Auto => NotifyMode::Terminal,
        other @ (NotifyMode::Desktop | NotifyMode::Terminal | NotifyMode::Off) => other,
    };
    lines.push(match resolved {
        NotifyMode::Off => with(
            "Notifications",
            "off",
            Level::Note,
            "turned off in the settings",
        ),
        NotifyMode::Desktop if !facts.session_bus => with(
            "Notifications",
            "desktop service",
            Level::Missing,
            "no session bus found, so the desktop's service cannot be reached",
        ),
        NotifyMode::Desktop => fine("Notifications", "desktop service"),
        NotifyMode::Auto | NotifyMode::Terminal if facts.notifications == NotifyMode::Auto => with(
            "Notifications",
            "through the terminal",
            Level::Note,
            if facts.ssh {
                "over SSH the desktop's service is not used"
            } else {
                "no session bus found"
            },
        ),
        NotifyMode::Auto | NotifyMode::Terminal => fine("Notifications", "through the terminal"),
    });
    if facts.do_not_disturb {
        lines.push(with(
            "Do not disturb",
            "on",
            Level::Note,
            "nothing is announced until it is turned off",
        ));
    }
    lines.push(
        match (facts.wayland, facts.x11, facts.wl_paste, facts.xclip) {
            (true, _, true, _) => fine("Pasting a picture", "wl-paste"),
            (_, true, _, true) => fine("Pasting a picture", "xclip"),
            (true, _, false, _) => with(
                "Pasting a picture",
                "not possible",
                Level::Missing,
                "install wl-clipboard",
            ),
            (false, true, _, false) => with(
                "Pasting a picture",
                "not possible",
                Level::Missing,
                "install xclip",
            ),
            (false, false, _, _) => with(
                "Pasting a picture",
                "not possible",
                Level::Note,
                "no desktop session here",
            ),
        },
    );
    lines.push(if facts.opener {
        fine("Opening files and links", "xdg-open")
    } else {
        with(
            "Opening files and links",
            "not possible",
            Level::Missing,
            "xdg-open was not found (the package xdg-utils)",
        )
    });
    lines.push(match facts.audio {
        _ if facts.ssh => with(
            "Playing voice messages",
            "not offered",
            Level::Note,
            "over SSH the sound would play on the far machine; the file can be saved",
        ),
        Audio::Known(crate::audio::Kind::Mpv) => fine("Playing voice messages", "mpv"),
        Audio::Known(kind) => with(
            "Playing voice messages",
            kind.program(),
            Level::Note,
            "plays and stops; pause and seek need mpv",
        ),
        Audio::Own => with(
            "Playing voice messages",
            "a command of your own",
            Level::Note,
            "plays and stops; pause and seek need mpv",
        ),
        Audio::NoneFound => with(
            "Playing voice messages",
            "not possible",
            Level::Missing,
            "none of mpv, ffplay, pw-play, paplay, aplay was found",
        ),
        Audio::OwnMissing => with(
            "Playing voice messages",
            "not possible",
            Level::Missing,
            "the command named by audio_player was not found",
        ),
    });
    lines.push(match facts.recording {
        Recording::Known(capture, encoder) => fine(
            "Recording voice messages",
            format!("{} and {}", capture.program(), encoder.program()),
        ),
        Recording::Own(encoder) => fine(
            "Recording voice messages",
            format!("a command of your own and {}", encoder.program()),
        ),
        Recording::OverSsh => with(
            "Recording voice messages",
            "not offered",
            Level::Note,
            "over SSH the far machine's microphone would record; audio_recorder can name a recorder all the same",
        ),
        Recording::NoMicrophone => with(
            "Recording voice messages",
            "not offered",
            Level::Note,
            "no microphone was seen; if there is one, name a recorder in audio_recorder",
        ),
        Recording::NoRecorder => with(
            "Recording voice messages",
            "not possible",
            Level::Missing,
            "none of parec, parecord, pw-record, ffmpeg, arecord was found with its sound server",
        ),
        Recording::NoEncoder => with(
            "Recording voice messages",
            "not possible",
            Level::Missing,
            "no encoder: neither opusenc (the package opus-tools) nor ffmpeg was found",
        ),
        Recording::OwnMissing => with(
            "Recording voice messages",
            "not possible",
            Level::Missing,
            "the command named by audio_recorder was not found",
        ),
    });
    lines.push(transcribe_line(facts.transcribe));
    lines.push(translate_line(facts.translate));
    lines.push(video_line(facts.video));
    lines.push(match facts.summary {
        Summary::Own => fine("Catching up on a room", "a command of your own"),
        Summary::NotSet => with(
            "Catching up on a room",
            "not offered",
            Level::Note,
            "summary_command names no program to summarise with",
        ),
        Summary::Missing => with(
            "Catching up on a room",
            "not possible",
            Level::Missing,
            "the command named by summary_command was not found",
        ),
    });
    lines.push(if facts.editor_set {
        fine("Writing in an editor", "VISUAL or EDITOR names one")
    } else {
        with(
            "Writing in an editor",
            "not possible",
            Level::Note,
            "neither VISUAL nor EDITOR names an editor",
        )
    });
    lines.push(match facts.secret_store {
        SecretStoreMode::File => fine("Store key kept", "in a file (secret_store = file)"),
        SecretStoreMode::Keyring => with(
            "Store key kept",
            "in the system keyring (secret_store = keyring)",
            Level::Fine,
            "without the desktop session (over SSH, on a console) the account cannot be opened",
        ),
        SecretStoreMode::Auto => with(
            "Store key kept",
            format!(
                "keyring or file (secret_store = {})",
                secret_store_name(facts.secret_store)
            ),
            Level::Fine,
            "the system keyring when it answers, else a file",
        ),
    });
    Section {
        title: "Desktop",
        lines,
    }
}

#[cfg(test)]
mod tests;
