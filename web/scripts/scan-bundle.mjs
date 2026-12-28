import { execSync } from "node:child_process";
import { readdirSync, readFileSync, realpathSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { join } from "node:path";

const patterns = [
  /SigningKey/,
  /client_secret/i,
  /-----BEGIN PRIVATE KEY-----/,
  /AKIA[0-9A-Z]{16}/,
  /password\s*=\s*['"][^'"]+['"]/i,
];

export const secretsIn = (text) => patterns.filter((p) => p.test(text));

function scan() {
  const webRoot = fileURLToPath(new URL("..", import.meta.url));
  execSync("npm run build", { cwd: webRoot, stdio: "inherit" });

  const assetsDir = join(webRoot, "dist", "assets");
  let found = false;
  for (const f of readdirSync(assetsDir).filter((n) => n.endsWith(".js"))) {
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
}

// Not when the test imports it. A link in the path must not make the scan do nothing.
if (realpathSync(process.argv[1]) === realpathSync(fileURLToPath(import.meta.url))) scan();
