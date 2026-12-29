//! One control of the text field, whichever it is, and writing its attributes, its text and its
//! caret only where they differ: a phone's keyboard forgets what it was doing when they are written
//! for nothing.

use web_sys::{Element, HtmlElement, HtmlInputElement, HtmlTextAreaElement};

use crate::{field, typing};

/// A control of the field, whichever it is.
#[derive(Clone, Copy)]
pub(super) enum Control<'a> {
    Area(&'a HtmlTextAreaElement),
    /// Also the one for a secret on a phone, which holds what is typed like any other.
    Input(&'a HtmlInputElement),
    /// The one for a secret on a computer. It is written, but never read: a password manager may
    /// have put one there, and nothing wipes a copy of it.
    Secret(&'a HtmlInputElement),
}

impl<'a> Control<'a> {
    pub(super) fn html(self) -> &'a HtmlElement {
        match self {
            Self::Area(el) => el.as_ref(),
            Self::Input(el) | Self::Secret(el) => el.as_ref(),
        }
    }

    /// What it holds; `None` where that is not to be read.
    pub(super) fn value(self) -> Option<String> {
        match self {
            Self::Area(el) => Some(el.value()),
            Self::Input(el) => Some(el.value()),
            Self::Secret(_) => None,
        }
    }

    /// Whether `text` is what it holds; `None` where that is not to be read.
    pub(super) fn holds(self, text: &str) -> Option<bool> {
        self.value().map(|value| value == text)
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

    /// Writes `text` if it holds another, and the caret only as
    /// [`field::caret_for_value_sync`] allows (`may_set_caret`: the control has the focus and
    /// keeps it).
    pub(super) fn sync_value(self, text: &str, cursor: usize, may_set_caret: bool) {
        let Some(current) = self.value() else {
            return;
        };
        let same = current == text;
        if !same {
            self.put(text);
        }
        // The selection of the same text is read only where the caret may move.
        let selection = if same && may_set_caret {
            self.selection()
        } else {
            None
        };
        if let Some(caret) =
            field::caret_for_value_sync(may_set_caret, &current, selection.unzip(), text, cursor)
        {
            self.set_caret(caret);
        }
    }

    /// Only an `<input>` has a type.
    pub(super) fn set_type(self, input_type: &str) {
        match self {
            Self::Area(_) => {}
            Self::Input(el) | Self::Secret(el) => set_type_if_changed(el, input_type),
        }
    }

    fn set_disabled(self, disabled: bool) {
        match self {
            Self::Area(el) => el.set_disabled(disabled),
            Self::Input(el) | Self::Secret(el) => el.set_disabled(disabled),
        }
    }

    pub(super) fn enable(self) {
        let _ = self.html().remove_attribute("hidden");
        self.set_disabled(false);
    }

    /// Empties it and takes it out of the page.
    pub(super) fn leave(self) {
        if self.holds("") == Some(false) {
            self.put("");
        }
        self.set_disabled(true);
        let el = self.html();
        let _ = el.set_attribute("hidden", "");
        if el.parent_node().is_some() {
            el.remove();
        }
    }
}

pub(super) fn set_type_if_changed(el: &HtmlInputElement, input_type: &str) {
    if el.type_() != input_type {
        el.set_type(input_type);
    }
}

pub(super) fn neutralize_secret_el(el: &HtmlInputElement) {
    el.set_value("");
    set_type_if_changed(el, "text");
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
