use super::super::saved::write_field;
use super::super::set_aside::aside_dir;
use super::left_queues;
use crate::matrix::session::tests::{DISK, OFFLINE, set_aside_now, temp_paths};

/// The stores set aside stand in the order in which that was done, whatever numbers they
/// have: a number that is free again is given to the next one. Those an older build left
/// have no date, and stand first, by their numbers.
#[tokio::test]
async fn old_queues_stand_in_the_order_they_were_set_aside_in() {
    let paths = temp_paths("aside-order");
    let begin = |device: &str| {
        std::fs::create_dir_all(paths.store_dir()).unwrap();
        let session = serde_json::json!({
            "homeserver": OFFLINE,
            "auth": { "kind": "ended", "target": {
                "homeserver": OFFLINE, "user_id": "@alice:localhost",
                "device_id": device, "kind": "password",
            }},
        });
        std::fs::write(paths.session_file(), session.to_string()).unwrap();
    };
    let order = async || {
        let left = left_queues(&paths, "@alice:localhost").await;
        let devices = left.iter().map(|one| one.name.split('/').next().unwrap());
        devices.map(str::to_owned).collect::<Vec<_>>()
    };
    for device in ["A", "B", "C"] {
        begin(device);
        assert!(set_aside_now(&paths));
    }
    assert_eq!(order().await, ["A", "B", "C"]);
    std::fs::remove_dir_all(aside_dir(&paths, 1)).unwrap();
    begin("D");
    assert!(set_aside_now(&paths));
    assert!(aside_dir(&paths, 1).is_dir(), "the number is given again");
    assert_eq!(order().await, ["B", "C", "D"]);

    // As an older build wrote it.
    let file = aside_dir(&paths, 3).join("session.json");
    write_field(&DISK, &file, "set_aside_at", None).unwrap();
    assert_eq!(order().await, ["C", "B", "D"]);

    // The clock was set back since: the next one is the last all the same.
    let file = aside_dir(&paths, 1).join("session.json");
    let later = Some(9_000_000_000_000_u64.into());
    write_field(&DISK, &file, "set_aside_at", later).unwrap();
    begin("E");
    assert!(set_aside_now(&paths));
    assert_eq!(order().await, ["C", "B", "D", "E"]);
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
}
