//! One control of the text field, whichever it is, and writing its attributes, its text and its
//! caret only where they differ: a phone's keyboard forgets what it was doing when they are written
//! for nothing.

use web_sys::{Element, HtmlElement, HtmlInputElement, HtmlTextAreaElement};

use crate::{field, typing};

/// A control of the field on a computer, whichever it is. That for a secret is written, but
/// never read: a password manager may have put one there, and nothing wipes a copy of it.
#[derive(Clone, Copy)]
pub(super) enum Control<'a> {
    Area(&'a HtmlTextAreaElement),
    Input(&'a HtmlInputElement),
    Secret(&'a HtmlInputElement),
}

impl<'a> Control<'a> {
    pub(super) fn html(self) -> &'a HtmlElement {
        match self {
            Self::Area(el) => el.as_ref(),
            Self::Input(el) | Self::Secret(el) => el.as_ref(),
        }
    }

    /// Whether `text` is what it holds; `None` where that is not to be read.
    pub(super) fn holds(self, text: &str) -> Option<bool> {
        match self {
            Self::Area(el) => Some(el.value() == text),
            Self::Input(el) => Some(el.value() == text),
            Self::Secret(_) => None,
        }
    }

    /// Puts `text` there; the control for a secret is emptied.
    pub(super) fn put(self, text: &str) {
        match self {
            Self::Area(el) => el.set_value(text),
            Self::Input(el) => el.set_value(text),
            Self::Secret(el) => el.set_value(""),
        }
    }

    /// The selection, in UTF-16 units.
    pub(super) fn selection(self) -> Option<(u32, u32)> {
        let (start, end) = match self {
            Self::Area(el) => (el.selection_start(), el.selection_end()),
            Self::Input(el) | Self::Secret(el) => (el.selection_start(), el.selection_end()),
        };
        Some((start.ok()??, end.ok()??))
    }

    pub(super) fn set_caret(self, at: u32) {
        let _ = match self {
            Self::Area(el) => el.set_selection_range(at, at),
            Self::Input(el) | Self::Secret(el) => el.set_selection_range(at, at),
        };
    }

    pub(super) fn enable(self) {
        match self {
            Self::Area(el) => el.set_disabled(false),
            Self::Input(el) | Self::Secret(el) => el.set_disabled(false),
        }
        let _ = self.html().remove_attribute("hidden");
    }
}

pub(super) fn neutralize_secret_el(el: &HtmlInputElement) {
    el.set_value("");
    if el.type_() != "text" {
        el.set_type("text");
    }
    for attr in [
        "placeholder",
        "aria-label",
        "inputmode",
        "enterkeyhint",
        "tabindex",
    ]
    .into_iter()
    .chain(typing::ATTRIBUTES_HERE_ONLY.map(|(name, _)| name))
    .chain(typing::SECRET_ATTRIBUTES.map(|(name, _)| name))
    {
        if el.has_attribute(attr) {
            let _ = el.remove_attribute(attr);
        }
    }
    set_attr_if_changed(el, "autocomplete", "off");
    set_attr_if_changed(el, "autocapitalize", "off");
    set_attr_if_changed(el, "autocorrect", "off");
    set_attr_if_changed(el, "spellcheck", "false");
    el.set_disabled(true);
    let _ = el.set_attribute("hidden", "");
}

pub(super) fn set_attr_if_changed(el: &Element, name: &str, value: &str) {
    if el.get_attribute(name).as_deref() != Some(value) {
        let _ = el.set_attribute(name, value);
    }
}

pub(super) fn set_or_remove_attr(el: &Element, name: &str, value: &str) {
    if value.is_empty() {
        if el.has_attribute(name) {
            let _ = el.remove_attribute(name);
        }
    } else {
        set_attr_if_changed(el, name, value);
    }
}

pub(super) fn set_bool_marker_attr(el: &Element, name: &str, present: bool) {
    if present {
        if el.get_attribute(name).as_deref() != Some("") {
            let _ = el.set_attribute(name, "");
        }
    } else if el.has_attribute(name) {
        let _ = el.remove_attribute(name);
    }
}

/// Writes `text` into the `<textarea>` if it differs, and the caret only as
/// [`field::caret_for_value_sync`] allows (`may_set_caret`: the control has the focus and
/// keeps it).
pub(super) fn sync_textarea_value(
    el: &HtmlTextAreaElement,
    text: &str,
    cursor: usize,
    may_set_caret: bool,
) {
    let current = el.value();
    let same = current == text;
    if !same {
        el.set_value(text);
    }
    // The selection of the same text is read only where the caret may move.
    let selection = if same && may_set_caret {
        (
            el.selection_start().ok().flatten(),
            el.selection_end().ok().flatten(),
        )
    } else {
        (None, None)
    };
    if let Some(pos) = field::caret_for_value_sync(may_set_caret, &current, selection, text, cursor)
    {
        let _ = el.set_selection_range(pos, pos);
    }
}

/// As [`sync_textarea_value`], for an `<input>` (`#field-line` or `#field-secret`).
pub(super) fn sync_input_value(
    el: &HtmlInputElement,
    text: &str,
    cursor: usize,
    may_set_caret: bool,
) {
    let current = el.value();
    let same = current == text;
    if !same {
        el.set_value(text);
    }
    let selection = if same && may_set_caret {
        (
            el.selection_start().ok().flatten(),
            el.selection_end().ok().flatten(),
        )
    } else {
        (None, None)
    };
    if let Some(pos) = field::caret_for_value_sync(may_set_caret, &current, selection, text, cursor)
    {
        let _ = el.set_selection_range(pos, pos);
    }
}
