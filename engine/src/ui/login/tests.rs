use ratatui::layout::Rect;

use crate::action::Action;
use crate::app::App;
use crate::matrix::ReauthKind;
use crate::modal::{LoginForm, Modal};
use crate::ui::hit::HitId;

#[test]
fn narrow_browser_reauth_wraps_login_and_logout_buttons() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let mut app = App::demo();
    let target = crate::matrix::ReauthTarget {
        homeserver: "https://example.org".into(),
        user_id: "@alice:example.org".into(),
        device_id: "DEV1".into(),
        kind: ReauthKind::Browser,
        client_id: None,
    };
    app.modal = Some(Modal::Login(LoginForm::reauth(
        target,
        "Session expired. Sign in again.".into(),
    )));
    let mut terminal = Terminal::new(TestBackend::new(36, 23)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let buf = terminal.backend().buffer();
    let login_rect = app
        .hits
        .last_rect_of(HitId::Do(Action::LoginBrowser))
        .unwrap();
    let logout_rect = app
        .hits
        .last_rect_of(HitId::Do(Action::LoginLogout))
        .unwrap();
    let text_at =
        |r: Rect| -> String { (r.x..r.right()).map(|x| buf[(x, r.y)].symbol()).collect() };
    assert_eq!(text_at(login_rect), " Log in with browser ");
    assert_eq!(text_at(logout_rect), " Log out ");
    assert_ne!(login_rect.y, logout_rect.y);
}
