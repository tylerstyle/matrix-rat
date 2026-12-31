//! The settings for transcripts and translations: the commands, the model, the language. A command
//! is looked for as soon as it is set, and the user is told whether it was found; it is never run
//! for that.
//!
//! The two functions for a typed setting serve all of these, also those of other parts of the app
//! ([`App::setting_text`], [`App::set_setting_text`]).

use super::NotesState;
use crate::app::App;
use crate::modal::TextSetting;
use crate::notes::{self, NoTranslator, Transcriber};

impl NotesState {
    /// What the settings show for the transcribe command.
    pub fn transcribe_text(&self) -> String {
        let auto = crate::audio::is_auto(&self.transcribe_command);
        match (&self.transcriber, auto) {
            (
                Ok(Transcriber::Whisper {
                    ffmpeg: Some(_), ..
                }),
                _,
            ) => "auto: whisper-cli, with ffmpeg".to_owned(),
            (Ok(Transcriber::Whisper { ffmpeg: None, .. }), _) => "auto: whisper-cli".to_owned(),
            (Err(why), true) => format!("auto: {}", why.message()),
            (Ok(_), _) => crate::text::sanitize_line(self.transcribe_command.trim()),
            (Err(_), false) => format!(
                "{} (not found)",
                crate::text::sanitize_line(self.transcribe_command.trim())
            ),
        }
    }

    /// What the settings show for the translate command.
    pub fn translate_text(&self) -> String {
        let command = crate::text::sanitize_line(self.translate_command.trim());
        match &self.translator {
            Ok(_) => command,
            Err(NoTranslator::NotSet) => "(not set)".to_owned(),
            Err(_) => format!("{command} (not found)"),
        }
    }
}

impl App {
    /// A typed setting as it is edited.
    pub(in crate::app) fn setting_text(&self, setting: TextSetting) -> String {
        match setting {
            TextSetting::DownloadDir => self.download_dir.clone(),
            TextSetting::AudioPlayer => self.audio.setting.clone(),
            TextSetting::AudioRecorder => self.audio.recorder_setting.clone(),
            TextSetting::TranscribeCommand => self.notes.transcribe_command.clone(),
            TextSetting::TranscribeModel => self.notes.transcribe_model.clone(),
            TextSetting::TranslateCommand => self.notes.translate_command.clone(),
            TextSetting::TranslateLanguage => notes::language(&self.notes.translate_language),
            TextSetting::SummaryCommand => self.collect.summary_setting().to_owned(),
        }
    }

    /// Enter in the field of a typed setting.
    pub(in crate::app) fn set_setting_text(&mut self, setting: TextSetting, text: &str) {
        match setting {
            TextSetting::DownloadDir => self.set_download_dir(text),
            TextSetting::AudioPlayer => self.set_audio_player(text),
            TextSetting::AudioRecorder => self.set_audio_recorder(text),
            TextSetting::TranscribeCommand => self.set_transcribe_command(text),
            TextSetting::TranscribeModel => self.set_transcribe_model(text),
            TextSetting::TranslateCommand => self.set_translate_command(text),
            TextSetting::TranslateLanguage => self.set_translate_language(text),
            TextSetting::SummaryCommand => self.set_summary_command(text),
        }
    }

    /// Enter on one of the text rows of the settings: kept, and looked up at once.
    pub(in crate::app) fn set_transcribe_command(&mut self, text: &str) {
        let setting = if crate::audio::is_auto(text) {
            "auto".to_owned()
        } else {
            text.trim().to_owned()
        };
        self.notes.transcribe_command = setting.clone();
        self.save_setting("transcribe_command", setting);
        self.look_up_transcriber();
    }

    pub(in crate::app) fn set_transcribe_model(&mut self, text: &str) {
        let setting = text.trim().to_owned();
        self.notes.transcribe_model = setting.clone();
        self.save_setting("transcribe_model", setting);
        self.look_up_transcriber();
    }

