use super::place;

#[test]
fn place_strips_registry_git_checkouts_build_source_nix_store_and_home_paths() {
    assert_eq!(place("src/app.rs"), "src/app.rs");
    assert_eq!(place("engine/src/app.rs"), "engine/src/app.rs");
    assert_eq!(place("web/src/page.rs"), "web/src/page.rs");
    assert_eq!(
        place(
            "/home/alice/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/ratatui-0.30.2/src/buffer.rs"
        ),
        "ratatui-0.30.2/src/buffer.rs"
    );
    assert_eq!(
        place(
            "/home/someone/.cargo/git/checkouts/ratzilla-7e2b124d88432e8b/2f6f7ef/src/backend/dom.rs"
        ),
        "ratzilla-7e2b124d88432e8b/2f6f7ef/src/backend/dom.rs"
    );
    assert_eq!(
        place("/build/source/engine/src/matrix/mod.rs"),
        "engine/src/matrix/mod.rs"
    );
    assert_eq!(place("/build/source/web/src/start.rs"), "web/src/start.rs");
    assert_eq!(place("/build/source/src/main.rs"), "src/main.rs");
    assert_eq!(
        place("/nix/store/0123456789abcdef-matrix-rat/engine/src/app.rs"),
        "engine/src/app.rs"
    );
    assert_eq!(
        place("/nix/store/012345-matrix-rat-1.7.0/web/src/shell.rs"),
        "web/src/shell.rs"
    );
    assert_eq!(place("/nix/store/012345-source/src/main.rs"), "src/main.rs");
    assert_eq!(
        place("/nix/store/012345-ratatui-0.30.2/src/buffer.rs"),
        "ratatui-0.30.2/src/buffer.rs"
    );
    assert_eq!(
        place("/nix/store/012345-vendor/matrix-sdk-0.20.0/src/client.rs"),
        "matrix-sdk-0.20.0/src/client.rs"
    );
    assert_eq!(
        place("/nix/store/012345-alice-secret/private/foo.rs"),
        "foo.rs"
    );
    assert_eq!(place("/home/alice/elsewhere/lib.rs"), "lib.rs");
    assert_eq!(place("/home/alice/secret/foo.rs"), "foo.rs");
    assert_eq!(
        place("/rustc/1234567890abcdef/library/core/src/panicking.rs"),
        "library/core/src/panicking.rs"
    );
    assert_eq!(place("../home/alice/secret.rs"), "secret.rs");
    assert_eq!(place(r"C:\Users\alice\secret\foo.rs"), "foo.rs");
    // Finding #15 & N2: build-script output paths and absolute paths with a higher
    // `/src/` (e.g. `~/src/<private-repo>/...`) must fall back to basename so private
    // repo names never leak, while `<crate>-<ver>/src/...` and `.../src/<file>` stay.
    assert_eq!(
        place("/home/alice/src/acme-client/target/release/build/x-1/out/gen.rs"),
        "gen.rs"
    );
    assert_eq!(
        place("/home/alice/src/acme-client/out/bindings.rs"),
        "bindings.rs"
    );
    assert_eq!(place("/home/alice/src/acme-client/lib.rs"), "lib.rs");
    assert_eq!(place("/home/alice/src/acme/benches/x.rs"), "x.rs");
    assert_eq!(place("/home/alice/my-repo/src/main.rs"), "src/main.rs");
    assert_eq!(
        place("/home/alice/vendor/ratatui-0.30.2/src/widgets/block.rs"),
        "ratatui-0.30.2/src/widgets/block.rs"
    );
    assert_eq!(place("target/debug/build/foo/out/gen.rs"), "gen.rs");
    assert_eq!(place(""), "unknown");
}
