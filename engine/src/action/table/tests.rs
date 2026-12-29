use super::*;
use std::collections::HashSet;

#[test]
fn action_table_has_unique_names_and_complete_mapping() {
    let mut names = HashSet::new();
    for spec in ACTIONS {
        assert!(
            names.insert(spec.name),
            "duplicate action name {}",
            spec.name
        );
        let round = action_spec(spec.action).expect("spec exists");
        assert_eq!(round.name, spec.name);
        assert_eq!(
            action_by_name(spec.name).map(|s| s.action),
            Some(spec.action)
        );
    }
    assert_eq!(
        action_by_name("SETTINGS").map(|s| s.action),
        Some(Action::OpenSettings)
    );
    assert_eq!(action_by_name("unknown_action"), None);
}
