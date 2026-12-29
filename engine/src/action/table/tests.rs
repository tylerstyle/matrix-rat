//! The table compared with the lists it replaces, for every action.

use super::*;
use crate::keymap;
use std::collections::HashSet;

/// Every action there is, with each argument it can have (a number stands for all numbers).
pub(crate) fn every_action() -> Vec<Action> {
    let mut all: Vec<Action> = ACTIONS.iter().map(|spec| spec.action).collect();
    all.extend(crate::modal::Setting::ALL.map(Action::Setting));
    all.extend([
        Action::LoginSubmit,
        Action::LoginBrowser,
        Action::LoginQr,
        Action::LoginLogout,
        Action::LoginRetry,
        Action::RecoverySubmit,
        Action::CloseModal,
        Action::OpenRoom(1),
        Action::SelectTheme(1),
        Action::SeekAudio(Dir::Up),
        Action::SeekAudio(Dir::Down),
        Action::ShowCrashNote,
        Action::ReadNotice,
        Action::RestartWorker,
        Action::ApplyUpdate,
        Action::Verify(crate::verify::Button::Accept),
        Action::Verify(crate::verify::Button::Decline),
        Action::Verify(crate::verify::Button::Start),
        Action::Verify(crate::verify::Button::Match),
        Action::Verify(crate::verify::Button::Mismatch),
        Action::Verify(crate::verify::Button::Cancel),
        Action::Verify(crate::verify::Button::Close),
        Action::Verify(crate::verify::Button::Show),
        Action::Verify(crate::verify::Button::SetUp),
        Action::Verify(crate::verify::Button::OpenPage),
        Action::Verify(crate::verify::Button::TryAgain),
        Action::Verify(crate::verify::Button::Retry),
        Action::Verify(crate::verify::Button::VerifyAgain),
        Action::Verify(crate::verify::Button::RecoveryKey),
        Action::Manage(crate::manage::Click::Stage(crate::manage::Stage::Choose)),
        Action::Manage(crate::manage::Click::Stage(crate::manage::Stage::Direct)),
        Action::Manage(crate::manage::Click::Stage(crate::manage::Stage::Create)),
        Action::Manage(crate::manage::Click::Stage(
            crate::manage::Stage::CreateSpace,
        )),
        Action::Manage(crate::manage::Click::Stage(crate::manage::Stage::Browse)),
        Action::Manage(crate::manage::Click::Stage(crate::manage::Stage::Preview)),
        Action::Manage(crate::manage::Click::Stage(crate::manage::Stage::Invite)),
        Action::Manage(crate::manage::Click::Slot(1)),
        Action::Manage(crate::manage::Click::Flip(1)),
        Action::Manage(crate::manage::Click::Submit),
        Action::Manage(crate::manage::Click::Row(1)),
        Action::Manage(crate::manage::Click::Step(1, 1)),
        Action::Manage(crate::manage::Click::Select(1)),
        Action::Manage(crate::manage::Click::MemberChat),
        Action::Manage(crate::manage::Click::MemberRemove),
        Action::Manage(crate::manage::Click::MemberBan),
        Action::Manage(crate::manage::Click::MemberUnban),
        Action::Manage(crate::manage::Click::MemberRole),
        Action::Manage(crate::manage::Click::RoleOption(1)),
        Action::Manage(crate::manage::Click::MemberIgnore),
        Action::Manage(crate::manage::Click::KnockAccept),
        Action::Manage(crate::manage::Click::KnockDecline),
        Action::Manage(crate::manage::Click::KnockBan),
        Action::Manage(crate::manage::Click::Favourite),
        Action::Manage(crate::manage::Click::LowPriority),
        Action::Manage(crate::manage::Click::BrowseRow(1)),
        Action::Manage(crate::manage::Click::BrowseAddress),
        Action::Manage(crate::manage::Click::PreviewBtn(1)),
        Action::Manage(crate::manage::Click::OpenInfo),
        Action::Manage(crate::manage::Click::SettingChoice(1)),
        Action::Manage(crate::manage::Click::SettingSlot(1)),
        Action::Manage(crate::manage::Click::AddressRow(1)),
        Action::Manage(crate::manage::Click::AddressMakeMain(1)),
        Action::Manage(crate::manage::Click::AddressPublishAlt(1)),
        Action::Manage(crate::manage::Click::AddressUnpublish(1)),
        Action::Manage(crate::manage::Click::AddressDeleteLocal(1)),
        Action::Manage(crate::manage::Click::PermSet(1, 1)),
        Action::Manage(crate::manage::Click::AddToSpace),
        Action::Manage(crate::manage::Click::RemoveFromSpace),
        Action::Manage(crate::manage::Click::AddRoomToSpace),
        Action::Manage(crate::manage::Click::ChildOpen),
        Action::Manage(crate::manage::Click::ChildSuggest),
        Action::Manage(crate::manage::Click::ChildRemove),
        Action::Devices(crate::devices::Click::Row(1)),
        Action::Devices(crate::devices::Click::Rename),
        Action::Devices(crate::devices::Click::Verify),
        Action::Devices(crate::devices::Click::SignOut),
        Action::Devices(crate::devices::Click::Addresses),
        Action::Devices(crate::devices::Click::Confirm),
        Action::Devices(crate::devices::Click::Cancel),
        Action::Devices(crate::devices::Click::OpenWeb),
        Action::Devices(crate::devices::Click::RecoveryKey),
        Action::Devices(crate::devices::Click::Export),
        Action::Devices(crate::devices::Click::Import),
        Action::Devices(crate::devices::Click::SetUpRecovery),
        Action::Devices(crate::devices::Click::ResetRecoveryKey),
        Action::Devices(crate::devices::Click::CopyKey),
        Action::Devices(crate::devices::Click::SaveKey),
        Action::Devices(crate::devices::Click::KeySaved),
        Action::Devices(crate::devices::Click::Catch),
        Action::Devices(crate::devices::Click::CatchOff),
        Action::Devices(crate::devices::Click::AddDevice),
        Action::Devices(crate::devices::Click::NewCode),
        Action::Devices(crate::devices::Click::CopyAddress),
        Action::Identity(crate::identity::Click::Resolve(1)),
        Action::Identity(crate::identity::Click::Details(1)),
    ]);
    // Counted in `enum Action`.
    let kinds: HashSet<_> = all.iter().map(std::mem::discriminant).collect();
    assert_eq!(kinds.len(), 122);
    all
}

#[test]
fn the_table_says_what_the_lists_of_actions_said() {
    let all = every_action();
    for action in &all {
        let facts = action.facts();
        assert_eq!(
            facts.held == Held::Repeats,
            action.goes_on_while_held(),
            "{action:?}"
        );
        assert_eq!(
            facts.about != About::App,
            action.needs_open_chat(),
            "{action:?}"
        );
        let old = keymap::action_spec(*action)
            .map(|old| (old.action, old.name, old.default_context, old.description));
        let new = action_spec(*action)
            .map(|new| (new.action, new.name, new.default_context, new.description));
        assert_eq!(new, old, "{action:?}");
    }
    // The order is that of the help and the editor.
    let old: Vec<_> = keymap::ACTIONS.iter().map(|spec| spec.name).collect();
    let new: Vec<_> = ACTIONS.iter().map(|spec| spec.name).collect();
    assert_eq!(new, old);
    for name in old {
        let old = keymap::action_by_name(name).map(|spec| spec.action);
        assert_eq!(action_by_name(name).map(|spec| spec.action), old);
    }
}
