import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";

// The server sends the policy as a header; `g87_every_answer_carries_the_security_headers` checks it.
describe("CSP", () => {
  const page = new DOMParser().parseFromString(
    readFileSync(resolve(__dirname, "../../index.html"), "utf8"),
    "text/html",
  );

  it("index.html has no policy of its own", () => {
    expect(page.querySelector("meta[http-equiv]")).toBeNull();
  });

  it("index.html has no inline script, which the policy would block", () => {
    const scripts = [...page.querySelectorAll("script")];
    expect(scripts.length).toBeGreaterThan(0);
    expect(scripts.filter((script) => !script.getAttribute("src") || script.textContent)).toEqual([]);
  });
});
