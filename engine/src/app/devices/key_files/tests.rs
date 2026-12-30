use crate::action::Action;
use crate::app::devices::tests::{
    connected, devices, drain, export_form, find, import_form, key, on_status, retype, scratch,
    screen, toast, type_text,
};
use crate::devices::Click;
use crate::input::{InputEvent, KeyCode};
use crate::matrix::{DevicesCmd, DevicesEvent, MatrixCmd};
use crate::modal::Setting;

#[test]
fn keys_are_exported_only_with_a_good_passphrase_to_a_new_file() {
    let dir = scratch("export");
    let (mut app, mut terminal, mut commands) = connected();
    drain(&mut commands);
    // From the palette's entry, straight to the form.
    app.perform(Action::Devices(Click::Export));
    drain(&mut commands);
    // The name offered carries the day.
    let offered = export_form(&mut app).path.as_str().to_owned();
    assert!(
        offered.contains("matrix-rat-keys-20") && offered.ends_with(".txt"),
        "{offered}"
    );
    export_form(&mut app)
        .path
        .set("~/Downloads/matrix-rat-keys-2026-11-14.txt");
    insta::assert_snapshot!("keys_export_form", screen(&mut app, &mut terminal));

    let target = dir.join("keys.txt");
    export_form(&mut app).path.set(target.to_str().unwrap());
    // No passphrase, a short one, two different ones: nothing is sent.
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Enter));
    find(&screen(&mut app, &mut terminal), "Enter a passphrase");
    assert!(drain(&mut commands).is_empty());
    export_form(&mut app).focus = 1;
    type_text(&mut app, "short");
    app.on_event(key(KeyCode::Enter));
    type_text(&mut app, "short");
    app.on_event(key(KeyCode::Enter));
    find(&screen(&mut app, &mut terminal), "too short");
    assert!(drain(&mut commands).is_empty());
    retype(&mut app, "correct horse", "correct hors");
    let text = screen(&mut app, &mut terminal);
    find(&text, "The two passphrases differ.");
    assert!(!text.contains("correct hors"));
    assert!(!format!("{:?}", app.modal).contains("correct hors"));
    assert!(drain(&mut commands).is_empty());
    // A file that is there is never overwritten.
    std::fs::write(&target, b"mine").unwrap();
    retype(&mut app, "correct horse", "correct horse");
    find(&screen(&mut app, &mut terminal), "exists already");
    assert!(drain(&mut commands).is_empty());
    assert_eq!(std::fs::read(&target).unwrap(), b"mine");
    std::fs::remove_file(&target).unwrap();
    // No file name.
    export_form(&mut app).path.set("  ");
    retype(&mut app, "correct horse", "correct horse");
    find(
        &screen(&mut app, &mut terminal),
        "Enter the name of the file",
    );
    assert!(drain(&mut commands).is_empty());

    export_form(&mut app).path.set(target.to_str().unwrap());
    retype(&mut app, "correct horse", "correct horse");
    let sent = drain(&mut commands);
    let [
        MatrixCmd::Devices(DevicesCmd::ExportKeys {
            request,
            path,
            passphrase,
        }),
    ] = sent.as_slice()
    else {
        panic!("{sent:?}");
    };
    assert_eq!((path, passphrase.as_str()), (&target, "correct horse"));
    assert!(!format!("{sent:?}").contains("correct horse"));
    assert!(!format!("{sent:?}").contains("keys.txt"));
    // The form has let go of both copies.
    let form = export_form(&mut app);
    assert!(form.passphrase.is_empty() && form.again.is_empty());
    find(&screen(&mut app, &mut terminal), "Exporting…");
    app.on_event(key(KeyCode::Enter));
    assert!(drain(&mut commands).is_empty());

    // A failure comes back into the form.
    app.on_matrix(devices(DevicesEvent::Exported {
        request: *request,
        result: Err("Could not create the file: read-only".into()),
    }));
    find(
        &screen(&mut app, &mut terminal),
        "Could not create the file: read-only",
    );
    retype(&mut app, "correct horse", "correct horse");
    let sent = drain(&mut commands);
    let [MatrixCmd::Devices(DevicesCmd::ExportKeys { request, .. })] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    app.on_matrix(devices(DevicesEvent::Exported {
        request: *request,
        result: Ok((42, target.clone())),
    }));
    assert!(on_status(&app));
    assert!(
        toast(&app).starts_with("Exported 42 keys to ") && toast(&app).contains("keys.txt"),
        "{}",
        toast(&app)
    );

    // Left while it runs: the outcome is still told.
    app.on_event(key(KeyCode::Char('e')));
    export_form(&mut app).path.set(target.to_str().unwrap());
    retype(&mut app, "correct horse", "correct horse");
    let request = match drain(&mut commands).as_slice() {
        [MatrixCmd::Devices(DevicesCmd::ExportKeys { request, .. })] => *request,
        other => panic!("{other:?}"),
    };
    app.on_event(key(KeyCode::Esc));
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    app.on_matrix(devices(DevicesEvent::Exported {
        request,
        result: Err("This device has no message keys to export yet".into()),
    }));
    assert_eq!(
        toast(&app),
        "Key export failed: This device has no message keys to export yet"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn keys_are_imported_from_a_typed_or_dropped_file() {
    let dir = scratch("import");
    let file = dir.join("element-keys.txt");
    std::fs::write(&file, b"-----BEGIN MEGOLM SESSION DATA-----").unwrap();
    let (mut app, mut terminal, mut commands) = connected();
    drain(&mut commands);
    app.perform(Action::Setting(Setting::KeyBackup));
    app.on_event(key(KeyCode::Char('i')));
    drain(&mut commands);
    insta::assert_snapshot!("keys_import_form", screen(&mut app, &mut terminal));
    // Nothing typed; a file that is not there; no passphrase.
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Enter));
    find(
        &screen(&mut app, &mut terminal),
        "Enter the key file to read",
    );
    import_form(&mut app)
        .path
        .set(dir.join("nothing.txt").to_str().unwrap());
    import_form(&mut app).focus = 1;
    app.on_event(key(KeyCode::Enter));
    find(&screen(&mut app, &mut terminal), "There is no such file.");
    // Dropped on the window: the path arrives as a paste.
    app.on_event(InputEvent::Paste(format!("'{}'\n", file.display())));
    assert!(
        import_form(&mut app)
            .path
            .as_str()
            .ends_with("element-keys.txt")
    );
    assert_eq!(import_form(&mut app).focus, 1);
    app.on_event(key(KeyCode::Enter));
    find(&screen(&mut app, &mut terminal), "Enter the passphrase");
    assert!(drain(&mut commands).is_empty());
    // A paste that is no file is text for the field it lands in.
    app.on_event(InputEvent::Paste("open sesame".into()));
    let text = screen(&mut app, &mut terminal);
    assert!(!text.contains("open sesame"));
    app.on_event(key(KeyCode::Enter));
    let sent = drain(&mut commands);
    let [
        MatrixCmd::Devices(DevicesCmd::ImportKeys {
            request,
            path,
            passphrase,
        }),
    ] = sent.as_slice()
    else {
        panic!("{sent:?}");
    };
    assert_eq!((path, passphrase.as_str()), (&file, "open sesame"));
    assert!(import_form(&mut app).passphrase.is_empty());
    find(&screen(&mut app, &mut terminal), "Importing…");

    app.on_matrix(devices(DevicesEvent::Imported {
        request: *request,
        result: Err("Wrong passphrase (or the file is damaged). Nothing was imported.".into()),
    }));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Wrong passphrase");
    assert_eq!(import_form(&mut app).focus, 1);
    type_text(&mut app, "open sesame!");
    app.on_event(key(KeyCode::Enter));
    let request = match drain(&mut commands).as_slice() {
        [MatrixCmd::Devices(DevicesCmd::ImportKeys { request, .. })] => *request,
        other => panic!("{other:?}"),
    };
    // An answer to an earlier request is not this one's.
    app.on_matrix(devices(DevicesEvent::Imported {
        request: request - 1,
        result: Ok((0, 0)),
    }));
    assert_eq!(toast(&app), "That file holds no keys");
    assert!(import_form(&mut app).request.is_some());
    app.on_matrix(devices(DevicesEvent::Imported {
        request,
        result: Ok((3, 10)),
    }));
    assert!(on_status(&app));
    assert!(
        toast(&app).starts_with("Imported 3 of 10 keys."),
        "{}",
        toast(&app)
    );
    app.on_matrix(devices(DevicesEvent::Imported {
        request,
        result: Ok((0, 10)),
    }));
    assert!(toast(&app).starts_with("Nothing new"), "{}", toast(&app));
    std::fs::remove_dir_all(dir).unwrap();
}
