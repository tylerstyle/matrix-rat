use crate::manage::{NewPopup, Stage};
use crate::matrix::Doubt;

#[test]
fn a_popup_opened_anew_keeps_nothing_that_was_said_of_a_person() {
    let mut popup = NewPopup::new(Stage::Invite);
    popup.past = Some(crate::matrix::PastMessages::Shareable);
    popup.user.set("@bob:example.org");
    popup.set_doubt("@bob:example.org".into(), Doubt::NoLongerVerified);
    assert!(!popup.share_offered());
    popup.go(Stage::Invite);
    assert_eq!(popup.doubt(), None);
    assert!(popup.share_offered());
    assert!(popup.share_past);
    // And whoever is in the field is asked about again.
    assert_eq!(popup.person_to_check().as_deref(), Some("@bob:example.org"));
}
