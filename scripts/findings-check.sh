#!/bin/sh
# Compares the tests in the code with scripts/findings.tsv: finding, task, and the first 10 digits of the
# SHA-256 of the test name (printf %s <name> | shasum -a 256), or "check", or "closed 2027-03-01" for a finding
# that the owner decided not to build. Hashed, because the list is public before the fixes are.
# Prints "open" for a test of a task that is not begun. Fails when a task is half done or a test carries an
# unknown finding id. With phase numbers ("02 03") their open tests are failures too.
# A name counts only where a test starts: "fn name", test("name or it("name at the start of a line, or a shell
# function name(). A comment and test.skip do not count. A Rust test with #[ignore] never closes a finding.
# shortcut: a test inside describe.skip still counts; read the suite when the first one appears.
set -eu
cd "$(dirname "$0")/.."
exec python3 -B - "$@" <<'PY'
import hashlib, re, subprocess, sys
ID = "((g|o|f)[0-9]+|(core|wrk|graph|mail|api|ops)_new_[0-9]+)_[a-z0-9_]+"
START = re.compile(rf"^(?:[ \t]*(?:pub )?(?:async )?fn (?P<rust>{ID})|[ \t]*(?:test|it)\(\s*[\"'`](?P<web>{ID})|(?P<shell>{ID})[ \t]*\(\))", re.M)
found = subprocess.run(["git", "grep", "--untracked", "-lzIE", ID, "--", "crates", "web", "deploy", "scripts"], stdout=subprocess.PIPE, text=True)
if found.returncode != 0:  # 1 is "no match", which cannot be right: the repository holds finding tests
    sys.exit("git grep failed")
names, ignored = set(), set()
for path in filter(None, found.stdout.split("\0")):
    text = open(path, encoding="utf-8", errors="replace").read()
    text = re.sub(r"(?ms)^[ \t]*/\*.*?\*/", "", text)  # block comments that start a line
    text = re.sub(r"//.*", "", text)
    for test in START.finditer(text):
        # The attributes of a Rust test stand after the last line that ends an item or opens a block.
        above = re.split(r"[{};][ \t]*\n", text[:test.start()])[-1]
        skipped = test["rust"] and re.search(r"#\[\s*(ignore\b|cfg_attr\b.*\bignore\b)", above)
        (ignored if skipped else names).add(test["rust"] or test["web"] or test["shell"])
if not names:
    sys.exit("no test name found")
have = {hashlib.sha256(name.encode()).hexdigest()[:10] for name in names}
rows = [line.split("\t") for line in open("scripts/findings.tsv").read().splitlines()]
for phase in sys.argv[1:]:
    if phase not in {task[:2] for _, task, _ in rows}:
        sys.exit(f"no row of phase {phase}")
known = {finding.lower().replace("-new-", "_new_").replace("-", "") for finding, _, _ in rows}
begun = {task for _, task, test in rows if test in have}
bad = False
for name in sorted(names | ignored):
    if re.match(r"[a-z]+(_new_)?\d+", name)[0] not in known:
        bad = True
        print("unknown finding id:", name)
for finding, task, test in rows:
    if test in have or re.fullmatch(r"check|closed \d{4}-\d\d-\d\d", test):
        continue
    late = task in begun or task[:2] in sys.argv[1:]
    bad = bad or late
    print("MISSING" if late else "open", task, finding)
sys.exit(bad)
PY
