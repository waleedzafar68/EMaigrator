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
    expect(formatDuration(720)).toBe("about 12 minutes");
    expect(formatDuration(60)).toBe("about 1 minute");
    expect(formatDuration(7800)).toBe("about 2 hours 10 minutes");
    expect(formatDuration(3600)).toBe("about 1 hour");
  });
  it("formats exact elapsed time in words, so that it is no time of day", () => {
    expect(formatElapsed(754)).toBe("12 min 34 s");
    expect(formatElapsed(9)).toBe("9 s");
    expect(formatElapsed(3605)).toBe("1 h 0 min 5 s");
    expect(formatElapsed(-5)).toBe("0 s");
  });
  it("says how far a job is, with 100 percent for a finished one alone", () => {
    const far = (status: Migration["status"], total: number, migrated: number) => {
      const { percent, text } = howFar(aMigration({ status, progress: aProgress({ total, migrated }) })) ?? {};
      return [percent, text];
    };
    for (const status of ["Draft", "PreFlight", "AwaitingApproval"] as const) expect(far(status, 0, 0)).toEqual([undefined, undefined]);
    expect(far("Running", 0, 0)).toEqual([0, "Counting the messages"]);
    expect(far("Paused", 0, 0)).toEqual([0, "Not counted yet"]);
    for (const status of ["Failed", "Cancelled"] as const) expect(far(status, 0, 0)).toEqual([null, "Not counted"]);
    expect(far("Partial", 20, 20)).toEqual([null, "Some mail may be missing"]);
    expect(far("Completed", 0, 0)).toEqual([100, "0 of 0 messages"]);
    expect(far("Running", 1, 1)).toEqual([99, "1 of 1 message"]);
    expect(far("Completed", 1, 1)).toEqual([100, "1 of 1 message"]);
    expect(far("Cancelled", 1000, 999)).toEqual([99, "999 of 1,000 messages"]);
    expect(far("Running", 2_147_483, 1_234_567)).toEqual([57, "1,234,567 of 2,147,483 messages"]);
  });
  it("says of what a percentage is, and gives none when some mail may be missing", () => {
    const share = (change: Partial<Migration>) => howFar(aMigration({ status: "Running", progress: aProgress(), ...change }))!.share;
    const reconcile = { foldersDone: 1, folderTotal: 2, copied: 0, backfilled: 0, skipped: 0 };
    expect([
      share({}), share({ isBatch: true }), share({ isBatch: true, status: "Cancelled" }), share({ isBatch: true, status: "Completed" }),
      share({ isBatch: true, mode: "reconcile", progress: aProgress({ reconcile }) }), share({ status: "Partial" }),
      share({ progress: aProgress({ total: 0, migrated: 0 }) }), share({ isBatch: true, status: "Failed", progress: aProgress({ total: 0, migrated: 0 }) }),
    ]).toEqual([
      "25%", "25% done", "25% done (of the messages counted so far)", "25%", "50% done (of the folders counted so far)", null, null, null,
    ]);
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
