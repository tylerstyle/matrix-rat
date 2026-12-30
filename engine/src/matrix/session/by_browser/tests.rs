use url::Url;

use super::browser_metadata;

/// With a port in it, Tuwunel's account service refuses to register the app: "scheme
/// is not permitted for this application_type".
#[test]
fn the_app_registers_its_address_on_this_machine_without_the_port() {
    for (waits_at, registered) in [
        ("http://127.0.0.1:20123/", "http://127.0.0.1/"),
        ("http://[::1]:20123/", "http://[::1]/"),
    ] {
        let metadata = browser_metadata(&Url::parse(waits_at).unwrap()).unwrap();
        let metadata: serde_json::Value = metadata.deserialize_as_unchecked().unwrap();
        assert_eq!(metadata["redirect_uris"], serde_json::json!([registered]));
        assert_eq!(metadata["application_type"], "native");
    }
}
