use super::{
    PASSPHRASE_RANDOM, STORE_RANDOM, is_store_prefix, new_passphrase, new_store_prefix,
    stores_exist, unused_databases, written_by_newer,
};
use crate::matrix::auth::record::Saved;
use crate::matrix::auth::record::tests::{OTHER, STORE, oauth_record};

#[test]
fn the_stores_are_there_when_their_crypto_store_is() {
    let names: Vec<String> = [
        format!("{STORE}::matrix-sdk-state"),
        format!("{STORE}::matrix-sdk-crypto"),
        format!("{OTHER}::matrix-sdk-state"),
    ]
    .into();
    assert!(stores_exist(&names, STORE));
    // Without its crypto store, a store is not there (its keys are gone).
    assert!(!stores_exist(&names, OTHER));
    assert!(!stores_exist(&[], STORE));
    assert!(!stores_exist(
        &[format!("{STORE}::matrix-sdk-crypto-meta")],
        STORE
    ));
}

#[test]
fn new_names_and_passphrases_are_hex_of_the_random_bytes() {
    let store = new_store_prefix(&[0xab; STORE_RANDOM]);
    assert_eq!(store, format!("mr-{}", "ab".repeat(STORE_RANDOM)));
    assert!(is_store_prefix(&store));
    assert_eq!(
        new_passphrase(&[7; PASSPHRASE_RANDOM]),
        "07".repeat(PASSPHRASE_RANDOM)
    );
}

#[test]
fn at_start_our_databases_not_in_use_are_deleted() {
    let names: Vec<String> = [
        STORE,
        &format!("{STORE}::matrix-sdk-state"),
        &format!("{STORE}::matrix-sdk-crypto"),
        &format!("{STORE}::matrix-sdk-crypto-meta"),
        &format!("{STORE}::media"),
        &format!("backup-{STORE}-1764300000000"),
        OTHER,
        &format!("{OTHER}::matrix-sdk-crypto"),
        &format!("{OTHER}::event-cache"),
        &format!("backup-{OTHER}-1764300000000"),
        // The test build's (step 19), another site's, and look-alikes.
        "mrw-0a1b2c3d4e5f",
        "mrw-0a1b2c3d4e5f::matrix-sdk-crypto",
        "keyval-store",
        "mr-00112233",
        &format!("{STORE}0"),
        &format!("{STORE}-x"),
        &format!("backup-{STORE}"),
        &format!("backup-{STORE}::x"),
        "MR-00112233445566778899AABB",
    ]
    .iter()
    .map(|name| (*name).to_owned())
    .collect();
    let others = [
        OTHER.to_owned(),
        format!("{OTHER}::matrix-sdk-crypto"),
        format!("{OTHER}::event-cache"),
        format!("backup-{OTHER}-1764300000000"),
    ];
    assert_eq!(unused_databases(&names, &[STORE.to_owned()]), others);
    // No session: every store of ours goes, nothing else.
    let mut all: Vec<String> = names[..6].to_vec();
    all.extend(others.iter().cloned());
    assert_eq!(unused_databases(&names, &[]), all);
    // Both kept: none of ours goes.
    assert!(unused_databases(&names, &[STORE.to_owned(), OTHER.to_owned()]).is_empty());

    // Another version's record or a damaged one: no store is known to be unused.
    assert_eq!(Saved::OtherVersion.stores_in_use(), None);
    assert_eq!(Saved::Damaged.stores_in_use(), None);
    assert_eq!(Saved::None.stores_in_use(), Some(None));
    assert_eq!(
        Saved::Record(oauth_record()).stores_in_use(),
        Some(Some(STORE))
    );
}

/// An error as the SDK's IndexedDB stores give it, around the browser's exception.
#[derive(Debug)]
struct Wrapped(&'static str, Option<Box<Wrapped>>);

impl std::fmt::Display for Wrapped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Wrapped {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.1.as_deref().map(|inner| inner as _)
    }
}

/// Each store's words for a database of a newer version, as the SDK writes them:
/// the state and crypto stores' `DomException`, the event cache and media
/// stores' as a transaction's error, and the crypto store's own check.
#[test]
fn stores_of_a_newer_version_are_told_from_other_failures() {
    for text in [
        "DomException VersionError (0): The requested version (1) is less than the existing version (3).",
        "transaction: DomException VersionError (0): The requested version (11) is less than the existing version (999).",
        "The schema version of the crypto store is too new. Existing version: 999; max supported version: 13",
    ] {
        assert!(written_by_newer(&Wrapped(text, None)), "{text}");
    }
    let direct = Wrapped(
        "DomException VersionError (0): The requested version (1) is less than the existing version (3).",
        None,
    );
    assert!(written_by_newer(&direct));
    let nested = Wrapped(
        "the state store failed",
        Some(Box::new(Wrapped("DomException VersionError (0): …", None))),
    );
    assert!(written_by_newer(&nested));
    for other in [
        "DomException UnknownError (0): Connection to Indexed Database server lost.",
        "DomException QuotaExceededError (22): …",
        "failed to load store cipher",
    ] {
        assert!(!written_by_newer(&Wrapped(other, None)), "{other}");
    }
}
