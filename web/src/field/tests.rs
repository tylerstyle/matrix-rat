use matrix_rat_engine::engine::{EnterHint, KeyModifiers, SecretKind, TextKind};

use super::element::FieldElement;
use super::focus::GestureFocus;
use super::{FieldTarget, SyncedFieldSnapshot, can_skip_field_sync};
use crate::keys::KeyDown;

pub(super) const NONE: KeyModifiers = KeyModifiers::NONE;
pub(super) const SHIFT: KeyModifiers = KeyModifiers::SHIFT;
pub(super) const CTRL: KeyModifiers = KeyModifiers::CONTROL;
pub(super) const ALT: KeyModifiers = KeyModifiers::ALT;

pub(super) fn down<'a>(key: &'a str, code: &'a str) -> KeyDown<'a> {
    KeyDown {
        key,
        code,
        ..KeyDown::default()
    }
}

pub(super) const COMPOSER: FieldTarget = FieldTarget {
    kind: TextKind::Composer,
    label: "Message",
    focused: true,
    auto_focus: false,
};
pub(super) const TAP_TEXT: GestureFocus = GestureFocus::GridTap {
    tapped_text_hit: true,
};

/// `#field` is written in one place, and what it holds is asked about there: an open
/// composition keeps its text only as long as that is for the same place.
#[test]
fn whatever_writes_the_field_asks_whether_what_it_holds_is_stale() {
    let shell = include_str!("../shell.rs");
    let files = [
        include_str!("../shell/grid.rs"),
        include_str!("../shell/input.rs"),
        include_str!("../shell/notifications.rs"),
        include_str!("../shell/overlays.rs"),
        include_str!("../shell/pictures.rs"),
        include_str!("../shell/session.rs"),
        include_str!("../shell/start.rs"),
        include_str!("../shell/window.rs"),
    ];
    let modules = shell.lines().filter(|line| line.starts_with("mod "));
    assert_eq!(modules.count(), files.len(), "a file of shell/ is missing");
    let shell = [shell, &files.concat()].concat();
    let (before, rest) = shell.split_once("fn sync_field(").expect("the function");
    let (body, after) = rest.split_once("\n    }\n").expect("its end");
    assert!(body.contains(".take_field_stale()") && body.contains("force_sync || stale"));
    for elsewhere in [before, after] {
        let code: String = elsewhere.split_whitespace().collect();
        for other in [".take_field_stale()", "self.field.sync(", "field().sync("] {
            assert!(!code.contains(other), "{other}");
        }
    }
}

#[test]
fn field_sync_skips_only_identical_non_secret_idle_snapshots() {
    let snap = |text: &str, cursor: usize, focused: Option<FieldElement>| {
        SyncedFieldSnapshot::from_non_secret(
            COMPOSER,
            text,
            cursor,
            "Send",
            !text.is_empty(),
            EnterHint::Send,
            true,
            focused,
            false,
        )
    };
    let a = snap("hello", 5, Some(FieldElement::TextArea));
    assert!(can_skip_field_sync(a, a, GestureFocus::None, false));
    // Forced resync or user gesture always runs DOM sync.
    assert!(!can_skip_field_sync(a, a, GestureFocus::None, true));
    assert!(!can_skip_field_sync(a, a, TAP_TEXT, false));
    // Any change in text, cursor, or DOM focus invalidates the skip.
    assert!(!can_skip_field_sync(
        a,
        snap("hello!", 6, Some(FieldElement::TextArea)),
        GestureFocus::None,
        false
    ));
    assert!(!can_skip_field_sync(
        a,
        snap("hello", 2, Some(FieldElement::TextArea)),
        GestureFocus::None,
        false
    ));
    assert!(!can_skip_field_sync(
        a,
        snap("hello", 5, None),
        GestureFocus::None,
        false
    ));
    // Secrets never produce a cacheable snapshot.
    let secret = FieldTarget {
        kind: TextKind::Secret {
            masked: true,
            kind: SecretKind::LoginPassword,
        },
        label: "Password",
        focused: true,
        auto_focus: false,
    };
    let s = SyncedFieldSnapshot::from_non_secret(
        secret,
        "pass",
        4,
        "Log in",
        true,
        EnterHint::Go,
        true,
        Some(FieldElement::SecretInput),
        false,
    );
    assert!(s.is_none());
    assert!(!can_skip_field_sync(s, s, GestureFocus::None, false));
}

#[test]
fn synced_field_snapshot_debug_redacts_text_digest() {
    let snap = SyncedFieldSnapshot::from_non_secret(
        COMPOSER,
        "yes",
        3,
        "Send",
        true,
        EnterHint::Send,
        true,
        Some(FieldElement::TextArea),
        false,
    )
    .expect("composer produces a non-secret snapshot");
    let rendered = format!("{snap:?}");
    let hex: String = snap
        .text_digest
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let bytes_repr = format!("{:?}", snap.text_digest);
    assert!(rendered.contains("<text digest>"), "{rendered}");
    assert!(!rendered.contains("yes"), "{rendered}");
    assert!(!rendered.contains(&hex), "{rendered}");
    assert!(!rendered.contains(&hex[..8]), "{rendered}");
    assert!(!rendered.contains(&bytes_repr), "{rendered}");
}
