#!/bin/sh
# Compares the tests in the code with scripts/findings.tsv: finding, task, and the first 10 digits of the
# SHA-256 of the test name (printf %s <name> | shasum -a 256), or "check", or "closed 2027-03-01" for a finding
# that the owner decided not to build. Hashed, because the list is public before the fixes are.
# Prints "open" for a test of a task that is not begun. Fails when a task is half done or a test carries an
# unknown finding id. With phase numbers ("02 03") their open tests are failures too.
set -eu
cd "$(dirname "$0")/.."
exec python3 -B - "$@" <<'PY'
import hashlib, re, subprocess, sys
ID = "((g|o|f)[0-9]+|(core|wrk|graph|mail|api|ops)_new_[0-9]+)_[a-z0-9_]+"
found = subprocess.run(["git", "grep", "--untracked", "-ohE", "(fn |^|[\"'`])" + ID, "--", "crates", "web", "deploy", "scripts"], stdout=subprocess.PIPE, text=True)
if found.returncode not in (0, 1):  # 1 is "no match"; anything else, a signal too, is no answer
    sys.exit("git grep failed")
names = {line.split()[-1].strip("\"'`") for line in found.stdout.splitlines()}
have = {hashlib.sha256(name.encode()).hexdigest()[:10] for name in names}
rows = [line.split("\t") for line in open("scripts/findings.tsv").read().splitlines()]
known = {finding.lower().replace("-new-", "_new_").replace("-", "") for finding, _, _ in rows}
begun = {task for _, task, test in rows if test in have}
bad = False
for name in sorted(names):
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
