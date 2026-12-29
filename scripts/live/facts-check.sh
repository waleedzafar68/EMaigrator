#!/bin/sh
# facts-check.sh 00.2   fails while a fact of that task is open or its row is gone, or when the file holds a private value
set -eu
f=docs/live-facts.md
bad=0
# Both checks always run: a half-filled section must not hide a private value.
awk -v t="$1" -F' *[|] *' '
  BEGIN { split("00.1 A 5 00.2 M 16 00.3 W 12 00.4 E 10 00.5 X 9 04.10 R 14", all, " ")
    for (i = 1; i in all; i += 3) if (all[i] == t) { id = all[i + 1]; last = all[i + 2] } }
  /^## / { split($0, h, " "); on = (h[2] == t) }
  on && $2 ~ /^[A-Z]+[0-9]+[a-z]?$/ { n++; seen[$2] = 1
    if ($5 == "" || $5 == "open" || $6 !~ /^20[0-9][0-9]-[0-9][0-9]-[0-9][0-9]$/) { print "open: " $2; bad = 1 } }
  END { for (i = 1; i <= last; i++) if (!((id i) in seen)) { print "no row: " id i; bad = 1 }
    print n + 0 " facts for " t; exit (bad || !n) }' "$f" || bad=1
if grep -nEoi '[a-z0-9._%+-]+@[a-z0-9.-]+|[a-z0-9-]+\.onmicrosoft\.com|m-[0-9a-f]{32}|[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}|A[KS]IA[A-Z0-9]{16}|eyJ[a-z0-9_-]{20,}|A[AQ]M?k[a-z0-9_/+=-]{10,}|arn:aws[a-z-]*:[^ |]*[0-9]{12}|[a-z0-9.-]+\.awsapps\.com' "$f" |
  grep -viE '@example\.com$|:(imap|ews)\.mail\.(us-east-1|us-west-2|eu-west-1)\.awsapps\.com$'
then echo "private value in $f" >&2; bad=1; fi
exit "$bad"
