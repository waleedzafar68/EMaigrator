import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";
import { buttonVariants } from "../components/ui/button";

const tokens = readFileSync(resolve(__dirname, "tokens.css"), "utf8");
const styles = readFileSync(resolve(__dirname, "../index.css"), "utf8");

describe("design tokens", () => {
  it("defines light accent + surfaces", () => {
    expect(tokens).toContain("--accent: #0d9488");
    expect(tokens).toContain("--bg: #ffffff");
    expect(tokens).toContain("--fg: #0f172a");
    expect(tokens).toContain("--fg-muted: #64748b");
  });
  it("defines distinct semantic status colors (success != accent)", () => {
    expect(tokens).toContain("--success: #16a34a");
    expect(tokens).toContain("--throttled: #d97706");
    expect(tokens).toContain("--warning: #ca8a04");
    expect(tokens).toContain("--error: #dc2626");
  });
  it("overrides accent + bg under dark theme", () => {
    expect(tokens).toMatch(/\[data-theme="dark"\][\s\S]*--accent: #2dd4bf/);
    expect(tokens).toMatch(/\[data-theme="dark"\][\s\S]*--bg: #0b1120/);
  });
  it("draws the border of a field with a contrast of 3 at least", () => {
    const light = (hex: string) => [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255)
      .map((c) => (c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4))
      .reduce((sum, c, i) => sum + c * [0.2126, 0.7152, 0.0722][i], 0.05);
    for (const theme of ["light", "dark"]) {
      const block = tokens.split(`[data-theme="${theme}"] {`)[1].split("}")[0];
      expect(block).toContain(`color-scheme: ${theme};`); // or the browser draws its own parts in the other theme
      const color = (name: string) => light(block.match(new RegExp(`${name}: (#[0-9a-f]{6});`))![1]);
      for (const ground of ["--bg", "--surface", "--surface-raised"]) {
        const [dark, bright] = [color("--input-border"), color(ground)].sort((a, b) => a - b);
        expect(bright / dark, `${theme} ${ground}`).toBeGreaterThanOrEqual(3);
      }
    }
  });
  it("follows the theme of the app, and names a colour for every border", () => {
    expect(styles).toMatch(/^@custom-variant dark \(&:where\(\[data-theme="dark"\] \*\)\);$/m);
    expect(styles).toMatch(/@layer base \{\s*\*, ::before, ::after, ::file-selector-button \{ border-color: var\(--border\); \}/);
    expect(styles).toContain("--color-input: var(--input-border);");
    expect(buttonVariants({ variant: "outline" }).split(" ")).toContain("border-input");
  });
  it("defines density-driven sizing vars and AA hit target", () => {
    expect(tokens).toMatch(/\[data-density="comfortable"\][\s\S]*--hit: 44px/);
    expect(tokens).toContain("--control-h");
    expect(tokens).toContain("--body-scale");
  });
});
