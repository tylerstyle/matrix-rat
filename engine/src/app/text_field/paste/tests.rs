use crate::action::Pane;
use crate::app::text_field::tests::demo;

#[test]
fn paste_target_debug_omits_room_id() {
    let (mut app, _commands) = demo();
    app.set_platform(crate::platform::Platform::Browser);
    app.set_key_bar(true);
    let secret_room = "!secret_room_id_999:example.org";
    app.rooms[0].id = secret_room.to_owned();
    app.focus = Pane::Composer;
    let target = app.current_paste_target().expect("composer paste target");
    let dbg = format!("{target:?}");
    assert!(
        !dbg.contains(secret_room),
        "PasteTarget Debug must never contain room_id: {dbg}"
    );
    assert!(dbg.contains("has_room: true"), "{dbg}");
}
