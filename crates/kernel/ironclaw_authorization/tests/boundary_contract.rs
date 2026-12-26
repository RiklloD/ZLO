#![deny(clippy::let_underscore_must_use)]
#[test]
fn filesystem_lease_store_does_not_block_on_async_filesystem_calls() {
    let lib_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs");
    let lib = std::fs::read_to_string(&lib_path)
        .unwrap_or_else(|error| panic!("failed to read {lib_path:?}: {error}"));

    assert!(
        !lib.contains("block_on"),
        "filesystem-backed lease persistence should be async instead of blocking on RootFilesystem futures"
    );
}
