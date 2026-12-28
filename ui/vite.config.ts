import { svelte } from "@sveltejs/vite-plugin-svelte";
import { defineConfig } from "vitest/config";

export default defineConfig({
  // The server has the page at / and everything else under /static/.
  base: "/static/",
  plugins: [svelte()],
  // Keep fonts as files: the Content Security Policy doesn't allow data: fonts.
  build: { assetsInlineLimit: 0 },
  // `npm run dev` serves the UI and passes API calls to a running Hoard.
  server: { proxy: { "/api": process.env.HOARD_URL ?? "http://127.0.0.1:8080" } },
  test: { include: ["src/**/*.test.ts"] },
});
