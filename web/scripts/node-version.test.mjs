// @vitest-environment node
import { readFileSync, readdirSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

const repo = fileURLToPath(new URL("../..", import.meta.url));
const filesIn = (dir) =>
  readdirSync(path.join(repo, dir), { withFileTypes: true })
    .filter((entry) => entry.isFile())
    .map((entry) => readFileSync(path.join(repo, dir, entry.name), "utf8"));

it("ops_new_23_one_node_version_everywhere", () => {
  const nvmrc = readFileSync(path.join(repo, "web/.nvmrc"), "utf8").trim();
  const images = filesIn("deploy").flatMap((text) =>
    // A tag with no leading number (node:alpine, node:lts, bare node) stays as text and fails the compare.
    [...text.matchAll(/^FROM\s+(?:--\S+\s+)*(?:\S*\/)?node(?::([^\s@]+))?(?=[\s@]|$)/gm)].map(
      ([, tag = "latest"]) => tag.match(/^\d+/)?.[0] ?? tag,
    ),
  );

  expect(new Set(images)).toEqual(new Set([nvmrc]));
  // Workflows read web/.nvmrc through node-version-file, never a number of their own.
  expect(filesIn(".github/workflows").filter((text) => text.includes("node-version:"))).toEqual([]);
});
