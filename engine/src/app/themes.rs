//! Which theme is on the screen: one, or a pair that follows light and dark. Stepping through
//! them, reading a changed theme file again, and the colours the browser's page takes over.
//! What a theme is and how its file is read: `theme.rs` beside `app.rs`.

use super::App;
use crate::config::Config;
use crate::keymap::Keymap;
use crate::modal::Modal;
use crate::storage::Key;
use crate::theme::{ColorScheme, DEFAULT_LIGHT_THEME, DEFAULT_THEME, Theme};

impl App {
    /// Called when something in the config or themes directory changed (or on
    /// request): follows a changed `theme` setting and loads the wanted theme again.
    /// Quiet unless a theme file is broken: a desktop recolouring itself should not
    /// pop up messages, and a theme that a generator has yet to write is just awaited.
    pub fn reload_theme(&mut self) {
        self.dirty = true;
        self.theme_names = Theme::available(self.storage.as_ref());
        let loaded = self
            .config_stored
            .then(|| Config::load_from(self.storage.as_ref()));
        // What the doctor says about the file follows it; the settings themselves
        // (but the theme) are read at start only.
        match &loaded {
            Some(Ok(config)) => {
                self.found.config_broken = false;
                self.found.ignored_settings = config.ignored.clone();
                let problems = Keymap::from_config(config).1.len();
                if problems != self.found.key_problems {
                    tracing::info!(problems, "key bindings in the config read again");
                    self.found.key_problems = problems;
                }
            }
            Some(Err(_)) => self.found.config_broken = true,
            None => {}
        }
        if let Some(Ok(config)) = loaded {
            let (cfg_dark, cfg_light) = config.paired_themes();
            if config.theme != self.config_theme
                || cfg_dark != self.config_theme_dark
                || cfg_light != self.config_theme_light
            {
                self.base_theme = config.theme.clone();
                self.theme_dark = cfg_dark.clone();
                self.theme_light = cfg_light.clone();
                self.config_theme = config.theme;
                self.config_theme_dark = cfg_dark;
                self.config_theme_light = cfg_light;
                self.wanted_theme = self.desired_theme();
            }
        }
        if self.has_theme_pair()
            && let Some(Modal::Settings(menu)) = &mut self.modal
        {
            menu.show_theme_pair = true;
        }
        let name = self.wanted_theme.clone();
        let exists =
            Theme::builtin(&name).is_some() || self.storage.exists(&Key::Theme(name.clone()));
        if exists {
            self.set_theme(&name);
        }
    }

    pub(super) fn has_theme_pair(&self) -> bool {
        self.theme_dark.is_some() || self.theme_light.is_some()
    }

    pub(super) fn desired_theme(&self) -> String {
        desired_theme_for(
            self.color_scheme,
            self.theme_dark.as_deref(),
            self.theme_light.as_deref(),
            &self.base_theme,
        )
    }

    /// Monotonic revision of the theme: increments whenever the active theme or the
    /// dark/light pair changes.
    pub fn theme_rev(&self) -> u64 {
        self.theme_rev
    }

    /// Palette colours of the active theme, for a browser shell's HTML chrome around the grid.
    pub fn page_colors(&self) -> crate::theme::PageColors {
        self.theme.page_colors()
    }

    /// [`Self::page_colors`] of the theme the app would start with in `scheme`: a browser
    /// shell keeps them for its page's next start, which is painted before the app runs.
    /// `None` when that theme cannot be read.
    pub fn page_colors_in(&self, scheme: ColorScheme) -> Option<crate::theme::PageColors> {
        let name = desired_theme_for(
            scheme,
            self.theme_dark.as_deref(),
            self.theme_light.as_deref(),
            &self.base_theme,
        );
        if name == self.wanted_theme {
            return Some(self.page_colors());
        }
        let mut theme = Theme::load(&name, self.storage.as_ref()).ok()?;
        only_shown_colors(&mut theme, self.truecolor, self.no_color);
        Some(theme.page_colors())
    }

    /// Switches to the theme paired with `scheme` if a dark/light pair is configured.
    pub fn on_color_scheme(&mut self, scheme: ColorScheme) {
        if self.color_scheme == scheme {
            return;
        }
        self.color_scheme = scheme;
        let next = self.desired_theme();
        if next != self.wanted_theme {
            self.set_theme(&next);
            self.dirty = true;
        }
    }

    pub(super) fn set_theme(&mut self, name: &str) {
        self.wanted_theme = name.to_owned();
        match Theme::load(name, self.storage.as_ref()) {
            Ok(theme) => {
                self.theme = theme;
                self.adopt_theme(name);
            }
            Err(err) => self.theme_failed(name, &err),
        }
    }

    /// Takes the theme `name` just put in place as it was read: its problems told, its
    /// colours made fit for the terminal.
    pub(super) fn adopt_theme(&mut self, name: &str) {
        for warning in &self.theme.warnings {
            tracing::warn!(theme = name, "{warning}");
        }
        let problems = self.theme.warnings.len();
        if problems > 0 {
            self.show_toast(format!("Theme {name}: {problems} problem(s), see the log"));
        }
        only_shown_colors(&mut self.theme, self.truecolor, self.no_color);
        self.theme_rev += 1;
    }

