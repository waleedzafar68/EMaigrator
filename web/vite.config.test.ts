// @vitest-environment node
import { resolveConfig } from "vite";
import { expect, it } from "vitest";

it("g74_the_dev_server_sends_api_calls_to_the_server", async () => {
  // As `npm run dev` finds it: a vite.config.js that an old build left behind comes before the .ts file.
  const { server } = await resolveConfig({ root: import.meta.dirname }, "serve");
  for (const path of ["/api", "/health"]) {
    const proxy = server.proxy?.[path];
    expect(proxy).toMatchObject({ target: "http://127.0.0.1:8080" });
    // The CSRF check of the server compares Origin with Host.
    expect(proxy).not.toMatchObject({ changeOrigin: true });
    expect(proxy).not.toHaveProperty("rewrite"); // the server knows its routes by their whole path
  }
});
