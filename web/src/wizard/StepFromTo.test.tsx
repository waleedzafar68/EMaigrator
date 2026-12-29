import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ProviderCapability } from "../api/types";
import { json, refusal } from "../test/app";
import { openStep, providers } from "../test/wizard";

const more: ProviderCapability[] = [
  ...providers, { id: "gmail", canBeSource: true, canBeDestination: true, canBatch: true, supportedAuth: ["GmailServiceAccountDwd"] },
];
const side = (name: string) => within(screen.getByRole("radiogroup", { name }));

describe("StepFromTo", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("offers on each side what can take it, saves both and goes on", async () => {
    const page = await openStep("from-to", {}, {
      "GET /providers": () => json(200, more), "PATCH /endpoints": (save) => save({ from: "imap", to: "graph" }),
    });
    expect(side("From").getAllByRole("radio")).toHaveLength(2);
    expect(side("To").getAllByRole("radio")).toHaveLength(2);
    const next = screen.getByRole("button", { name: "Continue" });
    await userEvent.click(side("From").getByRole("radio", { name: "WorkMail or IMAP" }));
    expect(next).toBeDisabled();
    await userEvent.click(side("To").getByRole("radio", { name: "Microsoft 365" }));
    expect(screen.getByText("Mail is copied from WorkMail or IMAP to Microsoft 365. It also stays in the old mailbox.")).toBeInTheDocument();
    await userEvent.click(next);
    expect(page.sent()).toEqual([["PATCH /endpoints", { from: "imap", to: "graph" }]]);
    await waitFor(() => expect(page.step()).toBe("connect/from"));
  });

  it("shows the saved choice", async () => {
    await openStep("from-to", { from: "imap", to: "graph" });
    expect(side("From").getByRole("radio")).toBeChecked();
    expect(side("To").getByRole("radio")).toBeChecked();
    expect(screen.getByRole("button", { name: "Continue" })).toBeEnabled();
  });

  it("chooses the only provider of a side, and sends the chosen one in place of the saved one", async () => {
    const page = await openStep("from-to", {});
    expect(side("From").getByRole("radio")).toBeChecked();
    expect(side("To").getByRole("radio")).toBeChecked();
    expect(screen.getByRole("button", { name: "Continue" })).toBeEnabled();
    page.unmount();

    const other = await openStep("from-to", { from: "imap", to: "graph" }, {
      "GET /providers": () => json(200, more), "PATCH /endpoints": (save) => save({ from: "gmail", to: "gmail" }),
    });
    await userEvent.click(side("From").getByRole("radio", { name: "Google" }));
    await userEvent.click(side("To").getByRole("radio", { name: "Google" }));
    await userEvent.click(screen.getByRole("button", { name: "Continue" }));
    expect(other.sent()).toEqual([["PATCH /endpoints", { from: "gmail", to: "gmail" }]]);
  });

  it("shows a refused side at that side", async () => {
    const refused = () => refusal(400, "VALIDATION_FAILED", "Check the highlighted fields.", { to: ["Not possible."] });
    await openStep("from-to", { from: "imap", to: "graph" }, { "PATCH /endpoints": refused });
    await userEvent.click(screen.getByRole("button", { name: "Continue" }));
    expect(await side("To").findByRole("alert")).toHaveTextContent("Not possible.");
    expect(screen.getByRole("radiogroup", { name: "To" })).toHaveFocus();
  });

  it("waits for the providers", async () => {
    let answer: (response: Response) => void = () => {};
    await openStep("from-to", {}, { "GET /providers": () => new Promise<Response>((resolve) => { answer = resolve; }) });
    expect(await screen.findByRole("status", { name: "Loading" })).toBeInTheDocument();
    expect(screen.queryByRole("heading", { name: "Copy mail from where to where?" })).not.toBeInTheDocument();
    answer(json(200, providers));
    expect(await screen.findAllByRole("radio")).toHaveLength(2);
  });

  it("does not guess when the providers cannot be read", async () => {
    let answer = () => refusal(500, "INTERNAL", "Something went wrong on the server.");
    await openStep("from-to", {}, { "GET /providers": () => answer() });
    expect(await screen.findByRole("alert")).toHaveTextContent("Something went wrong on the server.");
    expect(screen.queryByRole("radio")).not.toBeInTheDocument();
    answer = () => json(200, providers);
    await userEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findAllByRole("radio")).toHaveLength(2);
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });
});
