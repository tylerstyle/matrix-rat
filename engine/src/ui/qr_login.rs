//! Logging in with a QR code: the page of the login screen, step by step. The code and the
//! field for the digits are drawn as when a device is added ([`super::grant`]).

use ratatui::Frame;
use ratatui::layout::Rect;

use super::devices::{Dialog, draw_dialog};
use super::grant::{CodeWords, digits_dialog, draw_code_step};
use crate::app::App;
use crate::devices::Click;
use crate::qr_login::{KeysFocus, QrLogin, Step, end_words, left_words, may_try_again};
use crate::theme::Role;

const TITLE: &str = "Log in with a QR code";

const WORDS: CodeWords = CodeWords {
    title: TITLE,
    how: "On a device that is logged in, choose to link a new device and scan this code.",
    warning: "Only with a device of your own: whoever scans it chooses the account you get \
              here.",
};

pub(super) fn draw(frame: &mut Frame, app: &mut App, area: Rect, login: &mut QrLogin) {
    let mut body: Vec<(String, Role)> = Vec::new();
    let mut buttons = Vec::new();
    let mut footer = "Esc cancel";
    let text = |text: &str| (text.to_owned(), Role::Text);
    let muted = |text: &str| (text.to_owned(), Role::Muted);
    let gap = || (String::new(), Role::Text);
    match &mut login.step {
        Step::Code(code) => return draw_code_step(frame, app, area, code, &WORDS),
        Step::Digits(digits) => {
            return draw_dialog(frame, app, area, digits_dialog(TITLE, digits));
        }
        Step::Making => {
            body.push(muted("Asking the server for a code…"));
            buttons.push((" Cancel ", Click::Cancel, false));
        }
        Step::Approve { user_code } => {
            body.push(text("Now approve the login on the other device."));
            if let Some(code) = user_code {
                body.push(gap());
                body.push(muted(
                    "If it shows a code to compare, or asks for one, it is this:",
                ));
                body.push((code.clone(), Role::StatusKey));
            }
            buttons.push((" Cancel ", Click::Cancel, false));
        }
        Step::Keys { asked: None } => {
            body.push(muted("Approved. Getting your keys from the other device…"));
            buttons.push((" Cancel ", Click::Cancel, false));
        }
        Step::Keys { asked: Some(focus) } => {
            body.push(text(
                "This device is logged in already, and is getting your keys. If you stop \
                 now, it is logged out again.",
            ));
            footer = "Tab choose · Enter · Esc go on";
            let on = *focus == KeysFocus::GoOn;
            buttons.push((" Go on ", Click::Cancel, on));
            buttons.push((" Stop ", Click::Confirm, !on));
        }
        Step::Stopping { .. } => {
            body.push(muted("Stopping: what was begun is undone…"));
            footer = "Wait a moment";
        }
        Step::Ended { end, left } => {
            body.push((end_words(*end).to_owned(), Role::Error));
            if let Some(left) = left_words(*end, *left) {
                body.push(gap());
                body.push(text(left));
            }
            if may_try_again(*end) {
                footer = "Enter new code · Esc back";
                buttons.push((" New code ", Click::NewCode, true));
                buttons.push((" Back ", Click::Cancel, false));
            } else {
                footer = "Enter · Esc back";
                buttons.push((" Back ", Click::Cancel, true));
            }
        }
    }
    let dialog = Dialog {
        title: TITLE,
        footer,
        body,
        fields: Vec::new(),
        buttons,
        disabled: &[],
        note: None,
        paste_text: false,
    };
    draw_dialog(frame, app, area, dialog);
}
