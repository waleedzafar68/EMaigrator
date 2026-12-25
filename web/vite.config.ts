/// <reference types="vitest/config" />
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import path from "node:path";

export default defineConfig({
  plugins: [react(), tailwindcss()],
  resolve: {
    alias: { "@": path.resolve(__dirname, "./src") },
  },
  server: {
    // Without changeOrigin: the CSRF check of the server compares Origin with Host.
    proxy: {
      "/api": { target: "http://127.0.0.1:8080" },
      "/health": { target: "http://127.0.0.1:8080" },
    },
  },
  test: {
    environment: "jsdom",
    globals: true,
    setupFiles: ["./vitest.setup.ts"],
    exclude: ["**/node_modules/**", "**/dist/**", "e2e/**"],
    environmentOptions: {
      jsdom: {
        url: "http://localhost",
      },
    },
  },
});
