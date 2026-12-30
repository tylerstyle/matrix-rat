use super::{FieldMode, FieldPresentation, PointerModality, overlay_field_scale};

#[test]
fn field_mode_parses_setting_and_respects_coarse_pointer() {
    assert_eq!(FieldMode::parse(None), FieldMode::Auto);
    assert_eq!(FieldMode::parse(Some("")), FieldMode::Auto);
    assert_eq!(FieldMode::parse(Some("auto")), FieldMode::Auto);
    assert_eq!(FieldMode::parse(Some(" ALWAYS ")), FieldMode::Always);
    assert_eq!(FieldMode::parse(Some("never")), FieldMode::Never);
    assert_eq!(FieldMode::parse(Some("bogus")), FieldMode::Auto);

    assert_eq!(
        FieldMode::Auto.presentation(false, false),
        FieldPresentation::Desktop
    );
    assert_eq!(
        FieldMode::Auto.presentation(false, true),
        FieldPresentation::Desktop
    );
    assert_eq!(
        FieldMode::Auto.presentation(true, true),
        FieldPresentation::Overlay
    );
    assert_eq!(
        FieldMode::Auto.presentation(true, false),
        FieldPresentation::Bar
    );
    assert_eq!(
        FieldMode::Always.presentation(false, false),
        FieldPresentation::Bar
    );
    assert_eq!(
        FieldMode::Always.presentation(true, true),
        FieldPresentation::Bar
    );
    assert_eq!(
        FieldMode::Never.presentation(false, false),
        FieldPresentation::Hidden
    );
    assert_eq!(
        FieldMode::Never.presentation(true, false),
        FieldPresentation::Hidden
    );
    assert_eq!(
        FieldMode::Never.presentation(true, true),
        FieldPresentation::Hidden
    );
    assert!(!FieldPresentation::Hidden.is_active());
    assert!(FieldPresentation::Overlay.is_active());
    assert!(FieldPresentation::Bar.is_active());
    assert!(FieldPresentation::Desktop.is_active());
    assert!(!FieldPresentation::Desktop.takes_layout_height());
    assert!(!FieldPresentation::Overlay.takes_layout_height());
    assert!(FieldPresentation::Bar.takes_layout_height());
}

#[test]
fn overlay_field_scale_keeps_minimum_16px_and_exact_scale() {
    for (px, exp_font, exp_scale, exp_inv) in [
        (10u8, 16u8, 10.0 / 16.0, 16.0 / 10.0),
        (15, 16, 0.9375, 16.0 / 15.0),
        (16, 16, 1.0, 1.0),
        (23, 23, 1.0, 1.0),
        (24, 24, 1.0, 1.0),
    ] {
        let (font, scale, inv) = overlay_field_scale(px);
        assert_eq!(font, exp_font, "px={px}");
        assert!((scale - exp_scale).abs() < 1e-12, "px={px} scale={scale}");
        assert!((inv - exp_inv).abs() < 1e-12, "px={px} inv={inv}");
        assert!((scale * inv - 1.0).abs() < 1e-12, "px={px}");
    }
    assert_eq!(overlay_field_scale(6), overlay_field_scale(10));
}

#[test]
fn hybrid_pointer_modality_drives_auto_field_presentation() {
    // Auto follows last_pointer_is_touch over coarse_media:
    // - iPad + mouse: coarse_media=true, last_pointer_is_touch=Some(false) -> Hidden
    // - touch laptop: coarse_media=false, last_pointer_is_touch=Some(true) -> Overlay
    assert_eq!(
        FieldMode::Auto.presentation_for(true, None),
        FieldPresentation::Overlay
    );
    assert_eq!(
        FieldMode::Auto.presentation_for(true, Some(false)),
        FieldPresentation::Hidden
    );
    assert_eq!(
        FieldMode::Auto.presentation_for(false, None),
        FieldPresentation::Desktop
    );
    assert_eq!(
        FieldMode::Auto.presentation_for(false, Some(false)),
        FieldPresentation::Desktop
    );
    assert_eq!(
        FieldMode::Auto.presentation_for(false, Some(true)),
        FieldPresentation::Overlay
    );
    // Always and Never override both media and last pointer type.
    for (coarse, touch) in [
        (false, None),
        (false, Some(true)),
        (true, None),
        (true, Some(false)),
    ] {
        assert_eq!(
            FieldMode::Always.presentation_for(coarse, touch),
            FieldPresentation::Bar
        );
        assert_eq!(
            FieldMode::Never.presentation_for(coarse, touch),
            FieldPresentation::Hidden
        );
    }

    // PointerModality state transitions: unknown/pen ignored, media change resets override.
    let mut modality = PointerModality::new(false);
    assert!(!modality.effective_touch());
    assert!(!modality.observe_pointer_type("pen"));
    assert!(!modality.effective_touch());
    assert!(modality.observe_pointer_type("touch"));
    assert!(modality.effective_touch());
    assert!(!modality.observe_pointer_type("touch"));
    assert_eq!(
        FieldMode::Auto.presentation_for_modality(modality, false),
        FieldPresentation::Overlay
    );
    assert!(modality.observe_pointer_type("mouse"));
    assert!(!modality.effective_touch());
    for keybar_suppressed in [false, true] {
        assert_eq!(
            FieldMode::Auto.presentation_for_modality(modality, keybar_suppressed),
            FieldPresentation::Desktop
        );
    }
    modality.on_coarse_media_change(true);
    assert!(modality.effective_touch());
    assert_eq!(modality.last_pointer_is_touch, None);
    // mr.keybar=never fallback still yields Bar when effective_touch is true.
    assert_eq!(
        FieldMode::Auto.presentation_for_modality(modality, true),
        FieldPresentation::Bar
    );
}
