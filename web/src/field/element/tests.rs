use matrix_rat_engine::engine::{EnterHint, LineKind, SecretKind, TextKind};

use super::{
    FieldAttrs, FieldElement, attrs_for, attrs_for_phone, attrs_for_phone_text,
    is_slash_command_draft, mount_transition,
};

#[test]
fn attrs_map_composer_line_and_secrets_without_autofill_leaks() {
    let composer = attrs_for(TextKind::Composer, EnterHint::Send);
    assert_eq!(composer.element, FieldElement::TextArea);
    assert_eq!(composer.input_type, "");
    assert_eq!(composer.input_mode, "text");
    assert_eq!(composer.enter_key_hint, "enter");
    assert_eq!(composer.autocomplete, "off");
    assert_eq!(composer.autocapitalize, "sentences");
    assert_eq!(composer.autocorrect, "on");
    assert_eq!(composer.spellcheck, "true");
    assert!(!composer.suppress_password_managers);

    let url = attrs_for(TextKind::Line(LineKind::Url), EnterHint::Next);
    assert_eq!(url.element, FieldElement::LineInput);
    assert_eq!(url.input_type, "text");
    assert_eq!(url.input_mode, "url");
    assert_eq!(url.enter_key_hint, "next");
    assert_eq!(url.autocomplete, "off");
    assert_eq!(url.autocapitalize, "off");
    assert_eq!(url.autocorrect, "off");
    assert_eq!(url.spellcheck, "false");
    assert!(!url.suppress_password_managers);

    let search = attrs_for(TextKind::Line(LineKind::Search), EnterHint::Search);
    assert_eq!(search.element, FieldElement::LineInput);
    assert_eq!(search.input_type, "search");
    assert_eq!(search.input_mode, "search");
    assert_eq!(search.enter_key_hint, "search");
    assert_eq!(search.autocomplete, "off");
    assert_eq!(search.autocapitalize, "off");
    assert_eq!(search.autocorrect, "off");
    assert_eq!(search.spellcheck, "false");
    assert!(!search.suppress_password_managers);

    let username = attrs_for(TextKind::Line(LineKind::Username), EnterHint::Next);
    assert_eq!(username.element, FieldElement::LineInput);
    assert_eq!(username.input_type, "text");
    assert_eq!(username.input_mode, "text");
    assert_eq!(username.enter_key_hint, "next");
    assert_eq!(username.autocomplete, "username");
    assert_eq!(username.autocapitalize, "off");
    assert_eq!(username.autocorrect, "off");
    assert_eq!(username.spellcheck, "false");
    assert!(!username.suppress_password_managers);

    let prose = attrs_for(TextKind::Line(LineKind::Prose), EnterHint::Done);
    assert_eq!(prose.element, FieldElement::LineInput);
    assert_eq!(prose.input_type, "text");
    assert_eq!(prose.input_mode, "text");
    assert_eq!(prose.enter_key_hint, "done");
    assert_eq!(prose.autocomplete, "off");
    assert_eq!(prose.autocapitalize, "sentences");
    assert_eq!(prose.autocorrect, "on");
    assert_eq!(prose.spellcheck, "true");
    assert!(!prose.suppress_password_managers);

    // A keyboard corrects the last word at Enter, unseen: not in a name.
    let name = attrs_for(TextKind::Line(LineKind::Name), EnterHint::Done);
    assert_eq!(name.autocorrect, "off");
    assert_eq!(name.spellcheck, "false");
    assert_eq!(
        FieldAttrs {
            autocorrect: "on",
            spellcheck: "true",
            ..name
        },
        prose
    );

    let ident = attrs_for(TextKind::Line(LineKind::Identifier), EnterHint::Go);
    assert_eq!(ident.element, FieldElement::LineInput);
    assert_eq!(ident.input_type, "text");
    assert_eq!(ident.input_mode, "text");
    assert_eq!(ident.enter_key_hint, "go");
    assert_eq!(ident.autocomplete, "off");
    assert_eq!(ident.autocapitalize, "off");
    assert_eq!(ident.autocorrect, "off");
    assert_eq!(ident.spellcheck, "false");
    assert!(!ident.suppress_password_managers);

    let login_password = attrs_for(
        TextKind::Secret {
            masked: true,
            kind: SecretKind::LoginPassword,
        },
        EnterHint::Go,
    );
    assert_eq!(login_password.element, FieldElement::SecretInput);
    assert_eq!(login_password.input_type, "password");
    assert_eq!(login_password.input_mode, "");
    assert_eq!(login_password.enter_key_hint, "go");
    assert_eq!(login_password.autocomplete, "current-password");
    assert_eq!(login_password.autocapitalize, "off");
    assert_eq!(login_password.autocorrect, "off");
    assert_eq!(login_password.spellcheck, "false");
    assert!(!login_password.suppress_password_managers);

    let oneoff_masked = attrs_for(
        TextKind::Secret {
            masked: true,
            kind: SecretKind::OneOffSecret,
        },
        EnterHint::Go,
    );
    assert_eq!(oneoff_masked.element, FieldElement::SecretInput);
    assert_eq!(oneoff_masked.input_type, "password");
    assert_eq!(oneoff_masked.input_mode, "");
    assert_eq!(oneoff_masked.autocomplete, "off");
    assert!(oneoff_masked.suppress_password_managers);

    let recovery = attrs_for(
        TextKind::Secret {
            masked: false,
            kind: SecretKind::OneOffSecret,
        },
        EnterHint::Go,
    );
    assert_eq!(recovery.element, FieldElement::ShownSecretInput);
    assert_eq!(recovery.input_type, "text");
    assert_eq!(recovery.input_mode, "");
    assert_eq!(recovery.autocomplete, "off");
    assert_eq!(recovery.autocorrect, "off");
    assert_eq!(recovery.spellcheck, "false");
    assert!(recovery.suppress_password_managers);
}

