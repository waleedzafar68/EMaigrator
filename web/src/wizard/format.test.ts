import { describe, expect, it } from "vitest";
import { count, day, formatBytes, formatDuration, formatElapsed } from "./format";

describe("format", () => {
  it("counts one and many", () => {
    expect([count(1, "folder"), count(0, "folder"), count(2, "mailbox")]).toEqual(["1 folder", "0 folders", "2 mailboxes"]);
  });
  it("shows the day in UTC", () => {
    expect([day("2024-01-01T00:00:00Z"), day("2026-12-31T23:59:59.123456Z")]).toEqual(["1 January 2024", "31 December 2026"]);
  });
  it("formats bytes to human units", () => {
    expect(formatBytes(262144000)).toBe("250 MB");
    expect(formatBytes(1073741824)).toBe("1.0 GB");
  });
  it("formats duration conservatively in minutes/hours", () => {
    expect(formatDuration(5)).toBe("less than a minute");
    expect(formatDuration(720)).toBe("~12 min");
    expect(formatDuration(7800)).toBe("~2h 10m");
  });
  it("formats exact elapsed time as mm:ss, h:mm:ss past an hour", () => {
    expect(formatElapsed(754)).toBe("12:34");
    expect(formatElapsed(9)).toBe("0:09");
    expect(formatElapsed(3661)).toBe("1:01:01");
    expect(formatElapsed(-5)).toBe("0:00");
  });
});
