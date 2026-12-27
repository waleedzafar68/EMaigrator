import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";
import { buttonVariants } from "../components/ui/button";

const tokens = readFileSync(resolve(__dirname, "tokens.css"), "utf8");
const styles = readFileSync(resolve(__dirname, "../index.css"), "utf8");

describe("design tokens", () => {
  it("defines light accent + surfaces", () => {
    expect(tokens).toContain("--accent: #0f766e");
    expect(tokens).toContain("--bg: #ffffff");
    expect(tokens).toContain("--fg: #0f172a");
    expect(tokens).toContain("--fg-muted: #64748b");
  });
  it("defines distinct semantic status colors (success != accent)", () => {
    expect(tokens).toContain("--success: #15803d");
    expect(tokens).toContain("--throttled: #b45309");
    expect(tokens).toContain("--warning: #a16207");
    expect(tokens).toContain("--error: #dc2626");
  });
  it("overrides accent + bg under dark theme", () => {
    expect(tokens).toMatch(/\[data-theme="dark"\][\s\S]*--accent: #2dd4bf/);
    expect(tokens).toMatch(/\[data-theme="dark"\][\s\S]*--bg: #0b1120/);
  });
  it("prints in the light colours, whatever the theme is", () => {
    const dark = tokens.indexOf('[data-theme="dark"] {');
    const around = tokens.indexOf("@media not print {");
    expect(around).toBeGreaterThan(-1);
    expect(around).toBeLessThan(dark);
    expect(tokens.slice(around, dark).replace(/\/\*.*?\*\//gs, "").trim()).toBe("@media not print {");
  });
  const light = (hex: string) => [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255)
    .map((c) => (c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4))
    .reduce((sum, c, i) => sum + c * [0.2126, 0.7152, 0.0722][i], 0.05);
  const blockOf = (theme: string) => tokens.split(`[data-theme="${theme}"] {`)[1].split("}")[0];
  const contrast = (theme: string, names: [string, string]) => {
    const [dark, bright] = names.map((name) => light(blockOf(theme).match(new RegExp(`${name}: (#[0-9a-f]{6});`))![1])).sort((x, y) => x - y);
    return bright / dark;
  };
  const GROUNDS = ["--bg", "--surface", "--surface-raised"];
  it("draws the border of a field with a contrast of 3 at least", () => {
    for (const theme of ["light", "dark"]) {
      expect(blockOf(theme)).toContain(`color-scheme: ${theme};`); // or the browser draws its own parts in the other theme
      for (const ground of GROUNDS) expect(contrast(theme, ["--input-border", ground]), `${theme} ${ground}`).toBeGreaterThanOrEqual(3);
    }
  });
  it("draws the text of links and states with a contrast of 4.5 at least, also under the mouse", () => {
    for (const theme of ["light", "dark"]) {
      for (const color of ["--accent", "--accent-hover", "--success", "--throttled", "--warning", "--error", "--idle"]) {
        for (const ground of GROUNDS) expect(contrast(theme, [color, ground]), `${theme} ${color} ${ground}`).toBeGreaterThanOrEqual(4.5);
      }
      expect(contrast(theme, ["--accent", "--accent-subtle"]), theme).toBeGreaterThanOrEqual(4.5);
      for (const color of ["--accent", "--accent-hover"]) expect(contrast(theme, [color, "--accent-fg"]), theme).toBeGreaterThanOrEqual(4.5);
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
