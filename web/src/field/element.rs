//! Which HTML element takes the text, one for messages, one for lines and two for secrets, and with
//! which attributes: what the phone's keyboard offers, and what a password manager leaves alone. Only
//! one of them is in the page at a time.

use matrix_rat_engine::engine::{EnterHint, LineKind, SecretKind, TextKind};

/// Which DOM element represents the active text target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldElement {
    /// `<textarea id="field-text">` for multi-line messages.
    TextArea,
    /// `<input id="field-line">` for single-line non-secret inputs.
    LineInput,
    /// `<input id="field-secret">` for passwords and passphrases, shown as dots.
    SecretInput,
    /// A second `<input id="field-secret">`, for a secret that is shown as typed (the
    /// recovery key). It is never `type="password"`: Chrome remembers for good that an
    /// element once was, and offers to save what is typed into it later as a password.
    ShownSecretInput,
}

impl FieldElement {
    /// Whether what it holds has to be wiped when it is left.
    pub const fn is_secret(self) -> bool {
        matches!(self, Self::SecretInput | Self::ShownSecretInput)
    }

    /// The control of a secret, `masked` when it is shown as dots.
    pub const fn for_secret(masked: bool) -> Self {
        if masked {
            Self::SecretInput
        } else {
            Self::ShownSecretInput
        }
    }

    /// The control of a secret on a computer, where the app shows it. A password field keeps
    /// input methods from showing and learning what is typed, but has the browser's password
    /// manager over the page: Firefox's opens a list there that takes Enter and the arrows from
    /// the app. Where a text field can keep the input methods away as well (`text_is_private`),
    /// it is that.
    pub const fn for_secret_on_a_computer(text_is_private: bool) -> Self {
        Self::for_secret(!text_is_private)
    }
}

/// Transition actions enforcing the single-mounted-control rule inside `#field`.
/// When swapping between two active controls, callers attach, configure, and (if planned)
/// focus `attach` first, then apply the detach/wipe actions in the same synchronous turn
/// so DOM focus transfers directly `old -> new` with no unfocused gap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MountTransition {
    pub detach_textarea: bool,
    pub detach_line: bool,
    /// The secret control to wipe, neutralize and detach.
    pub leave_secret: Option<FieldElement>,
    /// Control to insert before `#field-send` when switching from a different control;
    /// `None` when staying on the same control or unmounting everything.
    pub attach: Option<FieldElement>,
}

/// Pure transition plan keeping at most one input control attached to `#field` at a time.
/// Leaving a secret's control always wipes, neutralizes, and detaches it;
/// staying on the same control is a no-op so focus and IME composition stay intact.
pub const fn mount_transition(
    prev: Option<FieldElement>,
    next: Option<FieldElement>,
) -> MountTransition {
    let changed = !matches!(
        (prev, next),
        (None, None)
            | (Some(FieldElement::TextArea), Some(FieldElement::TextArea))
            | (Some(FieldElement::LineInput), Some(FieldElement::LineInput))
            | (
                Some(FieldElement::SecretInput),
                Some(FieldElement::SecretInput)
            )
            | (
                Some(FieldElement::ShownSecretInput),
                Some(FieldElement::ShownSecretInput)
            )
    );
    if !changed {
        return MountTransition {
            detach_textarea: false,
            detach_line: false,
            leave_secret: None,
            attach: None,
        };
    }
    let leaving_textarea = matches!(prev, Some(FieldElement::TextArea));
    let leaving_line = matches!(prev, Some(FieldElement::LineInput));
    MountTransition {
        detach_textarea: leaving_textarea,
        detach_line: leaving_line,
        leave_secret: match prev {
            Some(element) if element.is_secret() => prev,
            _ => None,
        },
        attach: next,
    }
}

/// Pure DOM attribute set derived from [`TextKind`] and [`EnterHint`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldAttrs {
    pub element: FieldElement,
    /// `"search"`, `"text"`, or `"password"` for `<input>` controls; `""` for `TextArea`.
    /// (`LineKind::Url` uses `"text"` + `inputmode="url"` so the browser never trims spaces.)
    pub input_type: &'static str,
    /// `"text"`, `"url"`, or `"search"`; `""` when omitted (`SecretInput`).
    pub input_mode: &'static str,
    pub enter_key_hint: &'static str,
    /// `"off"`, `"username"`, or `"current-password"`.
    pub autocomplete: &'static str,
    pub autocapitalize: &'static str,
    pub autocorrect: &'static str,
    pub spellcheck: &'static str,
    /// Adds `data-1p-ignore`, `data-lpignore="true"`, and `data-bwignore="true"` for
    /// one-off secrets so password managers leave recovery keys and passphrases alone.
    pub suppress_password_managers: bool,
}

/// [`attrs_for_phone`] with a new line from the soft keyboard's Return.
pub const fn attrs_for(kind: TextKind, enter: EnterHint) -> FieldAttrs {
    attrs_for_phone(kind, enter, false)
}

