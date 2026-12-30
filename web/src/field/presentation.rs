//! How the page's text field is shown: not at all, invisible over the text the app draws, or as a row
//! of its own with a Send button. The setting decides, and what the user points with, a finger or a
//! mouse.

/// Hybrid-device pointer modality: combines `(pointer: coarse)` media state with the most
/// recent observed `PointerEvent.pointerType` (`"touch"` vs `"mouse"`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PointerModality {
    pub coarse_media: bool,
    pub last_pointer_is_touch: Option<bool>,
}

impl PointerModality {
    /// Creates modality state from initial `matchMedia("(pointer: coarse)")`.
    pub const fn new(coarse_media: bool) -> Self {
        Self {
            coarse_media,
            last_pointer_is_touch: None,
        }
    }

    /// Effective touch modality (`last_pointer_is_touch`, falling back to `coarse_media`).
    pub const fn effective_touch(self) -> bool {
        match self.last_pointer_is_touch {
            Some(touch) => touch,
            None => self.coarse_media,
        }
    }

    /// Updates from `PointerEvent.pointerType`; returns `true` if `last_pointer_is_touch`
    /// changed. Leaves `"pen"` and unknown types untouched.
    pub fn observe_pointer_type(&mut self, pointer_type: &str) -> bool {
        let next = match pointer_type {
            "touch" => Some(true),
            "mouse" => Some(false),
            _ => return false,
        };
        let changed = self.last_pointer_is_touch != next;
        self.last_pointer_is_touch = next;
        changed
    }

    /// Updates `coarse_media` when `matchMedia("(pointer: coarse)")` changes, resetting
    /// `last_pointer_is_touch` until the next pointer event.
    pub fn on_coarse_media_change(&mut self, coarse_media: bool) {
        self.coarse_media = coarse_media;
        self.last_pointer_is_touch = None;
    }
}

/// `localStorage` key that overrides the native text field's presentation
/// (`"auto"`, `"always"`, or `"never"`).
pub const STORAGE_KEY: &str = "mr.text_field";

/// How `#field` is presented in the page (Task 129 / step 15).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldPresentation {
    /// Completely hidden (`hidden` attribute); input goes directly through `#term`.
    Hidden,
    /// Invisible overlay (`opacity: 1`, with transparent background/text/caret/::selection
    /// so iOS Safari renders native Copy/Cut/Paste callouts and selection handles at full
    /// opacity) placed over the focused text's grid cells (phone default: 0 px of flex
    /// layout height while keeping native soft keyboard, autocorrect, dictation, IME, and
    /// edit callouts).
    Overlay,
    /// On a computer: as invisible as [`Self::Overlay`], but no tap or click ever reaches it,
    /// and it has the focus whenever the app takes text. The app takes the keys; only what an
    /// input method or a dead key makes is typed into the field ([`crate::typing`]).
    Desktop,
    /// Step 15's visible 52 px row + Send button below `#term` (`mr.text_field=always`).
    Bar,
}

impl FieldPresentation {
    /// Whether the native `<textarea>` / `<input>` participates in input and focus.
    pub const fn is_active(self) -> bool {
        !matches!(self, Self::Hidden)
    }

    /// Whether `#field` occupies a visible flex row below `#term`.
    pub const fn takes_layout_height(self) -> bool {
        matches!(self, Self::Bar)
    }
}

/// Overlay `<textarea>`/`<input>` font size and transform scale for `font_px`
/// (`10..=24` clamped `>= 10`) so computed `font-size` stays `>= 16px` against iOS Safari
/// focus zoom while visual advance matches `font_px`.
///
/// Returns `(field_font_px, scale, inv_scale)`.
pub fn overlay_field_scale(font_px: u8) -> (u8, f64, f64) {
    let px = font_px.max(10);
    if px < 16 {
        let f = f64::from(px);
        (16, f / 16.0, 16.0 / f)
    } else {
        (px, 1.0, 1.0)
    }
}

/// When and how the native HTML text field is shown (docs/developers/WEB-PHASE-2.md §3, Task 129).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FieldMode {
    /// An invisible field over the focused text cells: the phones' on coarse pointers and
    /// after a touch, a computer's with a mouse.
    #[default]
    Auto,
    /// Always shows step 15's visible 52 px row and Send button (for desktop IME users /
    /// fallback).
    Always,
    /// Never enabled, even on coarse pointers.
    Never,
}

impl FieldMode {
    /// Parses a stored setting (`"auto"`, `"always"`, `"never"`). Unknown or missing
    /// values fall back to [`FieldMode::Auto`].
    pub fn parse(raw: Option<&str>) -> Self {
        let Some(value) = raw else {
            return Self::Auto;
        };
        let trimmed = value.trim();
        if trimmed.eq_ignore_ascii_case("always") {
            Self::Always
        } else if trimmed.eq_ignore_ascii_case("never") {
            Self::Never
        } else {
            Self::Auto
        }
    }

    /// Presentation of `#field` given `coarse_media` and the most recent pointer type
    /// (`Some(true)` for touch, `Some(false)` for mouse, `None` before pointer input or
    /// after a `(pointer: coarse)` media-query change).
    pub const fn presentation_for(
        self,
        coarse_media: bool,
        last_pointer_is_touch: Option<bool>,
    ) -> FieldPresentation {
        let effective_touch = match last_pointer_is_touch {
            Some(touch) => touch,
            None => coarse_media,
        };
        match self {
            Self::Auto => {
                if effective_touch {
                    FieldPresentation::Overlay
                } else if coarse_media {
                    // A mouse on a tablet: a field with the focus would open the on-screen
                    // keyboard.
                    FieldPresentation::Hidden
                } else {
                    FieldPresentation::Desktop
                }
            }
            Self::Always => FieldPresentation::Bar,
            Self::Never => FieldPresentation::Hidden,
        }
    }

    /// Presentation of `#field` given `coarse_pointer` and whether the engine-drawn key bar
    /// is visible.
    ///
    /// On a coarse pointer with the key bar disabled (`mr.keybar=never`), falls back to the
    /// visible [`FieldPresentation::Bar`] so the Send/Submit button stays reachable even
    /// though soft-keyboard Enter inserts a line break in the composer.
    pub const fn presentation(
        self,
        coarse_pointer: bool,
        keybar_visible: bool,
    ) -> FieldPresentation {
        apply_keybar_fallback(self.presentation_for(coarse_pointer, None), !keybar_visible)
    }

    /// Presentation of `#field` for hybrid devices, following `modality` while keeping the
    /// `mr.keybar=never` fallback to [`FieldPresentation::Bar`].
    pub const fn presentation_for_modality(
        self,
        modality: PointerModality,
        keybar_suppressed: bool,
    ) -> FieldPresentation {
        apply_keybar_fallback(
            self.presentation_for(modality.coarse_media, modality.last_pointer_is_touch),
            keybar_suppressed,
        )
    }
}

const fn apply_keybar_fallback(
    presentation: FieldPresentation,
    keybar_suppressed: bool,
) -> FieldPresentation {
    match presentation {
        FieldPresentation::Overlay if keybar_suppressed => FieldPresentation::Bar,
        FieldPresentation::Overlay => FieldPresentation::Overlay,
        FieldPresentation::Hidden => FieldPresentation::Hidden,
        FieldPresentation::Desktop => FieldPresentation::Desktop,
        FieldPresentation::Bar => FieldPresentation::Bar,
    }
}

#[cfg(test)]
mod tests;