    fn look_up_transcriber(&mut self) {
        self.notes.transcriber = self
            .probes
            .transcriber(&self.notes.transcribe_command, &self.notes.transcribe_model);
        let said = match &self.notes.transcriber {
            Ok(Transcriber::Whisper {
                ffmpeg: Some(_), ..
            }) => "Voice and audio are transcribed with whisper-cli (and ffmpeg)".to_owned(),
            Ok(Transcriber::Whisper { ffmpeg: None, .. }) => {
                "Voice and audio are transcribed with whisper-cli".to_owned()
            }
            Ok(Transcriber::Own { .. }) => {
                "Voice and audio are transcribed with your command".to_owned()
            }
            Err(why) => format!("Transcribing is not offered: {}", why.message()),
        };
        self.show_toast(said);
    }

    pub(in crate::app) fn set_translate_command(&mut self, text: &str) {
        let setting = text.trim().to_owned();
        self.notes.translator = self.probes.translator(&setting);
        self.notes.translate_command = setting.clone();
        self.save_setting("translate_command", setting);
        let said = match &self.notes.translator {
            Ok(_) => format!(
                "Messages are translated into {} with your command",
                notes::language(&self.notes.translate_language)
            ),
            Err(why) => format!("Translating is not offered: {}", why.message()),
        };
        self.show_toast(said);
    }

    pub(in crate::app) fn set_translate_language(&mut self, text: &str) {
        let setting = notes::language(text);
        if text.trim().starts_with('-') {
            self.show_toast("A language cannot start with \"-\": it would read as an option");
        }
        // Translations into the language before are not shown as the current ones.
        self.notes.notes.rev += 1;
        self.notes.translate_language = setting.clone();
        self.save_setting("translate_language", setting);
    }

    /// For the doctor: what the settings come to, without the commands themselves.
    pub(in crate::app) fn notes_found(&self) -> (notes::TranscribeFound, notes::TranslateFound) {
        (
            notes::TranscribeFound::of(&self.notes.transcriber),
            notes::TranslateFound::of(&self.notes.translator),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::notes::tests::{bare_app, toast};

    #[test]
    fn the_settings_show_what_is_found_and_never_run_anything() {
        let (mut app, _commands) = bare_app(Vec::new());
        assert_eq!(app.notes.translate_text(), "(not set)");
        assert!(app.notes.transcribe_text().starts_with("auto: "));
        app.set_translate_command("no-such-translator-x --to {lang}");
        assert!(app.notes.translate_text().ends_with("(not found)"));
        assert!(toast(&app).starts_with("Translating is not offered"));
        app.set_translate_command("sh -c cat");
        assert_eq!(app.notes.translate_text(), "sh -c cat");
        assert!(toast(&app).contains("translated into en"));
        app.set_translate_language("  Brazilian Portuguese ");
        assert_eq!(app.notes.translate_language, "Brazilian Portuguese");
        // Nothing typed: the default again.
        app.set_translate_language(" ");
        assert_eq!(app.notes.translate_language, "en");
        app.set_transcribe_command("no-such-transcriber-x");
        assert!(app.notes.transcribe_text().ends_with("(not found)"));
        app.set_transcribe_command("sh");
        assert_eq!(app.notes.transcribe_text(), "sh");
        assert!(toast(&app).contains("your command"));
        app.set_transcribe_command(" AUTO ");
        assert_eq!(app.notes.transcribe_command, "auto");
        // Debug output says nothing of the commands, owner, or files.
        app.load_notes("@alice:example.org");
        app.set_translate_command("sh -c 'secret-key' /home/alice");
        app.set_transcribe_model("/home/alice/model.bin");
        let shown = format!("{:?}", app.notes);
        assert!(
            !shown.contains("secret-key") && !shown.contains("alice"),
            "{shown}"
        );
    }

    #[test]
    fn a_language_that_reads_as_an_option_is_refused_in_the_settings_and_the_config() {
        let (mut app, _commands) = bare_app(Vec::new());
        app.set_translate_language("--engine=other");
        assert_eq!(app.notes.translate_language, "en");
        assert!(toast(&app).contains("cannot start with"));
        let config = crate::config::Config {
            translate_language: "-x".into(),
            ..Default::default()
        };
        assert_eq!(
            NotesState::new(&config, &crate::probes::TestProbes::default()).translate_language,
            "en"
        );
    }
}