/// Maps `kind` and `enter` to the native element and its attributes. With
/// `phone_enter_sends` (the setting "Enter on phones") the composer's Return key says
/// "send" instead of showing a line break.
pub const fn attrs_for_phone(
    kind: TextKind,
    enter: EnterHint,
    phone_enter_sends: bool,
) -> FieldAttrs {
    let enter_key_hint = match enter {
        EnterHint::Done => "done",
        EnterHint::Go => "go",
        EnterHint::Next => "next",
        EnterHint::Search => "search",
        EnterHint::Send => "send",
    };
    match kind {
        TextKind::Composer => FieldAttrs {
            element: FieldElement::TextArea,
            input_type: "",
            input_mode: "text",
            // Soft keyboard Enter inserts a line break in the composer unless the setting
            // "Enter on phones" says send; the Send block sends either way.
            enter_key_hint: if phone_enter_sends { "send" } else { "enter" },
            autocomplete: "off",
            autocapitalize: "sentences",
            autocorrect: "on",
            spellcheck: "true",
            suppress_password_managers: false,
        },
        TextKind::Line(LineKind::Url) => FieldAttrs {
            element: FieldElement::LineInput,
            // Use `type="text"` + `inputmode="url"` so mobile browsers show the URL
            // keyboard without HTML URL inputs trimming leading/trailing spaces out of
            // `.value` (which would leave `value != text` forever and break IME composition).
            input_type: "text",
            input_mode: "url",
            enter_key_hint,
            autocomplete: "off",
            autocapitalize: "off",
            autocorrect: "off",
            spellcheck: "false",
            suppress_password_managers: false,
        },
        TextKind::Line(LineKind::Search) => FieldAttrs {
            element: FieldElement::LineInput,
            input_type: "search",
            input_mode: "search",
            enter_key_hint,
            autocomplete: "off",
            autocapitalize: "off",
            autocorrect: "off",
            spellcheck: "false",
            suppress_password_managers: false,
        },
        TextKind::Line(LineKind::Username) => FieldAttrs {
            element: FieldElement::LineInput,
            input_type: "text",
            input_mode: "text",
            enter_key_hint,
            autocomplete: "username",
            autocapitalize: "off",
            autocorrect: "off",
            spellcheck: "false",
            suppress_password_managers: false,
        },
        TextKind::Line(LineKind::Prose) => FieldAttrs {
            element: FieldElement::LineInput,
            input_type: "text",
            input_mode: "text",
            enter_key_hint,
            autocomplete: "off",
            autocapitalize: "sentences",
            autocorrect: "on",
            spellcheck: "true",
            suppress_password_managers: false,
        },
        TextKind::Line(LineKind::Name) => FieldAttrs {
            element: FieldElement::LineInput,
            input_type: "text",
            input_mode: "text",
            enter_key_hint,
            autocomplete: "off",
            autocapitalize: "sentences",
            autocorrect: "off",
            spellcheck: "false",
            suppress_password_managers: false,
        },
        TextKind::Line(LineKind::Identifier) => FieldAttrs {
            element: FieldElement::LineInput,
            input_type: "text",
            input_mode: "text",
            enter_key_hint,
            autocomplete: "off",
            autocapitalize: "off",
            autocorrect: "off",
            spellcheck: "false",
            suppress_password_managers: false,
        },
        TextKind::Secret { masked, kind } => {
            let (autocomplete, suppress_password_managers) = match kind {
                SecretKind::LoginPassword => ("current-password", false),
                SecretKind::OneOffSecret => ("off", true),
            };
            FieldAttrs {
                element: FieldElement::for_secret(masked),
                input_type: if masked { "password" } else { "text" },
                input_mode: "",
                enter_key_hint,
                autocomplete,
                autocapitalize: "off",
                autocorrect: "off",
                spellcheck: "false",
                suppress_password_managers,
            }
        }
    }
}

/// Whether a composer draft is a slash command (`/…`, excluding the `//` literal-slash
/// escape). While true, phone autocorrect, spellcheck, and autocapitalize are turned off
/// so mobile keyboards (such as Gboard) do not rewrite commands like `/goto ` into `/go-to`.
pub fn is_slash_command_draft(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with('/') && !trimmed.starts_with("//")
}

/// [`attrs_for_phone`] adjusted for the field's current draft text: while the composer
/// holds a slash command (`/` but not `//`), autocorrect, spellcheck, and autocapitalize
/// stay off on phones and flip back on once the draft is cleared, sent, or plain text.
pub fn attrs_for_phone_text(
    kind: TextKind,
    enter: EnterHint,
    phone_enter_sends: bool,
    text: &str,
) -> FieldAttrs {
    let mut attrs = attrs_for_phone(kind, enter, phone_enter_sends);
    if kind == TextKind::Composer && is_slash_command_draft(text) {
        attrs.autocapitalize = "off";
        attrs.autocorrect = "off";
        attrs.spellcheck = "false";
    }
    attrs
}

#[cfg(test)]
mod tests;
