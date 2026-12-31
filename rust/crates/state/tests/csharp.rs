//! Differential checks against legacy 0.10.0 `workspace.json` fixtures:
//! each `*.cs.json` file is a serialized `Settings` snapshot.

use aaacord_state::Settings;
use serde_json::{Map, Value};

/// Computed `Chord` fields present in legacy snapshots that are never read back.
const COMPUTED: [&str; 3] = ["Multi", "KeyList", "Allowed"];

fn compare(path: &str, ours: &Value, theirs: &Value, differences: &mut Vec<String>) {
    match (ours, theirs) {
        (Value::Object(a), Value::Object(b)) => {
            let keys: std::collections::BTreeSet<&String> = a.keys().chain(b.keys()).collect();
            for key in keys {
                if COMPUTED.contains(&key.as_str()) && path.contains("Shortcuts") {
                    continue;
                }
                // The content crate owns GIF settings; this crate only carries them.
                if key == "Gifs" {
                    continue;
                }
                let child = format!("{path}/{key}");
                match (a.get(key), b.get(key)) {
                    (Some(a), Some(b)) => compare(&child, a, b, differences),
                    (a, b) => differences.push(format!("{child}: {a:?} != {b:?}")),
                }
            }
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            for (i, (a, b)) in a.iter().zip(b).enumerate() {
                compare(&format!("{path}/{i}"), a, b, differences);
            }
        }
        (Value::Number(a), Value::Number(b)) if a.as_f64() == b.as_f64() => {}
        (a, b) if a == b => {}
        (a, b) => differences.push(format!("{path}: {a} != {b}")),
    }
}

fn check(input: &str, expected: &str) {
    let ours = serde_json::to_value(Settings::from_json(input.as_bytes()).unwrap()).unwrap();
    let theirs: Value = serde_json::from_str(expected).unwrap();
    let mut differences = Vec::new();
    compare("", &ours, &theirs, &mut differences);
    assert!(differences.is_empty(), "{differences:#?}");
}

#[test]
fn defaults_match_csharp() {
    let expected = include_str!("fixtures/defaults.cs.json");
    check("{}", expected);
    let ours = serde_json::to_value(Settings::default()).unwrap();
    let theirs: Map<String, Value> = serde_json::from_str(expected).unwrap();
    let missing: Vec<_> = theirs
        .keys()
        .filter(|k| !ours.as_object().unwrap().contains_key(*k))
        .collect();
    assert!(missing.is_empty(), "{missing:?}");
}

#[test]
fn normalization_matches_csharp() {
    // Houki allows louder playback than the C# client did.
    let mut rich: Value = serde_json::from_str(include_str!("fixtures/rich.cs.json")).unwrap();
    rich["Profiles"]["demo"]["Volumes"]["a"] = aaacord_types::MAX_VOLUME.into();
    check(include_str!("fixtures/rich.in.json"), &rich.to_string());
    check(
        include_str!("fixtures/off.in.json"),
        include_str!("fixtures/off.cs.json"),
    );
}

#[test]
fn a_csharp_file_reads_back_unchanged() {
    for file in [
        include_str!("fixtures/defaults.cs.json"),
        include_str!("fixtures/rich.cs.json"),
        include_str!("fixtures/off.cs.json"),
    ] {
        check(file, file);
    }
}
