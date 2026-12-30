//! Keys and clicks in user info, and what each of its rows does. The steps on a person that ask
//! first (ignoring, a role, removing, banning) are in `app/person.rs`, the same as in Room info.

use crate::action::Pane;
use crate::app::App;
use crate::complete::MentionMark;
use crate::identity::{ChangedPerson, Warning};
use crate::input::{KeyCode, KeyModifiers};
use crate::manage::Confirm;
use crate::matrix::{ManageCmd, MatrixCmd, UserVerifyStatus, VerifyCmd, fallback_localpart};
use crate::modal::Modal;
use crate::people::{UserAction, UserInfoRow, UserPending};
use crate::person::PersonStep;
use crate::text::{is_blank, sanitize_line};
use crate::ui::hit::InputTarget;

impl App {
    pub(in crate::app) fn escape_user_info(&mut self) {
        if self.escapes_question() {
            return;
        }
        let Some(Modal::UserInfo(popup)) = &mut self.modal else {
            return;
        };
        if std::mem::take(&mut popup.on_top).is_open() {
            return;
        }
        self.modal = None;
    }

    pub(in crate::app) fn scroll_user_info(&mut self, lines: isize) {
        let Some(Modal::UserInfo(popup)) = &mut self.modal else {
            return;
        };
        popup.scroll = popup.scroll.saturating_add_signed(lines);
        popup.reveal = false;
        popup.drawn = None;
    }

