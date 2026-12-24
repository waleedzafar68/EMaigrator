//! Checks the workflows, which no compiler reads.

use std::{fs, path::Path};

/// The jobs of `ci.yml`. The eleventh, `advisories`, has a workflow of its own.
const CI_JOBS: [&str; 10] = [
    "fmt",
    "clippy",
    "test",
    "contract-sql",
    "web",
    "openapi-drift",
    "licences",
    "secrets-scan",
    "image",
    "docs-words",
];

#[expect(
    clippy::unwrap_used,
    reason = "a test helper, not reached by allow-unwrap-in-tests"
)]
fn workflow(file: &str) -> String {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows");
    fs::read_to_string(folder.join(file)).unwrap()
}

/// The lines of one job, so a word in another job does not count.
fn job(file: &str, name: &str) -> String {
    let text = workflow(file);
    let mut lines = text.lines().skip_while(|line| *line != "jobs:");
    let head = format!("  {name}:");
    assert!(lines.any(|line| line == head), "{file} has no job {name}");
    lines
        .take_while(|line| line.is_empty() || line.starts_with("    "))
        .collect::<Vec<_>>()
        .join("\n")
}

fn runs_on_pull_request(file: &str) -> bool {
    workflow(file).lines().any(|line| line == "  pull_request:")
}

#[test]
fn every_job_of_the_contract_exists() {
    for name in CI_JOBS {
        let text = job("ci.yml", name);
        assert!(
            text.lines()
                .any(|line| line.starts_with("    timeout-minutes: ")),
            "job {name} has no time limit"
        );
    }
}

#[test]
fn g01_only_the_advisories_workflow_reads_advisory_lists() {
    let ci = workflow("ci.yml");
    for word in ["advisories", "npm audit", "continue-on-error"] {
        assert!(!ci.contains(word), "ci.yml has {word}");
    }
    let advisories = job("advisories.yml", "advisories");
    for word in ["check advisories", "npm audit"] {
        assert!(advisories.contains(word), "job advisories lacks {word}");
    }
}

#[test]
fn g95_the_test_job_runs_every_crate_with_a_database() {
    let test = job("ci.yml", "test");
    for word in ["image: postgres:", "TEST_DATABASE_URL: postgres://"] {
        assert!(test.contains(word), "job test lacks {word}");
    }
    // The whole line: a filter after it would leave suites out.
    assert!(
        test.lines().any(|line| line.trim().trim_start_matches("- ")
            == "run: cargo nextest run --workspace --locked"),
        "job test does not run the whole workspace"
    );
    assert!(!workflow("ci.yml").contains("paths-ignore"));
}

#[test]
fn o19_advisories_run_every_week_in_their_own_workflow() {
    assert!(workflow("advisories.yml").contains("cron: \"41 4 * * 2\""));
    assert!(runs_on_pull_request("advisories.yml"));
}

#[test]
fn ops_new_13_the_secret_scan_reads_the_full_history() {
    let scan = job("ci.yml", "secrets-scan");
    for word in [
        "fetch-depth: 0",
        "gitleaks:v8.30.1 git /repo --config /repo/.gitleaks.toml",
    ] {
        assert!(scan.contains(word), "job secrets-scan lacks {word}");
    }
    assert!(runs_on_pull_request("ci.yml"));
}
