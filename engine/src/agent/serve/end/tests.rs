use super::{EXIT_NEED_LOGIN, EXIT_TEMPORARY, End, NeedLogin, NotNow, exit_code};

#[test]
fn only_a_missing_login_ends_as_one() {
    let need = End::NeedLogin.into_error("bot");
    assert!(need.is::<NeedLogin>());
    assert_eq!(need.to_string(), End::NeedLogin.message("bot"));
    assert_eq!(exit_code(&need), Some(78));
    let gone = End::WorkerGone.into_error("bot");
    assert!(!gone.is::<NeedLogin>());
    assert_eq!(gone.to_string(), End::WorkerGone.message("bot"));
    assert_eq!(exit_code(&gone), None);
}

/// A session that could not be opened just now (a keyring still locked after boot, a
/// store that could not be read) is no missing login: `serve` ends with 75, which a
/// service that restarts on failure starts again, and says what is in the way (C8-6).
/// One that cannot be used as it is, or a newer matrix-rat's, still needs a person: 78.
#[test]
fn a_session_held_back_for_now_ends_as_a_temporary_failure_that_names_its_cause() {
    use crate::matrix::Hold;
    let locked = End::Held(Hold::Keyring).into_error("bot");
    assert_eq!(exit_code(&locked), Some(EXIT_TEMPORARY));
    assert_eq!(EXIT_TEMPORARY, 75);
    let told = locked.to_string();
    assert!(told.contains("keyring"), "{told}");
    // Also when it holds no entry: a keyring not unlocked yet can look empty.
    assert!(told.contains("holds no entry for the session"), "{told}");
    assert!(told.contains("matrix-rat --profile bot serve"), "{told}");
    let unread = End::Held(Hold::Unreadable).into_error("bot");
    assert_eq!(exit_code(&unread), Some(75));
    assert!(unread.to_string().contains("could not be read"));
    for hold in [Hold::Unusable, Hold::Newer] {
        let held = End::Held(hold).into_error("bot");
        assert_eq!(exit_code(&held), Some(EXIT_NEED_LOGIN), "{hold:?}");
        assert!(held.to_string().contains(hold.cause()), "{hold:?}");
    }
    assert!(
        End::Held(Hold::Newer)
            .message("bot")
            .contains("newer matrix-rat")
    );
    // Their Debug names no profile.
    let not_now = NotNow(End::Held(Hold::Keyring).message("secret-profile"));
    assert_eq!(format!("{not_now:?}"), "NotNow");
    let need = NeedLogin(End::NeedLogin.message("secret-profile"));
    assert_eq!(format!("{need:?}"), "NeedLogin");
}
