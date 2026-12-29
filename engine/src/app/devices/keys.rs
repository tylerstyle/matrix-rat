//! The key backup window: its first page with the state of the backup, and the keys and clicks
//! of all its pages. What is behind a page is elsewhere: files of keys in `key_files.rs`,
//! setting recovery up and a new recovery key in `app/recovery.rs`, catching messages while
//! logged out in `app/catching.rs`.

use crate::app::App;
use crate::devices::{
    Click, ExportForm, ImportForm, KeysStage, no_recovery_key_reason, wants_recovery_key,
};
use crate::input::{KeyCode, KeyModifiers};
use crate::modal::{Modal, RecoveryForm};
use crate::ui::hit::InputTarget;

impl App {
    pub(in crate::app) fn keys_click(&mut self, click: Click) {
        let download_dir = (click == Click::Export).then(|| self.download_dir());
        let Some(Modal::Keys(popup)) = &mut self.modal else {
            return;
        };
        match (&mut popup.stage, click) {
            (KeysStage::Status, Click::Cancel) => {
                self.modal = None;
                self.bump_modal_gen();
                self.fs_queries.clear_keys();
            }
            (KeysStage::Status, Click::RecoveryKey) => {
                if wants_recovery_key(self.verify.security) {
                    self.open_modal(Modal::Recovery(RecoveryForm::default()));
                } else {
                    self.show_toast(no_recovery_key_reason(self.verify.security));
                }
            }
            (KeysStage::Status, Click::Export | Click::Import)
                if !self.platform.has_key_files() =>
            {
                self.show_toast(crate::platform::BROWSER_KEYS_UNAVAILABLE);
            }
            (KeysStage::Status, Click::Export) => {
                if self.fs_queries.default_export.is_some() {
                    return;
                }
                let download_dir = download_dir.unwrap_or_default();
                let date = crate::time::Zone::Local
                    .now()
                    .strftime("%Y-%m-%d")
                    .to_string();
                let id = self.fs_queries.alloc_id();
                self.fs_queries.default_export = Some(crate::app::fs_query::PendingDefaultExport {
                    id,
                    started_at: crate::time::Instant::now(),
                    modal_gen: self.modal_gen,
                });
                self.dispatch_fs_query(crate::app::fs_query::FsQuery {
                    id,
                    kind: crate::app::fs_query::FsQueryKind::DefaultExportPath {
                        download_dir,
                        date,
                    },
                });
            }
            (KeysStage::Status, Click::Import) => {
                self.fs_queries.clear_keys();
                popup.stage = KeysStage::Import(ImportForm::new());
            }
            (KeysStage::Export(_) | KeysStage::Import(_), Click::Cancel) => {
                // What was typed goes with the form. A request that is under way goes
                // on; its outcome is told in a toast.
                self.fs_queries.clear_keys();
                popup.stage = KeysStage::Status;
            }
            (KeysStage::Export(_), Click::Confirm) => self.submit_export(),
            (KeysStage::Import(_), Click::Confirm) => self.submit_import(),
            (KeysStage::Status, Click::SetUpRecovery) => {
                self.fs_queries.clear_keys();
                self.recovery_start(false);
            }
            (KeysStage::Status, Click::ResetRecoveryKey) => {
                self.fs_queries.clear_keys();
                self.recovery_start(true);
            }
            (KeysStage::Status, Click::Catch) => {
                self.fs_queries.clear_keys();
                self.catch_open();
            }
            (KeysStage::SetUp(_) | KeysStage::Key(_), _) => self.recovery_click(click),
            (KeysStage::Catch(_), _) => self.catch_click(click),
            _ => {}
        }
    }

    pub(in crate::app) fn on_keys_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let Some(Modal::Keys(popup)) = &mut self.modal else {
            return;
        };
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        // A form: where the focus is, how many places it has, and whether it is busy.
        let (focus, slots, fields, busy) = match &mut popup.stage {
            KeysStage::Status => {
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                let click = match code {
                    KeyCode::Enter => Some(popup.focused(self.verify.security)),
                    KeyCode::Tab | KeyCode::Right | KeyCode::Down => {
                        popup.step_for(1, self.platform);
                        None
                    }
                    KeyCode::BackTab | KeyCode::Left | KeyCode::Up => {
                        popup.step_for(-1, self.platform);
                        None
                    }
                    KeyCode::Char('k') if plain => Some(Click::RecoveryKey),
                    KeyCode::Char('s') if plain => Some(Click::SetUpRecovery),
                    KeyCode::Char('r') if plain => Some(Click::ResetRecoveryKey),
                    KeyCode::Char('c') if plain => Some(Click::Catch),
                    KeyCode::Char('e') if plain => Some(Click::Export),
                    KeyCode::Char('i') if plain => Some(Click::Import),
                    _ => None,
                };
                if let Some(click) = click {
                    self.devices_click(click);
                }
                return;
            }
            KeysStage::SetUp(_) | KeysStage::Key(_) => {
                self.on_recovery_key(code, mods);
                return;
            }
            KeysStage::Catch(_) => {
                self.on_catch_key(code, mods);
                return;
            }
            KeysStage::Export(form) => (
                &mut form.focus,
                ExportForm::SLOTS,
                ExportForm::FIELDS,
                form.request.is_some() || self.fs_queries.export_stat.is_some(),
            ),
            KeysStage::Import(form) => (
                &mut form.focus,
                ImportForm::SLOTS,
                ImportForm::FIELDS,
                form.request.is_some() || self.fs_queries.import_stat.is_some(),
            ),
        };
        let step = |focus: &mut usize, delta: isize| {
            *focus = (*focus as isize + delta).rem_euclid(slots as isize) as usize;
        };
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        let click = match code {
            _ if busy => None,
            KeyCode::Tab | KeyCode::Down => {
                step(focus, 1);
                None
            }
            KeyCode::BackTab | KeyCode::Up => {
                step(focus, -1);
                None
            }
            KeyCode::Left | KeyCode::Right if *focus >= fields => {
                *focus = if *focus == fields { fields + 1 } else { fields };
                None
            }
            // Enter moves on through the fields; from the last one it sends.
            KeyCode::Enter if *focus + 1 < fields => {
                step(focus, 1);
                None
            }
            KeyCode::Enter if *focus == fields + 1 => Some(Click::Cancel),
            KeyCode::Enter => Some(Click::Confirm),
            _ => {
                let slot = *focus;
                self.type_in(InputTarget::Devices(slot), code, mods);
                None
            }
        };
        if let Some(click) = click {
            self.devices_click(click);
        }
    }
}

#[cfg(test)]
mod tests;
