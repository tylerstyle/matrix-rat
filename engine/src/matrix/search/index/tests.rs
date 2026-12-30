use std::collections::HashSet;

use super::prune_search_dir;

#[test]
fn prune_search_dir_removes_only_non_joined_room_dirs() {
    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-prune-search-{}",
        crate::time::SystemTime::now()
            .duration_since(crate::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let kept_dir = dir.join("!joined:example.org");
    let left_dir = dir.join("!left:example.org");
    let other_dir = dir.join("not-a-room-id");
    let stray_file = dir.join("!strayfile:example.org");
    std::fs::create_dir_all(&kept_dir).unwrap();
    std::fs::create_dir_all(&left_dir).unwrap();
    std::fs::create_dir_all(&other_dir).unwrap();
    std::fs::write(left_dir.join("seg"), b"data").unwrap();
    std::fs::write(&stray_file, b"keep").unwrap();

    let joined = HashSet::from(["!joined:example.org".to_owned()]);
    prune_search_dir(&dir, &joined);

    assert!(kept_dir.exists(), "joined room index must remain");
    assert!(!left_dir.exists(), "left room index must be pruned");
    assert!(other_dir.exists(), "non-room directory must not be touched");
    assert!(
        stray_file.exists(),
        "non-directory files must not be removed"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
