//! Keeps the workspace layers and keeps tests runnable on every system.

use std::{fs, path::Path, process::Command};

/// Each package, sorted by name, with the workspace crates it may use.
const LAYERS: [(&str, &[&str]); 6] = [
    (
        "emaigrator",
        &[
            "emaigrator-core",
            "emaigrator-connectors",
            "emaigrator-engine",
            "emaigrator-server",
        ],
    ),
    ("emaigrator-connectors", &["emaigrator-core"]),
    ("emaigrator-core", &[]),
    (
        "emaigrator-engine",
        &["emaigrator-core", "emaigrator-connectors"],
    ),
    (
        "emaigrator-server",
        &[
            "emaigrator-core",
            "emaigrator-connectors",
            "emaigrator-engine",
        ],
    ),
    (
        "emaigrator-testkit",
        &["emaigrator-core", "emaigrator-connectors"],
    ),
];

/// The only external crates `core` may use outside its tests, so that it stays free of I/O.
const CORE_CRATES: [&str; 13] = [
    "async-trait",
    "bytes",
    "futures-core",
    "futures-util",
    "mail-parser",
    "regex",
    "secrecy",
    "serde",
    "sha2",
    "thiserror",
    "time",
    "utoipa",
    "uuid",
];

#[test]
fn only_the_allowed_layers_are_used() {
    let output = Command::new(env!("CARGO"))
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--offline",
        ])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let packages = metadata["packages"].as_array().unwrap();

    let mut names: Vec<&str> = packages
        .iter()
        .map(|package| package["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names, LAYERS.map(|(name, _)| name));

    for package in packages {
        let name = package["name"].as_str().unwrap();
        let (_, allowed) = LAYERS.iter().find(|(layer, _)| *layer == name).unwrap();
        for dependency in package["dependencies"].as_array().unwrap() {
            let used = dependency["name"].as_str().unwrap();
            // `null` for a normal dependency, else "dev" or "build".
            let kind = dependency["kind"].as_str();
            if used.starts_with("emaigrator") {
                let testkit_in_tests = used == "emaigrator-testkit"
                    && kind == Some("dev")
                    && name != "emaigrator-core";
                assert!(
                    allowed.contains(&used) || testkit_in_tests,
                    "{name} may not depend on {used}"
                );
            }
            if name == "emaigrator-core" && kind != Some("dev") {
                assert!(
                    CORE_CRATES.contains(&used),
                    "{name} may not depend on {used}"
                );
            }
        }
    }
}

#[test]
fn g05_no_test_needs_a_windows_shell() {
    // Split so that this file does not find itself.
    let shells = [concat!("pw", "sh"), concat!("power", "shell")];
    let mut folders = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("..")];
    let mut found = Vec::new();
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                let text = fs::read_to_string(&path).unwrap().to_lowercase();
                if shells.iter().any(|shell| text.contains(shell)) {
                    found.push(path);
                }
            }
        }
    }
    assert!(
        found.is_empty(),
        "these files name a Windows shell: {found:?}"
    );
}
