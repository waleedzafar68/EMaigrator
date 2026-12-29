import { act, renderHook } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import type { PageOf } from "../api/types";
import { useRows } from "./useRows";

describe("useRows", () => {
  it("doubts its rows until an answer is there that was asked for after the doubt", async () => {
    const answers: ((page: PageOf<{ id: string; name: string }>) => void)[] = [];
    const ask = () => new Promise<PageOf<{ id: string; name: string }>>((resolve) => { answers.push(resolve); });
    const { result } = renderHook(() => useRows(ask));
    const answer = (nr: number, name: string) => act(async () => answers[nr]({ items: [{ id: "1", name }], nextAfter: null }));
    act(() => { void result.current.read(); });
    act(() => result.current.renew());
    expect(result.current.isDoubted).toBe(true);
    await answer(0, "old");
    expect(result.current.isDoubted).toBe(true);
    await answer(1, "new");
    expect(result.current.isDoubted).toBe(false);
    expect(result.current.page!.items[0].name).toBe("new");
  });
});
