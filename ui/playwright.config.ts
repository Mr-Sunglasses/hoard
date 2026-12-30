// Browser tests: the real server and the built UI, against a fake Hugging Face (e2e/hub.ts).
// Needs `npm run build` and `cargo build` first.
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { defineConfig } from "@playwright/test";

export const HUB_PORT = 8391;
const PORT = 8392;

// Every run starts with an empty shelf. (The config is loaded again in each worker.)
process.env.HOARD_E2E_DIR ??= mkdtempSync(join(tmpdir(), "hoard-e2e-"));
const dir = process.env.HOARD_E2E_DIR;

export default defineConfig({
  testDir: "e2e",
  workers: 1, // the tests share one server
  forbidOnly: !!process.env.CI,
  use: {
    baseURL: `http://127.0.0.1:${PORT}`,
    trace: "retain-on-failure",
    // Another Chromium than the one `npx playwright install` gets, if you like.
    launchOptions: { executablePath: process.env.CHROMIUM },
  },
  webServer: [
    { command: "node e2e/hub.ts", env: { PORT: String(HUB_PORT) }, port: HUB_PORT },
    {
      command: process.env.HOARD_BIN ?? "../target/debug/hoard",
      env: {
        LISTEN: `127.0.0.1:${PORT}`,
        HF_ENDPOINT: `http://127.0.0.1:${HUB_PORT}`,
        MODELS_DIR: join(dir, "models"),
        CONFIG_DIR: join(dir, "config"),
        MIN_FREE_GB: "0",
        MAX_PARALLEL_DOWNLOADS: "1",
        CHECK_EVERY_HOURS: "0",
        FETCH_MISSING: "true",
        NOTIFY_URL: `http://127.0.0.1:${HUB_PORT}/hook/secret`,
      },
      url: `http://127.0.0.1:${PORT}/healthz`,
    },
  ],
});
