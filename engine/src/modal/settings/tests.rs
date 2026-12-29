use super::Setting;
use crate::keymap::Keymap;

#[test]
fn a_setting_names_the_key_that_is_bound_and_none_where_there_is_none() {
    let platform = crate::platform::Platform::Terminal;
    let keys = |set: &str| {
        let config = crate::config::Config::parse(set).unwrap();
        Keymap::from_config(&config).0
    };
    // (The help has a key of its own for the messages and for the room list.)
    let help = ["global", "timeline", "sidebar"];
    for (setting, name, contexts, preset, before, after) in [
        (
            Setting::Theme,
            "cycle_theme",
            &["global"][..],
            "F3",
            "",
            " cycles this",
        ),
        (
            Setting::SearchHistory,
            "search_all",
            &["global"],
            "Ctrl-G",
            "so ",
            " finds them",
        ),
        (
            Setting::DownloadDir,
            "save",
            &["timeline"],
            "s",
            "Where ",
            " saves files",
        ),
        (
            Setting::AudioPlayer,
            "play_audio",
            &["timeline"],
            "x",
            "What ",
            " plays voice",
        ),
        (
            Setting::Keys,
            "help",
            &help,
            "F1",
            "(",
            " still opens the key overview)",
        ),
    ] {
        let hint = |key: &str| {
            let set = contexts
                .iter()
                .map(|context| format!("[keys.{context}]\n{name} = \"{key}\"\n"));
            setting.hint_with(platform, &keys(&set.collect::<String>()))
        };
        let hint_of_preset = setting.hint_with(platform, &keys(""));
        assert!(hint_of_preset.contains(&format!("{before}{preset}{after}")));
        assert!(hint("f9").contains(&format!("{before}F9{after}")));
        assert_eq!(hint("none"), setting.hint(), "{setting:?}");
    }
    let hint = |keys| Setting::PhoneEnter.hint_with(platform, &keys);
    assert!(hint(keys("")).contains("Alt then Enter"));
    let other = "[keys.composer]\nnewline = \"shift-enter\"";
    assert!(!hint(keys(other)).contains("Alt"));
}
