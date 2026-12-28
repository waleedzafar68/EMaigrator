// @vitest-environment node
import { expect, it } from "vitest";
import { secretsIn } from "./secrets-in.mjs";

// In parts, so that no search for secrets finds this file.
const header = (...kind) => ["-----BEGIN", ...kind, "PRIVATE", "KEY-----"].join(" ");
const accessKey = "AKIA" + "0123456789ABCDEF";

it.each([
  ["a signing key", 'x={SigningKey:"1"}'],
  ["a client secret", 'x={CLIENT_SECRET:"1"}'],
  ["a private key", `x="${header()}"`],
  ["an RSA private key", `x="${header("RSA")}"`],
  ["an access key of AWS", `x="${accessKey}"`],
  ["a password with a value", "Password = 'x'"],
  ["a password in double quotes", 'password="x"'],
])("%s in the bundle is found, once", (_name, text) => {
  expect(secretsIn(`var a=1;${text};`)).toHaveLength(1);
});

it("a form with a password field is no secret", () => {
  const text = 'var password="";x={type:"password",label:"Password"};password=e.target.value;y="AKIA0123"';
  expect(secretsIn(text)).toEqual([]);
});

it("an access key with a character too few is no secret", () => {
  expect(secretsIn(`x="${accessKey.slice(0, -1)}"`)).toEqual([]);
});
