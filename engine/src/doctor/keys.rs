//! The section "Keys and config" of the doctor's report: what the config file says that was not
//! understood, and the keys that do nothing here. A key can be lost in two ways: the config took it
//! from its action ([`unbound`]), or this terminal does not tell it from another one
//! ([`enter_here`]).

use super::{Facts, Level, Section, fine, with};
use crate::action::Action;
use crate::input::{KeyCode, KeyEvent, KeyModifiers};
use crate::keymap::{Context, Keymap};
use crate::platform::Platform;
use crate::text::join_and;

/// The actions that have no key at all although their preset gives them one: the
/// config took it away, or gave it to another action. Those without a key by design
/// (reached through the palette and the menus) are not worth listing. Descriptions
/// from the keymap table, each once.
#[cfg(any(not(target_family = "wasm"), test))]
pub fn unbound(keymap: &Keymap) -> Vec<&'static str> {
    unbound_with_voice(keymap, Platform::Terminal, false)
}

/// Like [`unbound`], omitting actions hidden on `platform` and exposing browser voice
/// actions only when `browser_voice` is enabled.
pub fn unbound_with_voice(
    keymap: &Keymap,
    platform: Platform,
    browser_voice: bool,
) -> Vec<&'static str> {
    let preset = Keymap::preset_bindings(keymap.preset());
    let mut out: Vec<&'static str> = Vec::new();
    for spec in crate::keymap::ACTIONS {
        if !spec.action.available_with_voice(platform, browser_voice) {
            continue;
        }
        let meant = preset.iter().any(|binding| binding.action == spec.action);
        let bound = keymap
            .bindings()
            .iter()
            .any(|binding| binding.action == spec.action);
        let description =
            crate::platform::action_description(platform, spec.action, spec.description);
        if meant && !bound && !out.contains(&description) {
            out.push(description);
        }
    }
    out
}

/// What becomes of the keys bound in the message box in a terminal without the extended
/// keyboard, where `Enter` with Shift or Ctrl comes as `Enter` alone: which of them that takes
/// away, and what makes a new line all the same.
pub fn enter_here(keymap: &Keymap) -> String {
    let unheard = KeyModifiers::SHIFT | KeyModifiers::CONTROL;
    let does = |code, mods| keymap.lookup(Context::Composer, KeyEvent::new(code, mods));
    let enter = does(KeyCode::Enter, KeyModifiers::NONE);
    let mut lost = Vec::new();
    let mut new_line = None;
    for key in keymap.bindings() {
        if !matches!(key.context, Context::Composer | Context::Global)
            || does(key.code, key.mods) != Some(key.action)
        {
            continue;
        }
        let label = key.label.as_ref();
        if key.code == KeyCode::Enter && key.mods.intersects(unheard) {
            if !key.mods.contains(KeyModifiers::ALT)
                && Some(key.action) != enter
                && !lost.contains(&label)
            {
                lost.push(label);
            }
        } else if key.action == Action::Newline {
            new_line.get_or_insert(label);
        }
    }
    let lost = if lost.is_empty() {
        "Enter with Shift or Ctrl comes as Enter here".to_owned()
    } else {
        format!("{} cannot be told from Enter here", join_and(&lost))
    };
    let new_line = new_line.unwrap_or("Line break in the command palette");
    format!("{lost}; {new_line} makes a new line")
}

