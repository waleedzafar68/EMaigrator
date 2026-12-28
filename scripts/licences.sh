#!/bin/sh
# Makes THIRD-PARTY-LICENSES, the licences of everything that is inside the program: the crates that are linked for
# any of the five downloads, the npm packages of the web app, the Rust standard library, musl, the fonts. Run it after
# a change of a dependency or of Rust. The release compares its result with the committed file. It needs:
# - cargo install --locked cargo-about --version 0.9.3 --features cli
# - npm ci in web/
# - the sources of the standard library: rustup component add rust-src. Homebrew has them already.
# - the tag of the musl that Rust links: strings $(rustc --print target-libdir)/self-contained/libc.a in the build image
# Usage: sh scripts/licences.sh
# shellcheck disable=SC2016 # the "$" in the lines for node are for node
set -eu
cd "$(dirname "$0")/.."
export LC_ALL=C

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Each step goes through a file: in a pipe, a first command that fails would not stop the script.
cargo about generate -c about.toml -m crates/emaigrator/Cargo.toml about.hbs > "$work/crates"
cargo metadata --format-version 1 --locked > "$work/metadata"
(cd web && npm query ':root *.prod, #tailwindcss, #tw-animate-css') > "$work/npm"

{
  sed -e '/^aws-lc-/,/^Copyright/s/^Copyright .*<owner>.*/The holders stand in the licence file of the crate, below./' \
    -e '/^azure_core /,/^Copyright/s/^Copyright .*<copyright holders>.*/Copyright (c) Microsoft Corporation. All rights reserved./' "$work/crates"

  node -e '
    const packages = JSON.parse(fs.readFileSync(0)).packages;
    const read = (crate, file) => fs.readFileSync(crate.manifest_path.replace("Cargo.toml", file), "utf8");
    // The part before a line. Without that line the whole file would go in.
    const before = (crate, file, line) => {
      const [head, rest] = read(crate, file).split(line);
      if (rest === undefined) throw new Error(`${crate.name} ${crate.version}, ${file}: no line "${line.trim()}"`);
      return head;
    };
    const part = (title, text) => console.log(`\n${"-".repeat(78)}\n${title}\n\n${text}`);

    for (const c of packages.filter((c) => c.name.startsWith("aws-lc-")))
      part(`The licence file of ${c.name} ${c.version}`, read(c, "LICENSE"));

    // Code of others in a crate. Its second half is about fonts that are only in its tests.
    const subsetter = packages.find((c) => c.name === "subsetter");
    part(`The notice of subsetter ${subsetter.version}`, before(subsetter, "NOTICE", "\n# Fonts"));

    // Code of others in two files of the typespec crates: the notice at their head.
    for (const [name, file] of [["typespec", "src/http/status_code.rs"], ["typespec_client_core", "src/http/method.rs"]]) {
      const crate = packages.find((c) => c.name === name);
      const head = before(crate, file, "\n// Modifications:");
      const text = head.replace(/^\/\/ cspell.*\n/, "").replace(/^\/\/ ?/gm, "").trim();
      part(`The notice in ${name} ${crate.version}, ${file}`, text);
    }' < "$work/metadata"

  # "location" and not "path": npm hides a part of the path that looks like a secret, such as a UUID.
  node -e '
    const mit = fs.readFileSync("web/node_modules/react-remove-scroll/LICENSE", "utf8").replace(/^[^]*?(?=Permission)/, "");
    for (const p of JSON.parse(fs.readFileSync(0)).sort((a, b) => (a.location < b.location ? -1 : 1))) {
      console.log(`\n${"-".repeat(78)}\n${p.name} ${p.version} (npm, ${p.license})\n`);
      const folder = `web/${p.location}`;
      const files = fs.readdirSync(folder).filter((name) => /^(licen[cs]e|notice|copying)/i.test(name));
      for (const file of files) console.log(fs.readFileSync(`${folder}/${file}`, "utf8"));
      if (!files.length) console.log(`The package has no licence file. MIT, with the author from its package.json:\n\nCopyright (c) ${p.author}\n\n${mit}`);
    }' < "$work/npm"

  rust=$(rustc --print sysroot)
  rule=$(printf %78s '' | tr ' ' -)
  part() { printf '\n%s\n%s\n\n' "$rule" "$1"; }
  part 'The Rust standard library (MIT, parts of it BSD-2-Clause and Unicode-3.0)'
  sed -n '/<h2.*Out-of-tree/q; s/.*<b>Copyright:<.b> \(.*\)<.p>/Copyright \1/p' "$rust"/share/doc/rust*/COPYRIGHT-library.html > "$work/holders"
  [ -s "$work/holders" ]
  sort -u "$work/holders"
  echo
  # Without the empty line for a holder: they stand above.
  cat "$rust/share/doc/cargo/LICENSE-MIT" "$rust"/share/doc/rust*/licenses/BSD-2-Clause.txt "$rust"/share/doc/rust*/licenses/Unicode-3.0.txt > "$work/rust"
  grep -v '<owner>' "$work/rust"
  library=$rust/lib/rustlib/src/rust/library
  (cd "$library" && find . -maxdepth 3 -iname 'licen[cs]e*' ! -iname '*apache*') | sort > "$work/files"
  [ -s "$work/files" ]
  while read -r file; do
    part "The Rust standard library, ${file#./}"
    cat "$library/$file"
  done < "$work/files"

  part 'musl 1.2.5 (MIT)'
  git clone -q -c advice.detachedHead=false --depth 1 --branch v1.2.5 https://git.musl-libc.org/git/musl "$work/musl"
  cat "$work/musl/COPYRIGHT"

  printf '\n%s\n' "$rule"
  cat crates/server/assets/fonts/LICENCES.md
} > "$work/all"
cat "$work/all" > THIRD-PARTY-LICENSES