#[test]
fn a_secret_on_a_computer_is_a_password_field_unless_a_text_field_is_as_private() {
    let control = FieldElement::for_secret_on_a_computer;
    assert_eq!(control(false), FieldElement::SecretInput);
    assert_eq!(control(true), FieldElement::ShownSecretInput);
}

#[test]
fn mount_transition_enforces_single_mounted_control_and_secret_wipe() {
    let all = [
        None,
        Some(FieldElement::TextArea),
        Some(FieldElement::LineInput),
        Some(FieldElement::SecretInput),
        Some(FieldElement::ShownSecretInput),
    ];
    for prev in all {
        for next in all {
            let plan = mount_transition(prev, next);
            if prev == next {
                assert_eq!(plan.attach, None);
                assert!(!plan.detach_textarea);
                assert!(!plan.detach_line);
                assert_eq!(plan.leave_secret, None);
                continue;
            }
            assert_eq!(plan.attach, next);
            assert_eq!(plan.detach_textarea, prev == Some(FieldElement::TextArea));
            assert_eq!(plan.detach_line, prev == Some(FieldElement::LineInput));
            assert_eq!(plan.leave_secret, prev.filter(|p| p.is_secret()));
        }
    }
}

/// A browser offers to save what is typed into an element that was a password field
/// once, so a control either always is one or never.
#[test]
fn a_control_is_always_or_never_a_password_field() {
    for kind in [SecretKind::LoginPassword, SecretKind::OneOffSecret] {
        for masked in [true, false] {
            let attrs = attrs_for(TextKind::Secret { masked, kind }, EnterHint::Go);
            assert!(attrs.element.is_secret());
            assert_eq!(
                attrs.element == FieldElement::SecretInput,
                attrs.input_type == "password",
                "{kind:?}, masked {masked}"
            );
        }
    }
    for kind in [
        LineKind::Url,
        LineKind::Search,
        LineKind::Username,
        LineKind::Prose,
        LineKind::Name,
        LineKind::Identifier,
    ] {
        let attrs = attrs_for(TextKind::Line(kind), EnterHint::Go);
        assert!(!attrs.element.is_secret());
        assert_ne!(attrs.input_type, "password", "{kind:?}");
    }
}

