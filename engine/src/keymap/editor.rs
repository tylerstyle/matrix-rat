//! The key-bindings editor's state: its rows, which one is chosen and what it waits for, and the
//! changes as they go into the config. It is drawn by `ui::keybinds` and led by `app::keybinds`.

use super::{ACTIONS, ActionSpec, Context, Keymap, Preset, action_spec};
use crate::action::Action;
use crate::config::KeyOverrideEdit;
use crate::input::{KeyCode, KeyModifiers};
use crate::lists::Move;
use crate::platform::Platform;
use std::collections::BTreeSet;

/// Interactive button IDs inside the key-bindings editor modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorButton {
    PresetPrev,
    PresetNext,
    Rebind,
    Unbind,
    Reset,
    ResetAll,
    Close,
    ConfirmReplace,
    CancelPrompt,
}

/// Current stage of the key-bindings editor modal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorStage {
    Browse,
    Capture,
    Conflict {
        code: KeyCode,
        mods: KeyModifiers,
        displaced: Action,
    },
}

/// One row shown in the key-bindings editor, ordered by context and `ACTIONS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditorRow {
    pub context: Context,
    pub action: Action,
    pub description: &'static str,
}

/// UI state for the Settings -> Key bindings editor modal.
#[derive(Clone)]
pub struct Editor {
    pub selected: usize,
    pub scroll: usize,
    /// Rows of the list on the screen that can be chosen, as of the last draw: the headings
    /// among them are not counted.
    pub page: usize,
    pub follow_selection: bool,
    pub stage: EditorStage,
    /// `(message, is_error)` feedback shown inside the modal.
    pub feedback: Option<(String, bool)>,
    pub(super) platform: Platform,
    pub(super) browser_voice: bool,
    pub(super) rows: Vec<EditorRow>,
}

/// Hand-written: what it tells the user can name the configuration file (when saving
/// to it failed), and that is a path.
impl std::fmt::Debug for Editor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Editor")
            .field("selected", &self.selected)
            .field("scroll", &self.scroll)
            .field("follow_selection", &self.follow_selection)
            .field("stage", &self.stage)
            .field(
                "feedback",
                &self.feedback.as_ref().map(|(_, is_error)| is_error),
            )
            .field("platform", &self.platform)
            .field("rows", &self.rows.len())
            .finish()
    }
}

impl Editor {
    #[cfg(test)]
    pub fn new(keymap: &Keymap) -> Self {
        Self::new_on(keymap, Platform::Terminal)
    }

    #[cfg(any(test, feature = "fuzzing"))]
    pub fn new_on(keymap: &Keymap, platform: Platform) -> Self {
        Self::new_with_voice(keymap, platform, false)
    }

    pub fn new_with_voice(keymap: &Keymap, platform: Platform, browser_voice: bool) -> Self {
        let mut editor = Self {
            selected: 0,
            scroll: 0,
            page: 0,
            follow_selection: true,
            stage: EditorStage::Browse,
            feedback: None,
            platform,
            browser_voice,
            rows: Vec::new(),
        };
        editor.rebuild_rows(keymap);
        editor
    }

    pub fn rebuild_rows(&mut self, keymap: &Keymap) {
        let preset_bindings = Keymap::preset_bindings(keymap.preset());
        let mut rows = Vec::new();
        for ctx in Context::ALL {
            let mut included: BTreeSet<&'static str> = BTreeSet::new();
            for spec in ACTIONS {
                if !spec
                    .action
                    .available_with_voice(self.platform, self.browser_voice)
                {
                    continue;
                }
                let in_default = spec.default_context == ctx;
                let in_preset = preset_bindings
                    .iter()
                    .any(|b| b.context == ctx && b.action == spec.action);
                let in_current = keymap
                    .bindings()
                    .iter()
                    .any(|b| b.context == ctx && b.action == spec.action);
                if (in_default || in_preset || in_current) && included.insert(spec.name) {
                    let description = keymap
                        .bindings()
                        .iter()
                        .find(|b| b.context == ctx && b.action == spec.action)
                        .or_else(|| {
                            preset_bindings
                                .iter()
                                .find(|b| b.context == ctx && b.action == spec.action)
                        })
                        .map_or(spec.description, |b| b.description);
                    // In the browser's words where they differ (no mpv there).
                    let description = crate::platform::action_description(
                        self.platform,
                        spec.action,
                        description,
                    );
                    rows.push(EditorRow {
                        context: ctx,
                        action: spec.action,
                        description,
                    });
                }
            }
        }
        self.rows = rows;
        if self.selected >= self.rows.len() {
            self.selected = self.rows.len().saturating_sub(1);
        }
    }

    pub fn rows(&self) -> &[EditorRow] {
        &self.rows
    }

    pub fn current_row(&self) -> Option<EditorRow> {
        self.rows.get(self.selected).copied()
    }

    /// A key moves through the rows.
    pub fn go(&mut self, to: Move) {
        let page = self.page.saturating_sub(1);
        self.selected = to.row_from(self.selected, page, self.rows.len());
        self.follow_selection = true;
        self.feedback = None;
    }

    pub fn scroll_by(&mut self, delta: isize) {
        let max_line = self.rows.len() + Context::ALL.len() * 2;
        let next = self.scroll as isize + delta;
        self.scroll = next.clamp(0, max_line as isize) as usize;
        self.follow_selection = false;
    }
}

/// Persists changes to the affected actions (plus optional preset change) in `config.toml`.
pub fn persist_overrides(
    storage: Option<&dyn crate::storage::Storage>,
    keymap: &Keymap,
    preset: Option<Preset>,
    clear_all: bool,
    touched: &[(Context, Action)],
) -> std::io::Result<()> {
    let Some(storage) = storage else {
        return Ok(());
    };
    let mut computed: Vec<(Context, ActionSpec, Option<Vec<String>>)> = Vec::new();
    for &(ctx, action) in touched {
        if let Some(spec) = action_spec(action)
            && !computed
                .iter()
                .any(|(c, s, _)| *c == ctx && s.name == spec.name)
        {
            computed.push((ctx, spec, keymap.config_override_for(ctx, action)));
        }
    }
    let edits: Vec<KeyOverrideEdit<'_>> = computed
        .iter()
        .map(|(ctx, spec, keys)| KeyOverrideEdit {
            context: ctx.config_name(),
            default_context: spec.default_context.config_name(),
            action: spec.name,
            keys: keys.as_deref(),
        })
        .collect();
    crate::config::save_key_changes(storage, preset.map(Preset::name), clear_all, &edits)
        .map_err(std::io::Error::other)
}