    /// The theme `name` could not be read: the one in use stays.
    pub(super) fn theme_failed(&mut self, name: &str, err: &anyhow::Error) {
        tracing::warn!(theme = name, why = %crate::logsafe::kind_any(err), "could not load theme");
        self.show_toast(format!("Could not load theme {name}: {err:#}"));
    }

    /// Moves to the next or previous theme and remembers the choice.
    pub(super) fn step_theme(&mut self, delta: isize) {
        // Look again: a generator may have written a new theme since.
        self.theme_names = Theme::available(self.storage.as_ref());
        let count = self.theme_names.len() as isize;
        let at = self
            .theme_names
            .iter()
            .position(|n| *n == self.wanted_theme)
            .map_or(0, |i| (i as isize + delta).rem_euclid(count) as usize);
        let name = self.theme_names[at].clone();
        self.apply_theme(name);
    }

    /// Cycles `theme_dark` or `theme_light` through `(unset)` and available themes.
    pub(super) fn step_slot_theme(&mut self, slot: ColorScheme, delta: isize) {
        self.theme_names = Theme::available(self.storage.as_ref());
        let current = match slot {
            ColorScheme::Dark => self.theme_dark.as_deref(),
            ColorScheme::Light => self.theme_light.as_deref(),
        };
        let cur = match current {
            None => 0usize,
            Some(name) => self
                .theme_names
                .iter()
                .position(|n| n == name)
                .map_or(0, |i| i + 1),
        };
        let count = (self.theme_names.len() + 1) as isize;
        let at = (cur as isize + delta).rem_euclid(count) as usize;
        let next = if at == 0 {
            None
        } else {
            Some(self.theme_names[at - 1].clone())
        };
        let key = match slot {
            ColorScheme::Dark => {
                self.theme_dark = next.clone();
                self.config_theme_dark = next.clone();
                "theme_dark"
            }
            ColorScheme::Light => {
                self.theme_light = next.clone();
                self.config_theme_light = next.clone();
                "theme_light"
            }
        };
        match next {
            Some(name) => self.save_setting(key, name),
            None => self.remove_setting(key),
        }
        self.theme_pair_changed();
    }

    /// Follows a changed dark/light pair. The other scheme's theme may be all that changed,
    /// and what is kept for it ([`Self::page_colors_in`]) has to follow too: so
    /// [`Self::theme_rev`] moves in any case.
    fn theme_pair_changed(&mut self) {
        self.theme_rev += 1;
        let desired = self.desired_theme();
        if desired != self.wanted_theme {
            self.set_theme(&desired);
        }
    }

    pub(super) fn toggle_theme_pairing(&mut self) {
        let on = self.has_theme_pair()
            || matches!(self.modal, Some(Modal::Settings(ref menu)) if menu.show_theme_pair);
        if on {
            self.theme_dark = None;
            self.theme_light = None;
            self.config_theme_dark = None;
            self.config_theme_light = None;
            self.remove_setting("theme_dark");
            self.remove_setting("theme_light");
            self.theme_pair_changed();
            if let Some(Modal::Settings(menu)) = &mut self.modal {
                menu.show_theme_pair = false;
            }
        } else if let Some(Modal::Settings(menu)) = &mut self.modal {
            menu.show_theme_pair = true;
        }
    }

    /// Loads `name`, remembers it, and saves it to the configuration (to the active
    /// dark/light slot when paired, otherwise to `theme`).
    pub(super) fn apply_theme(&mut self, name: String) {
        self.set_theme(&name);
        if self.has_theme_pair() {
            match self.color_scheme {
                ColorScheme::Dark => {
                    self.theme_dark = Some(name.clone());
                    self.config_theme_dark = Some(name.clone());
                    self.save_setting("theme_dark", name);
                }
                ColorScheme::Light => {
                    self.theme_light = Some(name.clone());
                    self.config_theme_light = Some(name.clone());
                    self.save_setting("theme_light", name);
                }
            }
        } else {
            self.base_theme = name.clone();
            self.config_theme = name.clone();
            // `rat-dark` chosen in light mode stays: without `theme_light` it would turn
            // into its light partner at the next start or switch.
            if self.color_scheme == ColorScheme::Light && name == DEFAULT_THEME {
                self.theme_light = Some(name.clone());
                self.config_theme_light = Some(name.clone());
                self.save_setting("theme_light", name.clone());
            }
            self.save_setting("theme", name);
        }
    }
}

/// The theme to use in `scheme`: the one paired with it if configured, else `base`, but
/// `rat-dark` turns into `rat-light` in light mode unless a light theme is named.
pub(super) fn desired_theme_for(
    scheme: ColorScheme,
    dark: Option<&str>,
    light: Option<&str>,
    base: &str,
) -> String {
    let paired = match scheme {
        ColorScheme::Dark => dark,
        ColorScheme::Light => light,
    };
    let default_light_partner =
        (scheme == ColorScheme::Light && light.is_none() && base == DEFAULT_THEME)
            .then_some(DEFAULT_LIGHT_THEME);
    paired.or(default_light_partner).unwrap_or(base).to_owned()
}

/// Leaves `theme` the colours that can be shown: all of them with `truecolor`, none with
/// `no_color`.
fn only_shown_colors(theme: &mut Theme, truecolor: bool, no_color: bool) {
    if !truecolor {
        theme.downgrade_to_256();
    }
    if no_color {
        theme.strip_colors();
    }
}

#[cfg(test)]
mod tests;
