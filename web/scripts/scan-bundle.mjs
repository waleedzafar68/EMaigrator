import { execSync } from "node:child_process";
import { readdirSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { join } from "node:path";
import { secretsIn } from "./secrets-in.mjs";

const webRoot = fileURLToPath(new URL("..", import.meta.url));
execSync("npm run build", { cwd: webRoot, stdio: "inherit" });

const assetsDir = join(webRoot, "dist", "assets");
const files = readdirSync(assetsDir).filter((n) => n.endsWith(".js"));
if (files.length === 0) {
  console.error("bundle-scan FAILED — no .js file in dist/assets.");
  process.exit(1);
}
let found = false;
for (const f of files) {
  for (const p of secretsIn(readFileSync(join(assetsDir, f), "utf8"))) {
    console.error(`Secret-shaped pattern ${p} found in dist/assets/${f}`);
    found = true;
  }
}
if (found) {
  console.error("bundle-scan FAILED — secret-shaped content in the bundle.");
  process.exit(1);
}
console.log("bundle-scan OK");
