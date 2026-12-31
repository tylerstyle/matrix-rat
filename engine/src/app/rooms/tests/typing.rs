//! Text typed and pasted into the fields of these windows: moved in and clicked into, no longer
//! than a server takes, and made safe before it is drawn or sent.

use super::*;

#[test]
fn text_from_the_network_cannot_reach_the_terminal_raw() {
    // The worker makes names and topics safe; errors pass through the same
    // helpers. What is typed is validated before it is sent anywhere.
    let (mut app, mut terminal, mut commands) = connected();
    app.perform(Action::Manage(Click::Stage(Stage::Browse)));
    all_commands(&mut commands);
    app.on_event(InputEvent::Paste("#room:example.org\u{1b}[2J".into()));
    app.on_event(key(KeyCode::Enter));
    for command in all_commands(&mut commands) {
        match command {
            MatrixCmd::SearchDirectory { query, .. } => assert!(!query.contains('\u{1b}')),
            MatrixCmd::CancelDirectorySearch => {}
            other => panic!("{other:?}"),
        }
    }
    let text = screen(&mut app, &mut terminal);
    assert!(!text.contains('\u{1b}'));
}

#[test]
fn the_inline_name_edits_stop_at_what_a_server_takes_and_the_topic_does_not() {
    let (mut app, _terminal, mut commands) = connected();
    with_info(&mut app, &mut commands);
    for row in [InfoRow::Name, InfoRow::Topic] {
        info_mut(&mut app).select(row);
        assert_eq!(info(&app).current(), Some(row));
        app.on_event(key(KeyCode::Enter));
        app.on_event(InputEvent::Paste("y".repeat(FIELD_MAX + 10)));
        let typed = info(&app).on_top.field().unwrap().1.len();
        assert_eq!(
            typed,
            if row == InfoRow::Name {
                NAME_MAX
            } else {
                FIELD_MAX
            }
        );
        app.on_event(key(KeyCode::Esc));
        assert!(info(&app).on_top.field().is_none());
    }
}

#[test]
fn typed_and_pasted_text_is_made_safe_on_the_way_in() {
    let nasty = "a\u{1b}[31mb\u{7}\u{202e}c\u{9b}d\te";
    let clean = "a[31mbcd    e";
    let (mut app, mut terminal, mut commands) = connected();
    // Every one-line input of the forms, by paste and by key.
    for stage in [Stage::Browse, Stage::Direct, Stage::Create] {
        app.perform(Action::Manage(Click::Stage(stage)));
        app.on_event(InputEvent::Paste(format!("{nasty}\nsecond line")));
        for c in nasty.chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        let popup = new_popup(&app);
        let field = match stage {
            Stage::Browse => &popup.dir_query,
            Stage::Direct => &popup.user,
            _ => &popup.name,
        };
        assert_eq!(*field, format!("{clean}{clean}"), "{stage:?}");
        // Before Enter, as it is typed: nothing raw reaches the screen.
        let text = screen(&mut app, &mut terminal);
        assert!(
            !text.contains(['\u{1b}', '\u{7}', '\u{202e}', '\u{9b}']),
            "{stage:?}"
        );
        app.on_event(key(KeyCode::Esc));
    }
    // What is sent as a name and topic is text as well.
    app.perform(Action::Manage(Click::Stage(Stage::Create)));
    {
        let Some(Modal::New(popup)) = &mut app.modal else {
            panic!()
        };
        // However it got into the form.
        popup.name.set(" Rat\u{1b}[2J plans\u{202e} ");
        popup.topic.set("what\u{7} next");
        popup.focus = NewPopup::BUTTON;
    }
    app.on_event(key(KeyCode::Enter));
    match sent(&mut commands).as_slice() {
        [ManageCmd::Create { name, topic, .. }] => {
            assert_eq!(name, "Rat[2J plans");
            assert_eq!(topic.as_deref(), Some("what next"));
        }
        other => panic!("{other:?}"),
    }
    app.on_event(key(KeyCode::Esc));

    // The room info: the member filter and the name while it is edited.
    with_info(&mut app, &mut commands);
    app.on_event(InputEvent::Paste(nasty.into()));
    assert_eq!(info(&app).filter, clean);
    app.on_event(ctrl('u'));
    info_mut(&mut app).select(InfoRow::Name);
    assert_eq!(info(&app).current(), Some(InfoRow::Name));
    app.on_event(key(KeyCode::Enter));
    app.on_event(InputEvent::Paste(nasty.into()));
    for c in nasty.chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
    assert_eq!(
        info(&app).on_top.field().unwrap().1.as_str(),
        format!("Rats{clean}{clean}")
    );
    let text = screen(&mut app, &mut terminal);
    assert!(!text.contains(['\u{1b}', '\u{7}', '\u{202e}', '\u{9b}']));
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        sent(&mut commands).as_slice(),
        [ManageCmd::SetName { name, .. }] if *name == format!("Rats{clean}{clean}")
    ));
    // No input grows without bound.
    app.on_event(key(KeyCode::Esc));
    app.on_event(key(KeyCode::Esc));
    app.perform(Action::Manage(Click::Stage(Stage::Browse)));
    for _ in 0..40 {
        app.on_event(InputEvent::Paste("x".repeat(100)));
    }
    assert_eq!(new_popup(&app).dir_query.len(), FIELD_MAX);
}

