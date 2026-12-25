import { act, render, renderHook, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ApiError } from "../api/client";
import { useAction } from "./useAction";

describe("useAction", () => {
  afterEach(() => vi.restoreAllMocks());

  it("does the work of a double click once", async () => {
    let finish = () => {};
    const work = vi.fn(() => new Promise<void>((resolve) => { finish = resolve; }));
    function Save() {
      const { run, busy } = useAction();
      return <button type="button" onClick={() => void run(work)}>{busy ? "Saving" : "Save"}</button>;
    }
    render(<Save />);
    await userEvent.dblClick(screen.getByRole("button"));
    expect(work).toHaveBeenCalledOnce();
    expect(screen.getByRole("button")).toHaveTextContent("Saving");
    await act(async () => finish());
    expect(screen.getByRole("button")).toHaveTextContent(/^Save$/);
    await userEvent.click(screen.getByRole("button"));
    expect(work).toHaveBeenCalledTimes(2);
  });

  it("keeps the error until the next try or clear()", async () => {
    const refused = new ApiError(409, "This job is Completed.");
    const { result } = renderHook(() => useAction());
    await act(() => result.current.run(() => Promise.reject(refused)));
    expect(result.current).toMatchObject({ busy: false, error: refused });
    act(() => result.current.clear());
    expect(result.current.error).toBeNull();

    await act(() => result.current.run(() => Promise.reject(refused)));
    await act(() => result.current.run(() => Promise.resolve()));
    expect(result.current.error).toBeNull();
  });

  it("shows a failure that does not come from the server, and logs it", async () => {
    const log = vi.spyOn(console, "error").mockImplementation(() => {});
    const { result } = renderHook(() => useAction());
    const mistake = new TypeError("x is undefined");
    await act(() => result.current.run(() => { throw mistake; }));
    expect(result.current.busy).toBe(false);
    expect(result.current.error?.message).toBe("Something went wrong. Please try again.");
    expect(log).toHaveBeenCalledWith(mistake);
  });
});
