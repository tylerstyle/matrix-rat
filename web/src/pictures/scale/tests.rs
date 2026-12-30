use super::DprWatchState;

#[test]
fn dpr_watch_state_rearms_after_consumed_even_on_a_b_a_transition() {
    let mut watch = DprWatchState::default();
    assert!(watch.needs_arm(2.0));
    watch.mark_armed(2.0);
    assert!(!watch.needs_arm(2.0));
    assert!(watch.needs_arm(1.0));

    watch.on_fired();
    assert!(watch.needs_arm(2.0));
    watch.mark_armed(2.0);
    assert!(!watch.needs_arm(2.0));

    watch.clear();
    assert!(watch.needs_arm(2.0));
}