pub(super) fn keys_and_config(facts: &Facts) -> Section {
    let mut lines = vec![
        fine(
            "Theme",
            if facts.own_theme {
                if facts.platform.is_browser() {
                    "a theme of your own"
                } else {
                    "a file of your own"
                }
            } else {
                "built in"
            },
        ),
        fine("Key preset", facts.key_preset.clone()),
    ];
    // A file that is not TOML has no key bindings to count.
    if !facts.config_broken {
        lines.push(if facts.key_problems == 0 {
            fine("Key bindings in the config", "all understood")
        } else {
            with(
                "Key bindings in the config",
                format!("{} not understood", facts.key_problems),
                Level::Missing,
                "the log names them",
            )
        });
    }
    if !facts.unbound.is_empty() {
        lines.push(with(
            "Without a key",
            facts.unbound.join(", "),
            Level::Note,
            "the config took their keys; the command palette still has them",
        ));
    }
    lines.push(if facts.config_broken {
        with(
            "Settings in the config",
            "the file is not valid TOML",
            Level::Missing,
            "matrix-rat does not start with it until it is mended",
        )
    } else if facts.ignored_settings.is_empty() {
        fine("Settings in the config", "all understood")
    } else {
        let on = |name: &String| name == crate::config::REMOVE_PICTURE_METADATA;
        with(
            "Settings in the config",
            format!("not understood: {}", facts.ignored_settings.join(", ")),
            Level::Missing,
            if facts.ignored_settings.iter().all(on) {
                "it counts as on"
            } else if facts.ignored_settings.iter().any(on) {
                "they keep their defaults, but remove_picture_metadata counts as on"
            } else {
                "they keep their defaults"
            },
        )
    });
    Section {
        title: "Keys and config",
        lines,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::doctor::Report;
    use crate::doctor::tests::{has_line, kitty_desktop, line};

    #[test]
    fn a_config_that_is_not_toml_is_named_and_its_keys_are_not_counted() {
        let mut facts = kitty_desktop();
        facts.config_broken = true;
        let report = Report::new(&facts);
        assert_eq!(report.missing(), 1, "{}", report.as_text());
        assert_eq!(
            line(&report, "Settings in the config").value,
            "the file is not valid TOML"
        );
        assert!(!has_line(&report, "Key bindings in the config"));
    }

    #[test]
    fn a_basic_keyboard_is_told_with_the_keys_that_are_bound() {
        for (keys, says) in [
            (
                "",
                "Shift-Enter cannot be told from Enter here; Alt-Enter makes a new line",
            ),
            (
                "newline = [\"ctrl-n\", \"shift-enter\"]",
                "Shift-Enter cannot be told from Enter here; Ctrl-N makes a new line",
            ),
            (
                "newline = \"shift-enter\"",
                "Shift-Enter cannot be told from Enter here; Line break in the command palette \
                 makes a new line",
            ),
            (
                "newline = \"ctrl-n\"",
                "Enter with Shift or Ctrl comes as Enter here; Ctrl-N makes a new line",
            ),
            // The other way round it is the sending that takes a key which is not told.
            (
                "newline = \"enter\"\nsend = \"ctrl-enter\"",
                "Ctrl-Enter cannot be told from Enter here; Enter makes a new line",
            ),
            // With Alt it comes as something else, and what sends just as Enter loses nothing.
            (
                "newline = [\"alt-shift-enter\", \"f9\"]\nsend = [\"enter\", \"ctrl-enter\"]",
                "Enter with Shift or Ctrl comes as Enter here; F9 makes a new line",
            ),
        ] {
            let config = Config::parse(&format!("[keys.composer]\n{keys}\n")).unwrap();
            let (keymap, problems) = Keymap::from_config(&config);
            assert!(problems.is_empty(), "{keys}: {problems:?}");
            let mut facts = kitty_desktop();
            facts.enter_here = enter_here(&keymap);
            facts.keyboard_enhanced = Some(false);
            let report = Report::new(&facts);
            let keyboard = line(&report, "Keyboard");
            assert_eq!(keyboard.hint.as_deref(), Some(says), "{keys}");
            assert_eq!(keyboard.level, Level::Note);
        }
    }

    #[test]
    fn actions_that_lost_their_key_are_listed_and_those_without_one_by_design_are_not() {
        let keymap = Keymap::default();
        assert_eq!(unbound(&keymap), Vec::<&str>::new());
        // `mark_all_read` has no key in the preset: not worth naming. `reply` lost its.
        let config =
            Config::parse("[keys.timeline]\nreply = \"none\"\n[keys.global]\nsearch = []\n")
                .unwrap();
        let (keymap, problems) = Keymap::from_config(&config);
        assert!(problems.is_empty(), "{problems:?}");
        let lost = unbound(&keymap);
        assert_eq!(lost, ["Find in this room", "Reply to selected message"]);
        let mut facts = kitty_desktop();
        facts.unbound = lost;
        let report = Report::new(&facts);
        let without = line(&report, "Without a key");
        assert_eq!(without.level, Level::Note);
        assert!(without.value.contains("Reply to selected message"));
    }
}
