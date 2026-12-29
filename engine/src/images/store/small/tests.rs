use super::retry_wait;

#[test]
fn the_pause_before_a_failed_picture_is_asked_for_again_doubles_up_to_a_limit() {
    let minutes = |failures| retry_wait(failures).as_secs() / 60;
    assert_eq!(
        (1..=7).map(minutes).collect::<Vec<_>>(),
        [1, 2, 4, 8, 16, 30, 30]
    );
    assert_eq!(minutes(u32::MAX), 30);
}
