use matrix_sdk::ruma::api::client::uiaa::{AuthFlow, AuthType, UiaaInfo};

use super::password_offered;

fn flows(flows: &[&[AuthType]]) -> UiaaInfo {
    UiaaInfo::new(
        flows
            .iter()
            .map(|stages| AuthFlow::new(stages.to_vec()))
            .collect(),
    )
}

#[test]
fn only_a_password_alone_counts_as_offered() {
    assert!(password_offered(&flows(&[&[AuthType::Password]])));
    // One way among several is enough.
    assert!(password_offered(&flows(&[
        &[AuthType::Sso],
        &[AuthType::Password]
    ])));
    // Single sign-on only, an authentication service, or nothing at all.
    assert!(!password_offered(&flows(&[&[AuthType::Sso]])));
    assert!(!password_offered(&flows(&[&[AuthType::OAuth]])));
    assert!(!password_offered(&flows(&[])));
    assert!(!password_offered(&flows(&[&[]])));
    // A password and something we cannot give.
    assert!(!password_offered(&flows(&[&[
        AuthType::Password,
        AuthType::EmailIdentity
    ]])));
    // ...unless that part is done already.
    let mut info = flows(&[&[AuthType::EmailIdentity, AuthType::Password]]);
    info.completed = vec![AuthType::EmailIdentity];
    assert!(password_offered(&info));
    // A password that was taken already is not asked for again.
    let mut info = flows(&[&[AuthType::Password]]);
    info.completed = vec![AuthType::Password];
    assert!(!password_offered(&info));
}
