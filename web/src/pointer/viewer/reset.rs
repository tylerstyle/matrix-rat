//! When the zoom of the picture viewer begins anew: when the viewer is closed, and when it goes to
//! another picture, at once and not only when that has loaded. It stays while a window lies over
//! the viewer. The shell asks [`sync_viewer_zoom`] each time it draws.

/// Updates `last_id` for the picture viewer and returns `true` when [`ViewerZoom`](super::ViewerZoom) should
/// reset (when the viewer closed or switched to a different picture ID).
///
/// When `viewer_open` is `true` and `active_id` is `None` (for example, Command Palette
/// or Help opened over the viewer and temporarily hid its placement), keeps `*last_id`
/// unchanged and returns `false` so zoom and pan survive the popup.
pub fn sync_viewer_zoom_id(
    last_id: &mut Option<u64>,
    viewer_open: bool,
    active_id: Option<u64>,
) -> bool {
    if !viewer_open {
        *last_id = None;
        return true;
    }
    if let Some(id) = active_id {
        let switched = last_id.is_some_and(|prev| prev != id);
        *last_id = Some(id);
        return switched;
    }
    false
}

/// Updates `last_gen` for the picture viewer and returns `true` when [`ViewerZoom`](super::ViewerZoom) should
/// reset (when the viewer closed or switched to a different viewer entry generation, even
/// while the next entry is still loading). Preserves zoom while covered by Palette or Help
/// because `viewer_gen` stays `Some(same_gen)`.
pub fn sync_viewer_zoom_generation(
    last_gen: &mut Option<u64>,
    viewer_open: bool,
    viewer_gen: Option<u64>,
) -> bool {
    if !viewer_open {
        *last_gen = None;
        return true;
    }
    if let Some(gen_id) = viewer_gen {
        let switched = last_gen.is_some_and(|prev| prev != gen_id);
        *last_gen = Some(gen_id);
        return switched;
    }
    false
}

/// Updates the viewer's last entry generation and picture and returns `true` when
/// [`ViewerZoom`](super::ViewerZoom) should reset: the viewer closed, stepped to another entry (at once, while
/// its picture still loads), or showed another picture within one entry. The first picture
/// of an entry stepped to is no further switch: the step reset the zoom already, and a
/// swipe begun while that picture loaded (a quick swipe back) must not be cut off by it.
pub fn sync_viewer_zoom(
    last_gen: &mut Option<u64>,
    last_id: &mut Option<u64>,
    viewer_open: bool,
    viewer_gen: Option<u64>,
    active_id: Option<u64>,
) -> bool {
    let stepped = sync_viewer_zoom_generation(last_gen, viewer_open, viewer_gen);
    if stepped {
        *last_id = None;
    }
    let switched = sync_viewer_zoom_id(last_id, viewer_open, active_id);
    stepped || switched
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pointer::{ViewerBox, ViewerSwipe, ViewerZoom};

    #[test]
    fn sync_viewer_zoom_id_preserves_zoom_across_popups_and_resets_on_switch_or_close() {
        let mut last_id = None;

        // Opening picture 10 does not reset and records ID 10.
        assert!(!sync_viewer_zoom_id(&mut last_id, true, Some(10)));
        assert_eq!(last_id, Some(10));

        // Opening Command Palette or Help over the viewer hides its placement (None)
        // while viewer_open stays true: last_id is preserved and zoom does NOT reset.
        assert!(!sync_viewer_zoom_id(&mut last_id, true, None));
        assert_eq!(last_id, Some(10));

        // Closing the popup reveals picture 10 again: still no reset.
        assert!(!sync_viewer_zoom_id(&mut last_id, true, Some(10)));
        assert_eq!(last_id, Some(10));

        // Switching to a different picture resets zoom and updates last_id.
        assert!(sync_viewer_zoom_id(&mut last_id, true, Some(20)));
        assert_eq!(last_id, Some(20));

        // Closing the viewer clears last_id and resets zoom.
        assert!(sync_viewer_zoom_id(&mut last_id, false, None));
        assert_eq!(last_id, None);
    }

    #[test]
    fn sync_viewer_zoom_generation_resets_immediately_on_step_and_preserves_over_popups() {
        let mut last_gen = None;
        assert!(!sync_viewer_zoom_generation(&mut last_gen, true, Some(1)));
        assert_eq!(last_gen, Some(1));
        // Covered by Palette or Help -> same generation -> zoom preserved.
        assert!(!sync_viewer_zoom_generation(&mut last_gen, true, Some(1)));
        // Stepped to another picture (even before its bitmap finishes loading) -> immediate reset!
        assert!(sync_viewer_zoom_generation(&mut last_gen, true, Some(2)));
        assert_eq!(last_gen, Some(2));
        // Closed -> resets and clears last_gen.
        assert!(sync_viewer_zoom_generation(&mut last_gen, false, None));
        assert_eq!(last_gen, None);
    }

    #[test]
    fn the_picture_of_an_entry_stepped_to_resets_nothing_more_when_it_comes() {
        let mut last = (None, None);
        let mut sync = |open, viewer_gen, active_id| {
            sync_viewer_zoom(&mut last.0, &mut last.1, open, viewer_gen, active_id)
        };
        assert!(!sync(true, Some(1), Some(10)));
        // Stepped: reset at once, while the next picture loads.
        assert!(sync(true, Some(2), None));
        // Its picture comes: no second reset.
        assert!(!sync(true, Some(2), Some(20)));
        // Covered by Palette or Help, then shown again: nothing.
        assert!(!sync(true, Some(2), None));
        assert!(!sync(true, Some(2), Some(20)));
        // Another picture within the same entry still resets.
        assert!(sync(true, Some(2), Some(21)));
        // Stepped to an entry whose picture is there in the same frame: one reset.
        assert!(sync(true, Some(3), Some(30)));
        assert!(!sync(true, Some(3), Some(30)));
        // Closed.
        assert!(sync(false, None, None));
        assert_eq!(last, (None, None));
    }

    #[test]
    fn a_swipe_back_begun_while_the_picture_stepped_to_loads_still_steps() {
        // What the shell does each frame: reset the zoom when told to.
        fn frame(
            vz: &mut ViewerZoom,
            last: &mut (Option<u64>, Option<u64>),
            viewer_gen: u64,
            active_id: Option<u64>,
        ) {
            if sync_viewer_zoom(&mut last.0, &mut last.1, true, Some(viewer_gen), active_id) {
                vz.reset();
            }
        }
        let mut vz = ViewerZoom::default();
        let rect = ViewerBox::from_rect(0.0, 20.0, 400.0, 600.0);
        let mut last = (None, None);
        // The newer picture is shown; a swipe right steps to the older one.
        frame(&mut vz, &mut last, 1, Some(10));
        vz.down(1, 100.0, 300.0, rect);
        vz.move_to(1, 190.0, 300.0, rect);
        assert_eq!(vz.up(1, 190.0, 300.0).swipe, Some(ViewerSwipe::Older));
        frame(&mut vz, &mut last, 2, None);
        // Its caption is there, its picture not yet: a swipe left begins.
        vz.down(2, 280.0, 300.0, rect);
        vz.move_to(2, 240.0, 300.0, rect);
        // The older picture comes while the finger is down.
        frame(&mut vz, &mut last, 2, Some(20));
        vz.move_to(2, 200.0, 300.0, rect);
        assert_eq!(
            vz.up(2, 180.0, 300.0).swipe,
            Some(ViewerSwipe::Newer),
            "the swipe back was cut off"
        );
    }
}
