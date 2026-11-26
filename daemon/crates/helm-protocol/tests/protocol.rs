use helm_protocol::{Event, protocol_dir, render, schemas};

/// Fails when the committed schemas differ from the Rust types (schema drift).
#[test]
fn committed_schemas_match_rust_types() {
    let dir = protocol_dir().join("schemas");
    for (name, schema) in schemas() {
        let path = dir.join(format!("{name}.schema.json"));
        let on_disk = std::fs::read_to_string(&path).unwrap_or_default();
        assert_eq!(
            on_disk,
            render(&schema).unwrap(),
            "{} is stale — run `cargo run -p helm-protocol --bin export-schema`",
            path.display()
        );
    }
}

/// Golden fixtures must round-trip losslessly.
#[test]
fn event_fixtures_round_trip() {
    let dir = protocol_dir().join("fixtures");
    let mut count = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !name.starts_with("event.") || !name.ends_with(".json") {
            continue;
        }
        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let event: Event =
            serde_json::from_value(raw.clone()).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(
            serde_json::to_value(&event).unwrap(),
            raw,
            "{name} did not round-trip"
        );
        count += 1;
    }
    assert!(count > 0, "no event fixtures found in {}", dir.display());
}
