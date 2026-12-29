import { expect, it } from "vitest";
import { isSameAddress } from "./passwords";

it("compares two addresses as the server does: only A to Z have a small letter", () => {
  expect(isSameAddress("Anna@Example.com", "anna@example.COM")).toBe(true);
  expect(isSameAddress("É@example.com", "é@example.com")).toBe(false);
  expect(isSameAddress("\u212Aarl@example.com", "karl@example.com")).toBe(false); // the sign for kelvin
  expect(isSameAddress(undefined, "anna@example.com")).toBe(false);
});
