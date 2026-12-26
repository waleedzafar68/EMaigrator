import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { axe } from "vitest-axe";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Migration } from "../api/types";
import { json, refusal } from "../test/app";
import { fakeEventSource } from "../test/fakeEventSource";
import { aMailbox } from "../test/fixtures";
import { aPlan, anIssue, authFailed, batchProviders, m365, openStep, ready, workmail } from "../test/wizard";

const broken = () => refusal(500, "INTERNAL", "Something went wrong on the server.");
const wrong = (field: string) => () => refusal(400, "VALIDATION_FAILED", "Check the highlighted fields.", { [field]: ["No."] });
const issues = [anIssue(), anIssue({ id: "i2", severity: "Blocker", options: [], path: [] })];

describe("axe a11y: every wizard step, with and without errors", () => {
  afterEach(() => vi.unstubAllGlobals());

  it.each<[string, Partial<Migration>, string, string, string]>([
    ["mode", {}, "Continue", "PATCH /mode", "mode"],
    ["from-to", ready, "Continue", "PATCH /endpoints", "from"],
    ["connect/from", ready, "Test connection", "PUT /connection/from", "region"],
    ["connect/to", ready, "Test connection", "PUT /connection/to", "tenantId"],
    ["scope", ready, "Continue", "PUT /scope", "before"],
    ["scope", { ...ready, mode: "reconcile" }, "Start check and repair", "PUT /scope", "excludeFolders"],
    ["review", { ...ready, status: "AwaitingApproval" }, "Start migration", "POST /approve", "i1"],
  ])("%s %#", async (step, job, button, call, field) => {
    let answer = broken;
    const { container } = await openStep(step, job, {
      [call]: () => answer(), "GET /preflight": () => json(200, aPlan({ issues: issues.slice(0, 1) })),
    });
    await screen.findByRole("button", { name: button });
    expect(await axe(container)).toHaveNoViolations();
    await userEvent.click(screen.getByRole("button", { name: button }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Something went wrong on the server.");
    expect(await axe(container)).toHaveNoViolations();
    answer = wrong(field);
    await userEvent.click(screen.getByRole("button", { name: button }));
    await waitFor(() => expect(container.querySelector("[aria-invalid=true]")).toHaveFocus());
    expect(await axe(container)).toHaveNoViolations();
  });

  it("the other faces of the steps", async () => {
    fakeEventSource();
    const failed = { ...workmail, testOk: false, testError: authFailed };
    const pages: [string, Partial<Migration>, string][] = [
      ["connect/from", { ...ready, connections: { from: failed, to: m365 } }, "Test connection"],
      ["connect/from", { from: "gmail", to: "graph" }, "Test connection"],
      ["scope", { ...ready, isBatch: true }, "Remove a@old.com"],
      ["scope", { ...ready, status: "Running" }, "Continue"],
      ["review", { ...ready, status: "AwaitingApproval" }, "Start migration"],
      ["review", { ...ready, error: authFailed }, "Scan again"],
      ["review", { ...ready, status: "PreFlight" }, "Discard this migration"],
      ["run", { ...ready, status: "Running" }, "Pause"],
    ];
    for (const [step, job, button] of pages) {
      const { container, unmount } = await openStep(step, job, {
        "GET /providers": () => json(200, batchProviders),
        "GET /mailboxes": () => json(200, [aMailbox()]),
        "GET /preflight": () => json(200, aPlan({ issues })),
      });
      await screen.findByRole("button", { name: button });
      expect(await axe(container), `${step} ${button}`).toHaveNoViolations();
      unmount();
    }
  });
});