    pub(in crate::app) fn on_user_info_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let ctx_uid = match &self.modal {
            Some(Modal::UserInfo(popup)) => {
                if popup.busy.is_some() {
                    return;
                }
                popup.user_id.clone()
            }
            _ => return,
        };
        let ctx = self.user_info_ctx(&ctx_uid);
        let Some(Modal::UserInfo(popup)) = &mut self.modal else {
            return;
        };
        if popup.on_top.reason().is_some() {
            if code == KeyCode::Enter && plain {
                self.person_reason_given();
            } else {
                self.type_in(InputTarget::BanReason, code, mods);
            }
            return;
        }
        if popup.on_top.roles().is_some() {
            if code == KeyCode::Enter && plain {
                self.person_role_chosen();
            }
            return;
        }
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        match code {
            KeyCode::Char('c') if plain => self.copy_user_info_id(),
            KeyCode::Enter if plain => {
                if let Some(row) = popup.current(&ctx) {
                    self.activate_user_info_row(row);
                }
            }
            _ => {}
        }
    }

    pub(in crate::app) fn copy_user_info_id(&mut self) {
        let Some(Modal::UserInfo(popup)) = &mut self.modal else {
            return;
        };
        if popup.busy.is_some() {
            return;
        }
        let user_id = popup.user_id.clone();
        popup.error = None;
        popup.notice = Some("Copied Matrix ID".to_owned());
        self.asking.withdraw();
        self.pending_copy = Some(user_id.into());
        self.show_toast("Matrix ID copied");
    }

    pub(in crate::app) fn click_user_info_row(&mut self, index: usize) {
        let ctx_uid = match &self.modal {
            Some(Modal::UserInfo(popup)) if popup.busy.is_none() => popup.user_id.clone(),
            _ => return,
        };
        let ctx = self.user_info_ctx(&ctx_uid);
        let row = {
            let Some(Modal::UserInfo(popup)) = &mut self.modal else {
                return;
            };
            let rows = popup.rows(&ctx);
            let Some(row) = rows.get(index).copied() else {
                return;
            };
            popup.select(index, &ctx);
            row
        };
        self.activate_user_info_row(row);
    }

    pub(in crate::app) fn activate_user_info_row(&mut self, row: UserInfoRow) {
        let request = self.next_request();
        let ctx_uid = match &self.modal {
            Some(Modal::UserInfo(popup)) if popup.busy.is_none() => popup.user_id.clone(),
            _ => return,
        };
        let ctx = self.user_info_ctx(&ctx_uid);
        match row {
            UserInfoRow::SharedRoom(index) => {
                let target_id = {
                    let Some(Modal::UserInfo(popup)) = &self.modal else {
                        return;
                    };
                    popup.shared_rooms().get(index).map(|r| r.room_id.clone())
                };
                let Some(room_id) = target_id else {
                    return;
                };
                let Some(room_idx) = self.rooms.iter().position(|r| r.id == room_id) else {
                    return self.refuse("That room is not in your room list yet.");
                };
                self.modal = None;
                self.show_room(room_idx);
            }
            UserInfoRow::Action(action) => {
                let disabled_reason = {
                    let Some(Modal::UserInfo(popup)) = &self.modal else {
                        return;
                    };
                    popup.action_disabled_reason(action, &ctx)
                };
                if let Some(reason) = disabled_reason {
                    if let Some(Modal::UserInfo(popup)) = &mut self.modal {
                        popup.notice = None;
                    }
                    return self.refuse(reason);
                }
                // Nothing can be sent now: what sends something says why instead, once its
                // question is answered, and is not busy waiting for an answer.
                let offline = (!self.worker_live()).then(|| self.offline_or_demo_reason());

                match action {
                    UserAction::DirectChat => {
                        let Some(Modal::UserInfo(popup)) = &mut self.modal else {
                            return;
                        };
                        popup.error = None;
                        popup.notice = None;
                        let user_id = popup.user_id.clone();
                        if let Some(reason) = offline {
                            return self.refuse(reason);
                        }
                        let question = Confirm::NewChat(user_id.clone());
                        if self.row_question() == Some(&question) {
                            if self.row_pressed(question) {
                                self.start_chat_with(&user_id);
                            }
                            return;
                        }
                        let Some(Modal::UserInfo(popup)) = &mut self.modal else {
                            return;
                        };
                        popup.wait_for(UserPending::Chat(request), "Opening the chat…");
                        self.manage(ManageCmd::DirectChat {
                            request,
                            user_id,
                            create: false,
                        });
                    }
                    UserAction::Mention => {
                        let (user_id, name) = {
                            let Some(Modal::UserInfo(popup)) = &self.modal else {
                                return;
                            };
                            (popup.user_id.clone(), popup.display_name())
                        };
                        self.modal = None;
                        self.mention_user_in_composer(&user_id, &name);
                    }
                    UserAction::AcceptIdentity | UserAction::WithdrawVerification => {
                        let (warning, person) = {
                            let Some(Modal::UserInfo(popup)) = &mut self.modal else {
                                return;
                            };
                            // The one the details speak of.
                            let warning = if action == UserAction::AcceptIdentity {
                                Warning::Changed
                            } else if popup.verify_status() == UserVerifyStatus::Lapsed {
                                Warning::Lapsed
                            } else {
                                Warning::VerifiedChanged
                            };
                            popup.clear_subprompts();
                            popup.error = None;
                            popup.notice = None;
                            let person = ChangedPerson {
                                user_id: popup.user_id.clone(),
                                name: crate::text::truncate(
                                    &sanitize_line(&popup.display_name()),
                                    crate::identity::NAME_MAX,
                                ),
                                warning,
                                key: popup.profile.as_ref().and_then(|p| p.identity),
                                number: 0,
                            };
                            (warning, person)
                        };
                        if let Some(request) = self.resolve_identity(person)
                            && let Some(Modal::UserInfo(popup)) = &mut self.modal
                        {
                            popup.wait_for(
                                UserPending::Identity(request),
                                if warning == Warning::Changed {
                                    "Accepting…"
                                } else {
                                    "Withdrawing…"
                                },
                            );
                        }
                    }
                    UserAction::Verify => {
                        let refusal = if let Some(reason) = offline {
                            Some(reason)
                        } else {
                            let active = self.verify.active().is_some();
                            active.then_some("Finish the active verification first.")
                        };
                        if let Some(reason) = refusal {
                            return self.refuse(reason);
                        }
                        let user_id = {
                            let Some(Modal::UserInfo(popup)) = &mut self.modal else {
                                return;
                            };
                            popup.clear_subprompts();
                            popup.error = None;
                            popup.notice = Some("Verification requested…".to_owned());
                            popup.user_id.clone()
                        };
                        self.send_matrix(MatrixCmd::Verification(VerifyCmd::RequestUser {
                            user_id,
                        }));
                    }
                    UserAction::IgnoreToggle if ctx.ignored => {
                        self.person_pressed(PersonStep::Unignore)
                    }
                    UserAction::IgnoreToggle => self.person_pressed(PersonStep::Ignore),
                    UserAction::Role => self.person_pressed(PersonStep::Role),
                    UserAction::Kick => self.person_pressed(PersonStep::Remove),
                    UserAction::Ban => self.person_pressed(PersonStep::Ban),
                    UserAction::Unban => self.person_pressed(PersonStep::Unban),
                }
            }
        }
    }

    pub(in crate::app) fn mention_user_in_composer(&mut self, user_id: &str, display_name: &str) {
        let mut label = sanitize_line(display_name);
        if is_blank(&label) {
            label = fallback_localpart(user_id);
        }
        self.delete_selected();
        let cursor = self.composer.cursor().min(self.composer.text().len());
        let before = &self.composer.text()[..cursor];
        let after = &self.composer.text()[cursor..];
        let lead = if before.is_empty()
            || before.ends_with(char::is_whitespace)
            || before.ends_with('(')
            || before.ends_with('[')
        {
            ""
        } else {
            " "
        };
        let tail = match after.chars().next() {
            None => " ",
            Some(ch)
                if ch.is_whitespace()
                    || matches!(ch, ',' | '.' | ':' | ';' | '!' | '?' | ')' | ']') =>
            {
                ""
            }
            _ => " ",
        };
        let mention_at = cursor + lead.len();
        let insert = format!("{lead}{label}{tail}");
        self.insert_composer_text(&insert);
        self.complete
            .marks
            .push(MentionMark::user(label, user_id.to_owned()).with_at(Some(mention_at)));
        self.set_focus(Pane::Composer);
        self.sync_completion();
    }
}