#[test]
fn manage_forms_and_room_info_edit_mid_text_and_click_to_place() {
    let (mut app, mut terminal, mut commands) = connected();
    let ctrl_key = |code: KeyCode| InputEvent::Key(KeyEvent::new(code, KeyModifiers::CONTROL));
    let alt = |c: char| InputEvent::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT));

    // 1. NewPopup (Stage::Create): mid-text edit and click-to-place incl. #alias offset.
    app.on_event(ctrl('n'));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Enter)); // Create stage
    assert_eq!(new_popup(&app).stage, Stage::Create);
    type_text(&mut app, "rats👍🏽 club");
    app.on_event(ctrl_key(KeyCode::Left)); // before "club"
    app.on_event(key(KeyCode::Left)); // before ' ' -> after 👍🏽
    app.on_event(key(KeyCode::Backspace)); // removes whole 👍🏽, keeping the space
    app.on_event(alt('f')); // after "club"
    app.on_event(ctrl('w')); // removes "club"
    app.on_event(alt('b'));
    app.on_event(ctrl('k'));
    assert_eq!(new_popup(&app).name, "");
    app.on_event(ctrl('u'));
    type_text(&mut app, "rats 👍🏽 club");
    app.on_event(ctrl_key(KeyCode::Left)); // before "club"
    app.on_event(key(KeyCode::Left)); // before ' '
    app.on_event(key(KeyCode::Backspace)); // removes whole 👍🏽 -> "rats  club"
    assert_eq!(new_popup(&app).name, "rats  club");
    app.on_event(ctrl('k')); // removes " club" after cursor
    assert_eq!(new_popup(&app).name, "rats ");

    // Switch to public and edit alias; click on 'b' after "#alpha-".
    app.on_event(key(KeyCode::Tab)); // Topic
    app.on_event(key(KeyCode::Tab)); // Access
    app.on_event(key(KeyCode::Char(' '))); // public = true
    app.on_event(key(KeyCode::Tab)); // Address / alias
    type_text(&mut app, "alpha-beta");
    let text = screen(&mut app, &mut terminal);
    let (col, row) = find(&text, "#alpha-beta");
    app.on_event(click(col + 1 + 6, row)); // right at 'b' (skip '#' + "alpha-")
    app.on_event(key(KeyCode::Delete));
    assert_eq!(new_popup(&app).alias, "alpha-eta");
    app.on_event(key(KeyCode::End));
    app.on_event(ctrl('w')); // removes "eta" from the right end
    assert_eq!(new_popup(&app).alias, "alpha-");
    app.on_event(key(KeyCode::Esc));
    app.on_event(key(KeyCode::Esc));

    // 2. InfoPopup editing + filter collision policy + click-to-place.
    with_info(&mut app, &mut commands);
    // Move to Rename row and enter inline editing.
    let rename_pos = info(&app)
        .rows()
        .iter()
        .position(|r| *r == InfoRow::Name)
        .unwrap();
    for _ in 0..rename_pos {
        app.on_event(key(KeyCode::Down));
    }
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        info(&app).on_top.field(),
        Some((InfoRow::Name, _))
    ));
    app.on_event(ctrl('u'));
    type_text(&mut app, "Big Rats");
    app.on_event(ctrl('a'));
    app.on_event(key(KeyCode::Char('*')));
    let text = screen(&mut app, &mut terminal);
    let (col, row) = find(&text, "*Big Rats");
    app.on_event(click(col + 4, row)); // after "Big" in "*Big Rats" -> before ' '
    app.on_event(key(KeyCode::Delete));
    assert_eq!(
        info(&app).on_top.field().map(|(_, t)| t.as_str()),
        Some("*BigRats")
    );
    app.on_event(key(KeyCode::Esc)); // close inline edit

    // Collision policy for InfoPopup.filter:
    // (a) On Notify row: plain Left/Right change Notify level; Ctrl-Left/Ctrl-E edit filter.
    type_text(&mut app, "qq");
    let notify_pos = info(&app)
        .rows()
        .iter()
        .position(|r| *r == InfoRow::Notify)
        .unwrap();
    app.on_event(key(KeyCode::Home));
    for _ in 0..notify_pos {
        app.on_event(key(KeyCode::Down));
    }
    assert_eq!(info(&app).current(), Some(InfoRow::Notify));
    let _ = sent(&mut commands);
    app.on_event(key(KeyCode::Right));
    assert!(!sent(&mut commands).is_empty());
    answer(
        &mut app,
        ManageEvent::Done {
            room_id: ROOM.into(),
            change: Change::Notify,
            result: Ok(()),
        },
    );
    assert_eq!(info(&app).filter, "qq");
    assert_eq!(info(&app).filter.cursor(), 2);
    app.on_event(ctrl_key(KeyCode::Left));
    assert_eq!(info(&app).filter.cursor(), 0);
    app.on_event(ctrl('e'));
    app.on_event(key(KeyCode::Char('z')));
    assert_eq!(info(&app).filter, "qqz");

    // (b) On Favourite row (index 0): Home/End step rows, while Delete/Left/Right edit filter.
    app.on_event(key(KeyCode::End));
    let last_idx = info(&app).rows().len() - 1;
    assert_eq!(info(&app).selected, last_idx);
    app.on_event(key(KeyCode::Home));
    assert_eq!(info(&app).selected, 0);
    app.on_event(key(KeyCode::Left)); // "qq|z"
    app.on_event(key(KeyCode::Delete)); // "qq"
    assert_eq!(info(&app).filter, "qq");

    // (c) Click rendered filter text (HitId::Input(InfoFilter)) places filter cursor.
    let text = screen(&mut app, &mut terminal);
    let (col, row) = find(&text, "qq");
    app.on_event(click(col + 1, row)); // q|q
    app.on_event(key(KeyCode::Char('Y')));
    assert_eq!(info(&app).filter, "qYq");

    // (d) On Member(_) row: Delete confirms member removal instead of editing filter.
    app.on_event(ctrl('u'));
    type_text(&mut app, "bo"); // matches member bob
    app.on_event(key(KeyCode::End)); // lands on bob (last visible row)
    assert!(matches!(info(&app).current(), Some(InfoRow::Member(_))));
    app.on_event(key(KeyCode::Delete));
    assert!(app.window_asks().is_some());
    assert_eq!(info(&app).filter, "bo");
}
