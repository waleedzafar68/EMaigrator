// @vitest-environment node
import { expect, it } from "vitest";
import { secretsIn } from "./scan-bundle.mjs";

// In parts, so that no search for secrets finds this file.
const header = ["-----BEGIN", "PRIVATE", "KEY-----"].join(" ");

it.each([
  ["a signing key", 'x={SigningKey:"1"}'],
  ["a client secret", 'x={CLIENT_SECRET:"1"}'],
  ["a private key", `x="${header}"`],
  ["an access key of AWS", `x="${"AKIA" + "0123456789ABCDEF"}"`],
  ["a password with a value", "Password = 'x'"],
])("%s in the bundle is found, once", (_name, text) => {
  expect(secretsIn(`var a=1;${text};`)).toHaveLength(1);
});

it("a form with a password field is no secret", () => {
  const text = 'var password="";x={type:"password",label:"Password"};password=e.target.value;y="AKIA0123"';
  expect(secretsIn(text)).toEqual([]);
});
