//! Checks the workflows and other files that no compiler reads.

use std::{fs, path::Path, process::Command};

const SECRET_SCAN: &str = r#"docker run --rm -v "$PWD:/repo:ro" ghcr.io/gitleaks/gitleaks:v8.30.1@sha256:c00b6bd0aeb3071cbcb79009cb16a60dd9e0a7c60e2be9ab65d25e6bc8abbb7f git /repo --config /repo/.gitleaks.toml --redact --no-banner"#;

/// The jobs of `ci.yml`, each with a command it must run. The eleventh job, `advisories`, has a workflow of
/// its own.
const CI_JOBS: [(&str, &str); 10] = [
    ("fmt", "cargo fmt --all --check"),
    ("clippy", "cargo clippy --workspace --all-targets --locked"),
    ("test", "scripts/findings-check.sh"),
    ("contract-sql", "scripts/contract-sql.sh"),
    ("web", "npm run scan:bundle"),
    ("openapi-drift", "scripts/openapi.sh"),
    (
        "licences",
        "cargo deny --all-features --locked check bans licenses sources",
    ),
    ("secrets-scan", SECRET_SCAN),
    ("image", "IMAGE=emaigrator:dev sh scripts/tests/image.sh"),
    (
        "docs-words",
        r#"plans=$(git ls-files plans) && test -z "$plans""#,
    ),
];

const TOP: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

#[expect(
    clippy::unwrap_used,
    reason = "a test helper, not reached by allow-unwrap-in-tests"
)]
fn read(file: &str) -> String {
    fs::read_to_string(Path::new(TOP).join(file)).unwrap()
}

fn workflow(file: &str) -> String {
    let text = read(&format!(".github/workflows/{file}"));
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
        assert!(runs(&text, command), "job {name} does not run {command}");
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
    // In this order: the file that no test may touch is there before the first script, and is read after the last.
    let image = job("ci.yml", "image");
    let steps = [
        "shellcheck scripts/*.sh scripts/tests/*.sh",
        "echo untouched > deploy/.env",
        "IMAGE=emaigrator:dev sh scripts/tests/image.sh",
        "sh scripts/tests/setup.sh",
        "sh scripts/tests/release.sh",
        "IMAGE=emaigrator:dev sh scripts/tests/compose.sh",
        r#"test "$(cat deploy/.env)" = untouched"#,
    ];
    let places = steps.map(|check| image.lines().position(|line| runs(line, check)));
    assert!(
        places.iter().all(Option::is_some) && places.is_sorted(),
        "job image runs {steps:?} at the lines {places:?}"
    );
    // The variable that leaves out all tests of a script but one.
    assert!(!workflow("ci.yml").contains("ONLY"), "ci.yml sets ONLY");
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
    // The whole line: a filter after it would leave suites out. So would a part that no machine runs.
    let all = "cargo nextest run --workspace --locked --no-fail-fast --partition hash:${{ matrix.part }}/3";
    assert!(
        runs(&test, all) && test.contains("        part: [1, 2, 3]\n"),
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

/// A function whose last command works is still a failed test when one before it did not.
#[test]
fn a_shell_test_can_fail() {
    let script = "set -eu; . scripts/tests/lib.sh; good() { true; }; bad() { false; true; }
        run_tests good bad; echo hidden";
    for (only, ends_well, lines) in [
        ("good", true, "ok   good\n1 ok, 0 failed\nhidden\n"),
        ("bad", false, "FAIL bad\n0 ok, 1 failed\n"),
        ("", false, "ok   good\nFAIL bad\n1 ok, 1 failed\n"),
        ("typo", false, "0 ok, 0 failed\n"),
    ] {
        let mut shell = Command::new("sh");
        shell.args(["-c", script]).current_dir(TOP);
        let ended = shell.env("ONLY", only).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&ended.stdout), lines, "{only}");
        assert_eq!(ended.status.success(), ends_well, "{only}");
    }
}

/// A minute without a turn, seen from the first line on: a migration can hang too. No test waits that long.
#[test]
fn g90_serve_starts_the_watchdog_first() {
    let serve = read("crates/emaigrator/src/commands/serve.rs");
    for line in [
        "const HANG: Duration = Duration::from_secs(60);\n",
        "pub async fn command(context: Context<'_, '_>) -> Result<Exit, Failure> {\n    watchdog::start(HANG);\n",
    ] {
        assert!(serve.contains(line), "serve.rs lacks {line}");
    }
}

#[test]
fn the_licences_name_the_holders() {
    let licences = read("THIRD-PARTY-LICENSES");
    for template in ["<year>", "<owner>", "<copyright holders>"] {
        assert!(!licences.contains(template), "{template} is not filled in");
    }
    let texts = [
        "OpenSSL Project",
        "Eric Young",
        "Just van Rossum",
        "The Noto Project Authors",
        "NHN Corporation",
        "The licence file of aws-lc-rs",
        "Anton Korzunov <",
        "Pyfisch",
    ];
    for text in texts {
        assert!(licences.contains(text), "{text} is not in the file");
    }
    // cargo-about puts crates with the same text into one block: another holder's crate must not get this line.
    let line = "Copyright (c) Microsoft Corporation. All rights reserved.";
    let block = licences.split(&"-".repeat(78)).find(|b| b.contains(line));
    let block = block.unwrap().trim_start().lines().skip(2);
    let crates: Vec<_> = block.take_while(|l| !l.is_empty()).collect();
    assert!(crates.iter().any(|name| name.starts_with("azure_core ")));
    for name in crates {
        let ours = name.starts_with("azure_") || name.starts_with("typespec");
        assert!(ours, "{name} is listed with the line of Microsoft");
    }
}
