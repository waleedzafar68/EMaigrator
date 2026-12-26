import { describe, expect, it } from "vitest";
import type { Migration } from "../api/types";
import { aMigration, aProgress } from "../test/fixtures";
import { count, day, formatBytes, formatDuration, formatElapsed, howFar, timeLeft } from "./format";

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
  it("says how far a job is, with 100 percent for a finished one alone", () => {
    const far = (status: Migration["status"], total: number, migrated: number) =>
      Object.values(howFar(aMigration({ status, progress: aProgress({ total, migrated }) })) ?? {});
    expect(far("Draft", 0, 0)).toEqual([]);
    expect(far("Running", 0, 0)).toEqual([0, "Counting the messages"]);
    expect(far("Completed", 0, 0)).toEqual([100, "0 of 0 messages"]);
    expect(far("Running", 1, 1)).toEqual([99, "1 of 1 message"]);
    expect(far("Completed", 1, 1)).toEqual([100, "1 of 1 message"]);
    expect(far("Partial", 1000, 999)).toEqual([99, "999 of 1,000 messages"]);
    expect(far("Running", 2_147_483, 1_234_567)).toEqual([57, "1,234,567 of 2,147,483 messages"]);
  });
  it("says how long a copy still takes, rounded up", () => {
    const left = (open: number, msgPerMin: number, more?: Partial<Migration>) =>
      timeLeft(aMigration({ status: "Running", progress: aProgress({ total: open + 5, msgPerMin }), ...more }));
    expect([left(15, 5), left(16, 5), left(1, 5), left(59, 1), left(60, 1), left(125, 1), left(6000, 1)]).toEqual([
      "About 3 minutes left", "About 4 minutes left", "About 1 minute left", "About 59 minutes left", "About 1 h left",
      "About 2 h 5 min left", "About 100 h left",
    ]);
    expect([left(15, 0), left(0, 5), left(15, 5, { status: "Paused" }), left(15, 5, { cancelling: true }), left(1, 1, { progress: null })])
      .toEqual([null, null, null, null, null]);
  });
});
