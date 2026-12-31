//! The demo's space. There is no server to ask: its info is made up from the demo's room list, and
//! a change is made there.

use crate::app::App;
use crate::app::rooms::NO_ACCOUNT;
use crate::matrix::{
    MemberRole, RoomDetails, RoomHistory, RoomJoinRule, RoomMember, SpaceChild, SpaceDetails,
    SpaceEdit, SpaceSummary,
};
use crate::modal::Modal;

/// The demo's space, and the one room in it that the demo is not in.
const DEMO_SPACE: &str = "!ratclub:example.org";
const DEMO_OUTSIDE: (&str, &str) = ("!burrow:example.org", "burrow");

impl App {
    /// A space for the demo to show: three of its rooms, and one it is not in.
    pub fn add_demo_space(&mut self) {
        let children: Vec<String> = ["rust", "matrix-rat", "nixos", DEMO_OUTSIDE.0]
            .into_iter()
            .map(str::to_owned)
            .collect();
        self.spaces = vec![SpaceSummary {
            id: DEMO_SPACE.to_owned(),
            name: "Rat club".to_owned(),
            level: 0,
            rooms: children.clone(),
            children,
            can_edit: true,
        }];
        self.manage.demo_suggested = vec![(DEMO_SPACE.to_owned(), "matrix-rat".to_owned())];
        let at = self.space_at;
        self.set_space(at);
    }

    /// The demo has no server to ask: its space is what the room list says, with
    /// everyone who wrote in its rooms as members.
    pub(super) fn demo_space_details(&self, space_id: &str, name: &str) -> RoomDetails {
        let children = self
            .listed_space(space_id)
            .map(|space| space.children.clone())
            .unwrap_or_default();
        let member = |name: &str, own: bool, admin: bool| RoomMember {
            user_id: format!("@{name}:example.org"),
            name: name.to_owned(),
            role: if admin {
                MemberRole::Admin
            } else {
                MemberRole::User
            },
            power_level: if admin { 100 } else { 0 },
            own,
            ..RoomMember::default()
        };
        let children: Vec<SpaceChild> = children
            .iter()
            .map(|id| {
                let name = self.name_of(id).unwrap_or_else(|| {
                    let told = if id == DEMO_OUTSIDE.0 {
                        DEMO_OUTSIDE.1
                    } else {
                        ""
                    };
                    told.to_owned()
                });
                let mut child = SpaceChild {
                    room_id: id.clone(),
                    name,
                    space: self.listed_space(id).is_some(),
                    suggested: self
                        .manage
                        .demo_suggested
                        .iter()
                        .any(|(space, child)| space == space_id && child == id),
                    via: vec!["example.org".to_owned()],
                    ..SpaceChild::default()
                };
                child.joined = self.child_joined(&child);
                child
            })
            .collect();
        RoomDetails {
            name: name.to_owned(),
            topic: "Demo data. Log in to see your own spaces.".to_owned(),
            alias: Some("#rat-club:example.org".to_owned()),
            joined: 3,
            join_rule: Some(RoomJoinRule::Invite),
            history_visibility: Some(RoomHistory::Shared),
            members: vec![
                member(crate::model::OWN_NAME, true, true),
                member("alice", false, false),
                member("bob", false, false),
            ],
            space: Some(SpaceDetails {
                children,
                more: false,
                can_edit: true,
                names_error: None,
            }),
            ..RoomDetails::default()
        }
    }

    /// The demo changes its own space, so that the feature can be tried out.
    pub(super) fn demo_edit_space(
        &mut self,
        space_id: &str,
        child_id: &str,
        edit: SpaceEdit,
    ) -> Result<String, String> {
        let done = self.space_edit_text(space_id, child_id, edit);
        let Some(space) = self.spaces.iter_mut().find(|space| space.id == space_id) else {
            return Err(NO_ACCOUNT.to_owned());
        };
        match edit {
            SpaceEdit::Add => {
                if !space.children.iter().any(|child| child == child_id) {
                    space.children.push(child_id.to_owned());
                    space.rooms.push(child_id.to_owned());
                }
            }
            SpaceEdit::Remove => {
                space.children.retain(|child| child != child_id);
                space.rooms.retain(|room| room != child_id);
                self.manage
                    .demo_suggested
                    .retain(|(space, child)| space != space_id || child != child_id);
            }
            SpaceEdit::Suggest(on) => {
                self.manage
                    .demo_suggested
                    .retain(|(space, child)| space != space_id || child != child_id);
                if on {
                    self.manage
                        .demo_suggested
                        .push((space_id.to_owned(), child_id.to_owned()));
                }
            }
        }
        // The room list narrowed to that space, and an open info, show it at once.
        let at = self.space_at;
        self.set_space(at);
        let shown = match &self.modal {
            Some(Modal::RoomInfo(info)) if info.room_id == space_id => Some(info.name.clone()),
            _ => None,
        };
        if let Some(name) = shown {
            let details = self.demo_space_details(space_id, &name);
            if let Some(Modal::RoomInfo(info)) = &mut self.modal {
                info.set_details(details);
            }
        }
        self.follow_spaces(true);
        Ok(done)
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::action::Action;
    use crate::app::spaces::tests::{info, key, screen, select, type_text};
    use crate::input::KeyCode;
    use crate::manage::{Click, InfoRow, Stage};

    #[test]
    fn the_demo_has_a_space_to_look_at_and_change() {
        let mut app = App::demo();
        app.add_demo_space();
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        app.select_space(Some(0));
        app.perform(Action::SpaceInfo);
        let names: Vec<(String, bool, bool)> = info(&app)
            .children()
            .iter()
            .map(|child| (child.name.clone(), child.joined, child.suggested))
            .collect();
        assert_eq!(
            names,
            [
                ("rust".to_owned(), true, false),
                ("matrix-rat".to_owned(), true, true),
                ("nixos".to_owned(), true, false),
                ("burrow".to_owned(), false, false),
            ]
        );
        select(&mut app, InfoRow::AddChild);
        insta::assert_snapshot!("space_info_demo", screen(&mut app, &mut terminal));

        // Taken out, on the second Del: the list narrowed to the space follows.
        select(&mut app, InfoRow::Child(2));
        app.on_event(key(KeyCode::Delete));
        app.is_seen();
        app.on_event(key(KeyCode::Delete));
        assert_eq!(
            info(&app).notice.as_deref(),
            Some("Took nixos out of Rat club")
        );
        assert_eq!(info(&app).children().len(), 3);
        assert!(!app.spaces[0].children.contains(&"nixos".to_owned()));
        // Suggested, and put in again by the picker.
        select(&mut app, InfoRow::Child(0));
        app.on_event(key(KeyCode::Char(' ')));
        assert!(info(&app).children()[0].suggested);
        select(&mut app, InfoRow::AddChild);
        app.on_event(key(KeyCode::Enter));
        insta::assert_snapshot!("space_room_picker", screen(&mut app, &mut terminal));
        type_text(&mut app, "nixos");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(info(&app).children().len(), 4);
        assert_eq!(
            info(&app).notice.as_deref(),
            Some("Added nixos to Rat club")
        );
        // What would need a server still says so.
        app.on_event(key(KeyCode::Esc));
        app.perform(Action::Manage(Click::Stage(Stage::CreateSpace)));
        type_text(&mut app, "New");
        app.perform(Action::Manage(Click::Submit));
        match &app.modal {
            Some(Modal::New(popup)) => assert_eq!(popup.error.as_deref(), Some(NO_ACCOUNT)),
            other => panic!("the new popup is not open: {other:?}"),
        }
    }
}
