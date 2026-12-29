import { useCallback, useEffect, useRef, useState } from "react";
import type { ApiError } from "../api/client";
import type { PageOf } from "../api/types";

const REST = 5_000;

/**
 * Rows that are read by REST and changed by the stream. Neither carries a time, so this keeps the order: what the stream
 * told during a read is newer than its answer, and an answer that a later one has overtaken is dropped.
 */
export function useRows<T extends { id: string }>(ask: () => Promise<PageOf<T>>, first: PageOf<T> | null = null) {
  const [page, setPage] = useState(first);
  const [error, setError] = useState<ApiError | null>(null);
  const [isDoubted, setIsDoubted] = useState(false);
  const own = useRef({
    isHere: false,
    /** What the stream told, for each answer that is under way. */
    told: new Set<Map<string, Partial<T>>>(),
    /** Numbers of reads: the last one that went out, and the last one that was taken. */
    asked: 0,
    taken: 0,
    /** The first read that ends the doubt. */
    renewed: 0,
    rest: undefined as ReturnType<typeof setTimeout> | undefined,
    isDue: false,
  });

  useEffect(() => {
    const me = own.current;
    me.isHere = true;
    return () => {
      me.isHere = false;
      clearTimeout(me.rest);
      me.rest = undefined;
    };
  }, []);

  const tell = useCallback((changes: [string, Partial<T>][]) => {
    for (const told of own.current.told) for (const [id, next] of changes) told.set(id, { ...told.get(id), ...next } as Partial<T>);
    const all = new Map(changes);
    setPage((last) => last && { ...last, items: last.items.map((row) => (all.has(row.id) ? { ...row, ...all.get(row.id) } : row)) });
  }, []);

  /** The answer, with what the stream told while it was under way. */
  const watch = useCallback(async (answer: Promise<PageOf<T>>) => {
    const told = new Map<string, Partial<T>>();
    own.current.told.add(told);
    try {
      const { items, nextAfter } = await answer;
      return { items: items.map((row) => ({ ...row, ...told.get(row.id) })), nextAfter };
    } finally {
      own.current.told.delete(told);
    }
  }, []);

  const read = useCallback(async function read() {
    const me = own.current;
    const number = ++me.asked;
    me.isDue = false;
    clearTimeout(me.rest);
    me.rest = setTimeout(() => {
      me.rest = undefined;
      if (me.isDue) void read();
    }, REST);
    try {
      const next = await watch(ask());
      if (!me.isHere || number < me.taken) return;
      me.taken = number;
      setError(null);
      if (number >= me.renewed) setIsDoubted(false);
      setPage((last) => {
        const end = next.items.at(-1)?.id ?? "";
        const older = next.nextAfter && last ? last.items.filter((row) => row.id < end) : [];
        return older.length ? { items: [...next.items, ...older], nextAfter: last!.nextAfter } : next;
      });
    } catch (failure) {
      if (me.isHere && number > me.taken) setError(failure as ApiError);
    }
  }, [ask, watch]);

  /** Reads now, and doubts the rows until an answer is there that was asked for from now on. */
  const renew = useCallback(() => {
    own.current.renewed = own.current.asked + 1;
    setIsDoubted(true);
    void read();
  }, [read]);

  /** At most one read in 5 s. The last wish always leads to one. */
  const readSoon = useCallback(() => {
    if (own.current.rest) own.current.isDue = true;
    else void read();
  }, [read]);

  /** The answer to an action. Every read until now is older. */
  const take = useCallback((next: PageOf<T>) => {
    own.current.taken = ++own.current.asked;
    setIsDoubted(false);
    setPage(next);
  }, []);

  const append = useCallback((next: PageOf<T>) => setPage((last) => {
    const known = new Set(last?.items.map((row) => row.id));
    return { items: [...(last?.items ?? []), ...next.items.filter((row) => !known.has(row.id))], nextAfter: next.nextAfter };
  }), []);

  return { page, error, isDoubted, tell, watch, read, renew, readSoon, take, append };
}
