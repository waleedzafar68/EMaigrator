import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import * as api from "./migrations";
import { createMigration, listMigrations, setMode, testConnection } from "./migrations";

function jsonResponse(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json" } });
}

describe("migrations api", () => {
  let fetchMock: ReturnType<typeof vi.fn>;
  beforeEach(() => {
    fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);
  });
  afterEach(() => vi.restoreAllMocks());

  it("POSTs to /migrations to create a draft", async () => {
    fetchMock.mockResolvedValue(jsonResponse({ id: "m1", status: "Draft", wizardStep: 1 }));
    const dto = await createMigration();
    expect(dto.status).toBe("Draft");
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe("/api/v1/migrations");
    expect(init.method).toBe("POST");
  });

  it("lists migrations with every filter", async () => {
    fetchMock.mockImplementation(() =>
      Promise.resolve(jsonResponse({ items: [{ id: "m1", status: "Running" }], nextAfter: "m1" })),
    );
    const page = await listMigrations({ status: "Running", q: "work", after: "m0", limit: 50 });
    expect(page.nextAfter).toBe("m1");
    expect(fetchMock.mock.calls[0][0]).toBe("/api/v1/migrations?status=Running&q=work&after=m0&limit=50");
    await listMigrations();
    expect(fetchMock.mock.calls[1][0]).toBe("/api/v1/migrations");
  });

  it("PATCHes /migrations/{id}/mode with the chosen mode", async () => {
    fetchMock.mockResolvedValue(jsonResponse({ id: "m1", status: "Draft", wizardStep: 2, mode: "reconcile" }));
    const dto = await setMode("m1", "reconcile");
    expect(dto.mode).toBe("reconcile");
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe("/api/v1/migrations/m1/mode");
    expect(init.method).toBe("PATCH");
    expect(init.body).toBe(JSON.stringify({ mode: "reconcile" }));
  });

  it("POSTs the test-connection route for a side", async () => {
    fetchMock.mockResolvedValue(jsonResponse({ ok: true, folderCount: 14, messageCount: 3201 }));
    const r = await testConnection("m1", "from");
    expect(r.ok).toBe(true);
    expect(fetchMock.mock.calls[0][0]).toBe("/api/v1/migrations/m1/connection/from/test");
    expect(fetchMock.mock.calls[0][1].method).toBe("POST");
  });

  it("has every other route of the contract", async () => {
    fetchMock.mockImplementation(() => Promise.resolve(new Response(null, { status: 204 })));
    const form = new FormData();
    await api.putScope("m1", form);
    await api.getMailboxes("m1");
    await api.getAudit("m1", { failuresOnly: true, mailboxId: "b1", after: "7", limit: 500 });
    await api.deleteData("m1");
    expect(fetchMock.mock.calls.map(([url, init]) => [init.method ?? "GET", url])).toEqual([
      ["PUT", "/api/v1/migrations/m1/scope"],
      ["GET", "/api/v1/migrations/m1/mailboxes"],
      ["GET", "/api/v1/migrations/m1/audit?failuresOnly=true&mailboxId=b1&after=7&limit=500"],
      ["DELETE", "/api/v1/migrations/m1/data"],
    ]);
    expect(fetchMock.mock.calls[0][1].body).toBe(form);
  });

  it("keeps an id from the address bar inside its place", async () => {
    fetchMock.mockImplementation(() => Promise.resolve(new Response(null, { status: 204 })));
    await api.getMigration("../auth/logout?x=");
    expect(fetchMock.mock.calls[0][0]).toBe("/api/v1/migrations/..%2Fauth%2Flogout%3Fx%3D");
    expect(api.reportUrl("a/b", "csv")).toBe("/api/v1/migrations/a%2Fb/report?format=csv");
  });
});