#[test]
fn slash_command_draft_disables_autocorrect_and_restores_after() {
    for plain in ["", "hello", "hello /goto", "//literal slash", "  //escaped"] {
        assert!(!is_slash_command_draft(plain), "plain={plain:?}");
        let attrs = attrs_for_phone_text(TextKind::Composer, EnterHint::Send, false, plain);
        assert_eq!(attrs.autocorrect, "on", "plain={plain:?}");
        assert_eq!(attrs.spellcheck, "true", "plain={plain:?}");
        assert_eq!(attrs.autocapitalize, "sentences", "plain={plain:?}");
        assert_eq!(attrs.enter_key_hint, "enter");
    }
    for cmd in ["/", "/goto", "/goto 2026-11-30", "  /topic new"] {
        assert!(is_slash_command_draft(cmd), "cmd={cmd:?}");
        let attrs = attrs_for_phone_text(TextKind::Composer, EnterHint::Send, false, cmd);
        assert_eq!(attrs.autocorrect, "off", "cmd={cmd:?}");
        assert_eq!(attrs.spellcheck, "false", "cmd={cmd:?}");
        assert_eq!(attrs.autocapitalize, "off", "cmd={cmd:?}");
        assert_eq!(attrs.enter_key_hint, "enter");

        let attrs_send = attrs_for_phone_text(TextKind::Composer, EnterHint::Send, true, cmd);
        assert_eq!(attrs_send.autocorrect, "off");
        assert_eq!(attrs_send.spellcheck, "false");
        assert_eq!(attrs_send.autocapitalize, "off");
        assert_eq!(attrs_send.enter_key_hint, "send");
    }
    // Prose line fields stay on even if text starts with "/".
    let prose = attrs_for_phone_text(
        TextKind::Line(LineKind::Prose),
        EnterHint::Done,
        false,
        "/topic",
    );
    assert_eq!(prose.autocorrect, "on");
    assert_eq!(prose.spellcheck, "true");
    assert_eq!(prose.autocapitalize, "sentences");
    // Identifier, search, URL, username, and secret fields stay off regardless of text.
    for kind in [
        TextKind::Line(LineKind::Url),
        TextKind::Line(LineKind::Search),
        TextKind::Line(LineKind::Username),
        TextKind::Line(LineKind::Identifier),
        TextKind::Secret {
            masked: true,
            kind: SecretKind::LoginPassword,
        },
        TextKind::Secret {
            masked: false,
            kind: SecretKind::OneOffSecret,
        },
    ] {
        let attrs = attrs_for_phone_text(kind, EnterHint::Go, false, "plain");
        assert_eq!(attrs.autocorrect, "off");
        assert_eq!(attrs.spellcheck, "false");
        assert_eq!(attrs.autocapitalize, "off");
    }
}

#[test]
fn the_composers_return_key_says_send_only_with_the_setting() {
    let off = attrs_for_phone(TextKind::Composer, EnterHint::Send, false);
    let on = attrs_for_phone(TextKind::Composer, EnterHint::Send, true);
    assert_eq!(off.enter_key_hint, "enter");
    assert_eq!(on.enter_key_hint, "send");
    assert_eq!(attrs_for(TextKind::Composer, EnterHint::Send), off);
    // One-line and secret fields keep the engine's hint, whatever the setting.
    for kind in [
        TextKind::Line(LineKind::Search),
        TextKind::Secret {
            masked: true,
            kind: SecretKind::LoginPassword,
        },
    ] {
        assert_eq!(
            attrs_for_phone(kind, EnterHint::Search, true),
            attrs_for_phone(kind, EnterHint::Search, false)
        );
    }
}
