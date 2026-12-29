use crate::images::store::ImageStore;
use crate::images::testing::{decoded, kitty, remote_image};
use crate::images::{EMOTE_CELLS, Graphics};

#[test]
fn kitty_pictures_are_deleted_from_the_terminal_when_dropped() {
    let mut store = ImageStore::new(kitty());
    let image = remote_image("mxc://x/a", Some((100, 100)));
    store.begin_frame();
    store.request(&image);
    store.on_loaded(&image.key, false, Ok(decoded(100, 100)));
    assert!(store.cleanup_sequence(false).is_empty());

    let first = store.inline(&image.key, (10, 5), false).unwrap().kitty_id;
    assert!(first.is_some());
    // Another size: the old encoding is of no use any more.
    let second = store.inline(&image.key, (8, 4), false).unwrap().kitty_id;
    assert_ne!(first, second);
    let sequence = store.cleanup_sequence(false);
    assert_eq!(
        sequence,
        format!("\x1b_Ga=d,d=I,i={},q=2\x1b\\", first.unwrap())
    );
    // Quitting deletes the rest.
    let sequence = store.cleanup_sequence(true);
    assert!(sequence.contains(&format!("i={},", second.unwrap())));
    assert!(store.cleanup_sequence(true).is_empty());

    // Half blocks leave nothing in the terminal.
    let mut plain = ImageStore::new(Graphics::halfblocks());
    plain.begin_frame();
    plain.request(&image);
    plain.on_loaded(&image.key, false, Ok(decoded(100, 100)));
    plain.inline(&image.key, (10, 5), false).unwrap();
    assert!(plain.cleanup_sequence(true).is_empty());
}

#[test]
fn a_transmission_that_was_painted_over_is_made_again() {
    let mut store = ImageStore::new(kitty());
    let image = remote_image("mxc://x/a", Some((100, 100)));
    store.begin_frame();
    store.request(&image);
    store.on_loaded(&image.key, false, Ok(decoded(100, 100)));

    // While something may cover it, nothing new is transmitted.
    assert!(store.inline(&image.key, (10, 5), true).is_none());

    let encoded = store.inline(&image.key, (10, 5), false).unwrap();
    assert!(!encoded.shown);
    let id = encoded.kitty_id;
    store.sent_inline(&image.key, 3, 4);
    // The cell was overwritten: the encoding is thrown away and redone.
    store.verify(|_, _| false);
    let encoded = store.inline(&image.key, (10, 5), false).unwrap();
    assert_ne!(encoded.kitty_id, id);
    store.sent_inline(&image.key, 3, 4);
    store.verify(|x, y| (x, y) == (3, 4));
    // Now it is with the terminal, and a popup on top is no problem any more.
    let encoded = store.inline(&image.key, (10, 5), true).unwrap();
    assert!(encoded.shown);
}

#[test]
fn a_custom_emoji_whose_data_is_painted_over_goes_with_another_copy_in_the_next_frame() {
    let mut store = ImageStore::new(kitty());
    let url = "mxc://example.org/blob";
    store.begin_frame();
    store.request_emote(url);
    store.on_emote(url, Ok(decoded(64, 64)));

    // The copy at (2, 3) carries the data, and something drawn later in the frame
    // goes over it: the picture is freed, and the frame is to be drawn again.
    assert!(!store.emote_painted_over(2, 3));
    assert!(store.emote(url, EMOTE_CELLS, false).is_some());
    store.sent_emote(url, EMOTE_CELLS, 2, 3);
    store.verify(|_, _| false);
    assert!(store.take_redraw());
    assert!(!store.take_redraw());
    assert_eq!(store.cleanup_sequence(false).matches("a=d,d=I").count(), 1);

    // Then that cell is passed over, and the copy at (10, 5) carries it.
    store.begin_frame();
    assert!(store.emote_painted_over(2, 3));
    assert!(store.emote(url, EMOTE_CELLS, true).is_none());
    assert!(!store.emote(url, EMOTE_CELLS, false).unwrap().shown);
    store.sent_emote(url, EMOTE_CELLS, 10, 5);
    store.verify(|x, y| (x, y) == (10, 5));
    assert!(!store.take_redraw());
    assert!(!store.emote_painted_over(2, 3));

    // From then on every copy refers to it, wherever it is: nothing is sent or
    // freed again, and no frame asks for another.
    for _ in 0..3 {
        store.begin_frame();
        assert!(store.emote(url, EMOTE_CELLS, false).unwrap().shown);
        store.verify(|_, _| false);
        assert!(!store.take_redraw());
        assert!(store.cleanup_sequence(false).is_empty());
    }
}
