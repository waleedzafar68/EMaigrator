import { act, render, renderHook, screen } from "@testing-library/react";
import { StrictMode } from "react";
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

  it("keeps the error until the next try, or until the server is reached again", async () => {
    const refused = new ApiError(409, "This job is Completed.");
    const { result } = renderHook(() => useAction());
    await act(() => result.current.run(() => Promise.reject(new ApiError(0, "The server cannot be reached."))));
    act(() => result.current.reached());
    expect(result.current.error).toBeNull();

    await act(() => result.current.run(() => Promise.reject(refused)));
    act(() => result.current.reached());
    expect(result.current).toMatchObject({ busy: false, error: refused });

    await act(() => result.current.run(() => Promise.reject(refused)));
    await act(() => result.current.run(() => Promise.resolve()));
    expect(result.current.error).toBeNull();
  });

  it("hands the answer to `done`, but not of a failure, and not when the page was left", async () => {
    const done = vi.fn();
    const { result, unmount } = renderHook(() => useAction(), { wrapper: StrictMode });
    await act(() => result.current.run(() => Promise.resolve("m1"), done));
    expect(done.mock.calls).toEqual([["m1"]]);
    await act(() => result.current.run(() => Promise.reject(new ApiError(409, "No.")), done));

    let finish: (id: string) => void = () => {};
    const work = result.current.run(() => new Promise<string>((resolve) => { finish = resolve; }), done);
    unmount();
    finish("m2");
    await work;
    expect(done).toHaveBeenCalledOnce();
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
