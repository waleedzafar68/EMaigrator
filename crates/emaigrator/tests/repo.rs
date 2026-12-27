//! Checks the workflows, which no compiler reads.

use std::{fs, path::Path};

const SECRET_SCAN: &str = r#"docker run --rm -v "$PWD:/repo:ro" ghcr.io/gitleaks/gitleaks:v8.30.1@sha256:c00b6bd0aeb3071cbcb79009cb16a60dd9e0a7c60e2be9ab65d25e6bc8abbb7f git /repo --config /repo/.gitleaks.toml --redact --no-banner"#;

/// The jobs of `ci.yml`, each with a command it must run. The eleventh job, `advisories`, has a workflow of
/// its own. `None`: 07.1 replaces the step of that job.
const CI_JOBS: [(&str, Option<&str>); 10] = [
    ("fmt", Some("cargo fmt --all --check")),
    (
        "clippy",
        Some("cargo clippy --workspace --all-targets --locked"),
    ),
    ("test", Some("scripts/findings-check.sh")),
    ("contract-sql", Some("scripts/contract-sql.sh")),
    ("web", Some("npm run scan:bundle")),
    ("openapi-drift", Some("scripts/openapi.sh")),
    (
        "licences",
        Some("cargo deny --all-features --locked check bans licenses sources"),
    ),
    ("secrets-scan", Some(SECRET_SCAN)),
    ("image", None),
    (
        "docs-words",
        Some(r#"plans=$(git ls-files plans) && test -z "$plans""#),
    ),
];

#[expect(
    clippy::unwrap_used,
    reason = "a test helper, not reached by allow-unwrap-in-tests"
)]
fn workflow(file: &str) -> String {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows");
    let text = fs::read_to_string(folder.join(file)).unwrap();
    // Without the comment lines: a command that is commented out must not count.
    text.lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n")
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

/// True when a step of the job is exactly this command: nothing in front of it and nothing behind.
fn runs(job: &str, command: &str) -> bool {
    job.lines()
        .any(|line| line.trim().trim_start_matches("- ").strip_prefix("run: ") == Some(command))
}

fn runs_on_pull_request(file: &str) -> bool {
    workflow(file).lines().any(|line| line == "  pull_request:")
}

#[test]
fn every_job_of_the_contract_exists() {
    for (name, command) in CI_JOBS {
        let text = job("ci.yml", name);
        assert!(
            text.lines()
                .any(|line| line.starts_with("    timeout-minutes: ")),
            "job {name} has no time limit"
        );
        if let Some(command) = command {
            assert!(runs(&text, command), "job {name} does not run {command}");
        }
    }
    // The script does not see a `.sqlx` that no longer fits its statement.
    let check = "cargo sqlx prepare --workspace --check";
    assert!(
        runs(&job("ci.yml", "contract-sql"), check),
        "job contract-sql does not run {check}"
    );
    // The script alone only writes the file.
    let check = "git diff --exit-code";
    assert!(
        runs(&job("ci.yml", "openapi-drift"), check),
        "job openapi-drift does not run {check}"
    );
    // This step ends well also when a test fails, so that the traces are kept. The last step of the job fails then.
    let web = job("ci.yml", "web");
    let browser = r#"if npm run e2e; then echo "E2E=passed" >> "$GITHUB_ENV"; fi"#;
    assert!(runs(&web, browser), "job web does not run {browser}");
    let last = web.lines().rfind(|line| !line.trim().is_empty());
    assert_eq!(
        last.map(str::trim),
        Some(r#"run: test "$E2E" = passed"#),
        "the last step of job web"
    );
    // GitHub reports a skipped job as a success, and a skipped step leaves its job green.
    assert!(
        !workflow("ci.yml")
            .lines()
            .any(|line| line.trim().trim_start_matches("- ").starts_with("if:")),
        "ci.yml has a condition on a job or a step"
    );
}

#[test]
fn g01_only_the_advisories_workflow_reads_advisory_lists() {
    let ci = workflow("ci.yml");
    for word in ["advisories", "npm audit", "continue-on-error"] {
        assert!(!ci.contains(word), "ci.yml has {word}");
    }
    let advisories = job("advisories.yml", "advisories");
    for command in [
        "cargo deny --all-features --locked check advisories",
        "cargo deny --manifest-path scripts/live/Cargo.toml --all-features --locked check advisories",
        "npm audit --package-lock-only",
    ] {
        assert!(
            runs(&advisories, command),
            "job advisories does not run {command}"
        );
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
        runs(&test, "cargo nextest run --workspace --locked"),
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
    assert!(
        scan.contains("fetch-depth: 0"),
        "job secrets-scan lacks the history"
    );
    assert!(
        runs(&scan, SECRET_SCAN),
        "job secrets-scan does not run the scan"
    );
    assert!(runs_on_pull_request("ci.yml"));
}
