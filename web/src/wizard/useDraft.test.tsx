import { act, renderHook, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useDraft } from "./useDraft";
import * as api from "../api/migrations";
import { aMigration } from "../test/fixtures";

const dto = aMigration({ id: "m1" });

describe("useDraft", () => {
  beforeEach(() => {
    vi.spyOn(api, "getMigration").mockResolvedValue(dto);
    vi.spyOn(api, "setEndpoints").mockResolvedValue({ ...dto, from: "imap", to: "graph", wizardStep: 3 });
  });
  afterEach(() => vi.restoreAllMocks());

  it("loads the migration by id", async () => {
    const { result } = renderHook(() => useDraft("m1"));
    await waitFor(() => expect(result.current.migration?.id).toBe("m1"));
  });

  it("saves endpoints and advances the step", async () => {
    const { result } = renderHook(() => useDraft("m1"));
    await waitFor(() => expect(result.current.migration).not.toBeNull());
    await act(async () => { await result.current.saveEndpoints("imap", "graph"); });
    expect(api.setEndpoints).toHaveBeenCalledWith("m1", { from: "imap", to: "graph" });
    expect(result.current.migration?.wizardStep).toBe(3);
  });
});
