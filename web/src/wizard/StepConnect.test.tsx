import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { StepConnect } from "./StepConnect";
import * as api from "../api/migrations";
import { ApiError } from "../api/client";
import { aMigration } from "../test/fixtures";

const nav = vi.fn();
vi.mock("react-router-dom", () => ({
  useNavigate: () => nav,
  useParams: () => ({ side: "from" }),
  useOutletContext: () => ({ migration: { id: "m1", from: "imap", to: "graph" } }),
}));

describe("StepConnect (IMAP from / WorkMail)", () => {
  afterEach(() => vi.restoreAllMocks());

  it("shows the region dropdown and a server host preview that tracks the region", async () => {
    render(<StepConnect />);
    expect(screen.getByLabelText(/region/i)).toBeInTheDocument();
    expect(screen.getByText(/imap\.mail\.us-east-1\.awsapps\.com/i)).toBeInTheDocument();
  });

  it("disables Continue until a test connection succeeds", async () => {
    vi.spyOn(api, "putConnection").mockResolvedValue(aMigration());
    vi.spyOn(api, "testConnection").mockResolvedValue({ ok: true, folderCount: 14, messageCount: 3201, error: null });
    render(<StepConnect />);
    expect(screen.getByRole("button", { name: /continue/i })).toBeDisabled();
    await userEvent.type(screen.getByLabelText(/username/i), "old@biz.com");
    await userEvent.type(screen.getByLabelText(/password/i), "app-pw");
    await userEvent.click(screen.getByRole("button", { name: /test connection/i }));
    expect(await screen.findByText(/found 14 folders, 3,?201 messages/i)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /continue/i })).toBeEnabled();
  });

  it("renders a catalog-driven error with expandable technical details on failure", async () => {
    vi.spyOn(api, "putConnection").mockResolvedValue(aMigration());
    vi.spyOn(api, "testConnection").mockResolvedValue({
      ok: false, folderCount: 0, messageCount: 0,
      error: { code: "IMAP_AUTH_FAILED", detail: "imap:AUTHENTICATIONFAILED", diagnosis: "", suggestion: "", helpUrl: null },
    });
    render(<StepConnect />);
    await userEvent.type(screen.getByLabelText(/username/i), "old@biz.com");
    await userEvent.type(screen.getByLabelText(/password/i), "wrong");
    await userEvent.click(screen.getByRole("button", { name: /test connection/i }));
    expect(await screen.findByRole("alert")).toBeInTheDocument();
    await userEvent.click(screen.getByText(/technical details/i));
    expect(screen.getByText(/AUTHENTICATIONFAILED/i)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /continue/i })).toBeDisabled();
  });

  it("says \"at least\" when the server could not count all in time", async () => {
    vi.spyOn(api, "putConnection").mockResolvedValue(aMigration());
    vi.spyOn(api, "testConnection").mockResolvedValue({ ok: true, folderCount: 1240, messageCount: null, error: null });
    render(<StepConnect />);
    await userEvent.click(screen.getByRole("button", { name: /test connection/i }));
    expect(await screen.findByText(/found at least 1,240 folders\./i)).toBeInTheDocument();
  });

  it("shows the server's own words when it refuses the settings", async () => {
    const fields = { "settings.host": ["This host is not allowed."] };
    vi.spyOn(api, "putConnection").mockRejectedValue(new ApiError(400, "Check the highlighted fields.", { fields }));
    render(<StepConnect />);
    await userEvent.click(screen.getByRole("button", { name: /test connection/i }));
    expect(await screen.findByRole("alert")).toHaveTextContent("This host is not allowed.");
    expect(screen.getByRole("alert")).not.toHaveTextContent("app password");
  });
});
