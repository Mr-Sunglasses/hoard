import { readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test as base, expect, type Page } from "@playwright/test";
import { HUB_PORT } from "../playwright.config.ts";

/** Every test also checks that the browser had nothing to complain about, such as a blocked inline style. */
const test = base.extend<{ allowedErrors: RegExp | null }>({
  allowedErrors: [null, { option: true }],
  page: async ({ page, allowedErrors }, use) => {
    const errors: string[] = [];
    page.on("console", (message) => { if (["error", "warning"].includes(message.type())) errors.push(message.text()); });
    page.on("pageerror", (error) => errors.push(String(error)));
    await use(page);
    expect(errors.filter((e) => !allowedErrors?.test(e))).toEqual([]);
  },
});

const tab = (page: Page, name: string) => page.getByRole("navigation").getByRole("button", { name }).click();
const row = (page: Page, name: string) => page.locator(".item:visible", { hasText: name });
const panel = (page: Page) => page.getByRole("dialog");

async function openModel(page: Page, name: string) {
  await page.goto("/#browse");
  await row(page, name).click();
  await expect(panel(page).getByRole("button", { name: "Add to hoard" })).toBeVisible();
}

async function download(page: Page, name: string) {
  await openModel(page, name);
  await panel(page).getByRole("button", { name: "Add to hoard" }).click();
  await expect(panel(page)).toHaveCount(0);
  await tab(page, "Downloads");
}

test("an empty shelf leads to Browse", async ({ page }) => {
  await page.goto("/");
  await expect(page.getByText("The shelf is empty")).toBeVisible();
  await page.getByRole("button", { name: "Browse models" }).click();
  await expect(page).toHaveURL(/#browse$/);
  await expect(page.getByText("trending on Hugging Face →")).toBeVisible();
  await expect(row(page, "tiny")).toContainText("4.6k");
});

test("the missing-password warning can be hidden for good", async ({ page }) => {
  await page.goto("/");
  await page.getByRole("button", { name: "Hide" }).click();
  await expect(page.getByText("No password set.")).toHaveCount(0);
  await page.reload();
  await expect(page.getByText("models on the shelf")).toBeVisible();
  await expect(page.getByText("No password set.")).toHaveCount(0);
});

test("pick files", async ({ page }) => {
  await openModel(page, "chat-GGUF");
  const ticked = () => panel(page).locator("label:has(:checked) .path").allTextContents();
  expect(await ticked()).toEqual(["chat-Q4_K_M.gguf", "README.md"]);
  await expect(panel(page).getByText("2 of 4 files")).toBeVisible();

  await panel(page).getByRole("button", { name: "Q8_0" }).click();
  expect(await ticked()).toEqual(["chat-Q8_0.gguf", "README.md"]);
  await panel(page).getByLabel("Pattern").fill("*q2*");
  expect(await ticked()).toEqual(["chat-Q2_K.gguf", "README.md"]);
  await panel(page).getByText("chat-Q2_K.gguf").click();
  // The model card always comes along, but isn't worth a download by itself.
  await expect(panel(page).getByRole("checkbox", { name: "README.md always saved" })).toBeDisabled();
  expect(await ticked()).toEqual(["README.md"]);
  await expect(panel(page).getByRole("button", { name: "Add to hoard" })).toBeDisabled();
});

test("download, check, repair and delete a model", async ({ page }) => {
  await openModel(page, "tiny");
  await expect(panel(page)).toContainText("security scan flagged a file");
  await expect(panel(page)).toContainText("Only safetensors is ticked");
  await expect(panel(page).getByText("Some ticked files use pickle")).toHaveCount(0);
  await panel(page).getByRole("button", { name: "everything" }).click();
  await expect(panel(page).getByText("Some ticked files use pickle")).toBeVisible();
  await panel(page).getByRole("button", { name: "Add to hoard" }).click();
  await tab(page, "Downloads");
  await expect(row(page, "tiny")).toContainText("saved");

  await tab(page, "Library");
  const model = row(page, "tiny");
  await model.getByRole("button", { name: "acme / tiny" }).click();
  await model.getByRole("button", { name: "Check files" }).click();
  await expect(model).toContainText("All 4 files match Hugging Face.");

  // The command shown for other computers leads to the real files.
  const command = await model.getByText("hf download").textContent();
  const [, endpoint] = command!.match(/^HF_ENDPOINT=(\S+) hf download acme\/tiny$/)!;
  const config = await page.request.get(`${endpoint}/acme/tiny/resolve/main/config.json`);
  expect(await config.text()).toBe("{}");

  const weights = join(process.env.HOARD_E2E_DIR!, "models/acme__tiny/model.safetensors");
  const good = readFileSync(weights);
  const damaged = Buffer.from(good);
  damaged[1000]! ^= 1;
  writeFileSync(weights, damaged);
  rmSync(weights.replace("model.safetensors", "config.json"));
  await model.getByRole("button", { name: "Check again" }).click();
  await expect(model.getByRole("listitem")).toHaveText(["config.json: missing", "model.safetensors: changed or corrupted"]);
  await model.getByRole("button", { name: "Download them again" }).click();
  await expect.poll(() => readFileSync(weights).equals(good)).toBe(true);
  // The list reloads by itself, still open, and the old result is gone.
  await model.getByRole("button", { name: "Check files" }).click();
  await expect(model).toContainText("All 4 files match Hugging Face.");

  await model.getByTitle("Check for update").click();
  await expect(model).toContainText("up to date");

  await model.getByTitle("Delete").click();
  const question = page.getByRole("alertdialog");
  await expect(question).toContainText("acme/tiny (5.0 MB) will be deleted");
  await expect(question.getByRole("button", { name: "Never mind" })).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(question).toHaveCount(0);
  await expect(model).toBeVisible();
  await model.getByTitle("Delete").click();
  await question.getByRole("button", { name: "Delete it" }).click();
  await expect(model).toHaveCount(0);
});

test("an update keeps the old version, and a removed model is flagged", async ({ page, request }) => {
  const hub = (action: string) => request.get(`http://127.0.0.1:${HUB_PORT}/_test/${action}`);
  await download(page, "diary");
  await expect(row(page, "diary")).toContainText("saved");
  await tab(page, "Library");
  const diary = row(page, "diary");
  await expect(diary.getByText("old version")).toHaveCount(0);

  await hub("publish");
  await diary.getByTitle("Check for update").click();
  await expect(diary).toContainText("update available!");
  await page.reload(); // still known
  await expect(diary).toContainText("update available!");
  await diary.getByRole("button", { name: "Update" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("from 1111111 to 2222222. 2.0 MB to download.");
  await expect(dialog.locator(".change", { hasText: "old.json" })).toContainText("removed");
  await expect(dialog.getByRole("checkbox")).toBeChecked();
  await dialog.getByRole("button", { name: "Update now" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(diary).toContainText("1 old version (+2.0 MB)");
  await expect(diary.getByText("update available!")).toHaveCount(0);

  await diary.getByRole("button", { name: "acme / diary" }).click();
  await expect(diary.getByText("old.json")).toHaveCount(0);
  await expect(diary.locator(".version")).toContainText("1111111");
  await expect(diary.locator(".version")).toContainText("deleting it frees 2.0 MB");
  await diary.getByRole("button", { name: "Go back to this" }).click();
  const question = page.getByRole("alertdialog");
  await expect(question).toContainText("The one you have now is kept");
  await question.getByRole("button", { name: "Bring it back" }).click();
  await expect(diary.getByText("old.json")).toBeVisible();
  await expect(diary.locator(".version")).toContainText("2222222");
  await expect(diary).toContainText("update available!");

  await hub("remove");
  await page.getByTitle("Check for updates").click();
  await expect(page.locator(".toast", { hasText: "1 model is no longer on Hugging Face" })).toBeVisible();
  await expect(diary).toContainText("gone from Hugging Face");
  await expect(diary.getByRole("button", { name: "Update", exact: true })).toHaveCount(0);
  await diary.getByTitle("Delete", { exact: true }).click();
  await expect(question).toContainText("with 1 old version) will be deleted");
  await expect(question).toContainText("you may not get it back");
  await page.keyboard.press("Escape");

  await hub("bring-back");
  await diary.getByTitle("Check for update").click();
  await expect(diary.getByText("gone from Hugging Face")).toHaveCount(0);

  await diary.getByTitle("Delete this version").click();
  await question.getByRole("button", { name: "Delete it" }).click();
  await expect(diary.locator(".version")).toHaveCount(0);
  await diary.getByTitle("Delete", { exact: true }).click();
  await question.getByRole("button", { name: "Delete it" }).click();
  await expect(diary).toHaveCount(0);
});

test("pick an older version, pin it, write a note, and replace it", async ({ page }) => {
  await openModel(page, "atlas");
  const panelBody = panel(page);
  await expect(panelBody).toContainText("newest version 3333333");
  await panelBody.getByRole("button", { name: "Other versions" }).click();
  await panelBody.getByLabel("Version").selectOption({ value: "1".repeat(40) });
  await expect(panelBody).toContainText("The version you picked will be pinned");
  await panelBody.getByRole("button", { name: "Add to hoard" }).click();
  await expect(panelBody).toHaveCount(0);

  await tab(page, "Library");
  const atlas = row(page, "atlas");
  await expect(atlas).toContainText("pinned");
  await atlas.getByTitle("Check for update").click();
  await expect(atlas.getByTitle("There's a newer version on Hugging Face")).toBeVisible();
  await expect(atlas.getByRole("button", { name: "Update", exact: true })).toHaveCount(0);

  // The panel doesn't replace it either, but offers the pinned version.
  await openModel(page, "atlas");
  await expect(panelBody.getByRole("button", { name: "Add to hoard" })).toBeDisabled();
  await panelBody.getByRole("button", { name: "Show 1111111" }).click();
  await expect(panelBody).toContainText("Already on your shelf");
  await expect(panelBody.getByRole("button", { name: "Add to hoard" })).toBeEnabled();
  await page.keyboard.press("Escape");

  await tab(page, "Library");
  await atlas.getByRole("button", { name: "acme / atlas" }).click();
  await atlas.getByTitle("Write a note").click();
  await atlas.getByLabel("Note").fill("works with my LoRA");
  await page.keyboard.press("Enter");
  await expect(atlas.locator(".row-note")).toHaveText("works with my LoRA");
  await atlas.getByTitle("Unpin this version").click();
  await atlas.getByRole("button", { name: "Update", exact: true }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("Edition 3");
  await expect(dialog.locator(".change", { hasText: "model.safetensors" })).toContainText("1.0 MB → 3.0 MB");
  await dialog.getByRole("checkbox").uncheck();
  await expect(dialog).toContainText("It will be replaced for good");
  await dialog.getByRole("button", { name: "Update now" }).click();

  await expect(atlas.locator(".current-version")).toContainText("3333333");
  await expect(atlas.locator(".row-note")).toHaveCount(0);
  await expect(atlas.locator(".version")).toHaveCount(0);
  await expect(atlas.getByText("old version")).toHaveCount(0);

  await atlas.getByTitle("Delete", { exact: true }).click();
  await page.getByRole("alertdialog").getByRole("button", { name: "Delete it" }).click();
  await expect(atlas).toHaveCount(0);
});

test("downloads queue up, stop and resume", async ({ page }) => {
  await download(page, "slow");
  const slow = row(page, "slow");
  await expect(slow).toContainText(/\d+(\.\d)? [KM]B\/s/);
  await download(page, "chat-GGUF");
  await expect(row(page, "chat-GGUF")).toContainText("waiting for a free slot");
  await expect(page.getByRole("navigation")).toContainText("Downloads2");

  await slow.getByRole("button", { name: "Stop" }).click();
  await expect(slow).toContainText("stopped");
  await expect(row(page, "chat-GGUF")).toContainText("saved");
  await tab(page, "Library");
  await expect(slow).toContainText("unfinished");
  await expect(slow).toContainText(/MB part-downloaded/);
  await slow.getByRole("button", { name: "Resume" }).click();
  await expect(slow).toContainText("downloading…");
  await expect(slow.getByTitle("Delete")).toBeDisabled();
  // Finishing refreshes the library by itself.
  await expect(slow.getByText("downloading…")).toHaveCount(0, { timeout: 15_000 });
  await expect(slow).toContainText("8.0 MB");
  await expect(slow.getByText("unfinished")).toHaveCount(0);

  await page.getByLabel("Filter your models").fill("CHAT");
  await expect(slow).toHaveCount(0);
  await page.getByLabel("Filter your models").fill("nothing like it");
  await expect(page.getByText("Nothing matches")).toBeVisible();

  await tab(page, "Browse");
  await expect(row(page, "slow")).toContainText("on your shelf");
  await tab(page, "Downloads");
  await page.getByRole("button", { name: "Clear finished" }).click();
  await expect(page.getByText("Nothing downloading")).toBeVisible();
});

test("the keyboard is enough", async ({ page }) => {
  await page.goto("/#browse");
  const name = page.getByRole("button", { name: "acme / tiny" });
  await expect(name).toBeVisible();
  await page.keyboard.press("/");
  await expect(page.getByLabel("Search models")).toBeFocused();
  await name.focus();
  await page.keyboard.press("Enter");
  await expect(panel(page)).toBeFocused();
  await expect(panel(page).getByRole("button", { name: "Add to hoard" })).toBeVisible();
  // Tab stays inside the panel.
  for (let i = 0; i < 25; i++) await page.keyboard.press("Tab");
  expect(await page.evaluate(() => document.querySelector(".page")!.contains(document.activeElement))).toBe(false);
  await page.keyboard.press("Escape");
  await expect(panel(page)).toHaveCount(0);
  await expect(name).toBeFocused();
});

test.describe("when things go wrong", () => {
  test.use({ allowedErrors: /Failed to load resource/ });

  test("an outage and unknown repos are explained", async ({ page }) => {
    await page.goto("/#browse");
    await page.getByLabel("Search models").fill("outage");
    await expect(page.getByRole("alert")).toContainText("Hugging Face");
    await page.getByLabel("Search models").fill("nobody/nothing");
    await expect(row(page, "nothing")).toContainText("open by repo id");
    await expect(page.getByText("1 result for “nobody/nothing”")).toBeVisible();
    await row(page, "nothing").click();
    await expect(panel(page).getByRole("alert")).toContainText("Model not found");
  });

  test("a token is checked before it's saved", async ({ page }) => {
    await openModel(page, "gated");
    await panel(page).getByRole("button", { name: "Add token" }).click();
    const settings = page.getByRole("dialog", { name: "Hugging Face token" });
    await expect(settings.getByLabel("Token", { exact: true })).toBeFocused();
    await settings.getByLabel("Token", { exact: true }).fill(`hf_${"bad".repeat(8)}`);
    await page.keyboard.press("Enter");
    await expect(page.locator(".toast.error")).toBeVisible();
    await settings.getByLabel("Token", { exact: true }).fill(`hf_${"good".repeat(6)}`);
    await settings.getByRole("button", { name: "Check & save" }).click();
    await expect(settings).toContainText("Signed in as ada");
    await expect(settings).toContainText("This token has write access");
    await page.keyboard.press("Escape");
    // Only the dialog closed; the panel behind it knows about the token.
    await expect(settings).toHaveCount(0);
    await expect(panel(page)).toContainText("Your token (ada) will be used.");
    await page.keyboard.press("Escape");
    await page.getByTitle("Settings").click();
    await settings.getByRole("button", { name: "Remove" }).click();
    await expect(settings).toContainText("No token yet");
  });
});

test("a program on another computer fetches a model through Hoard, which then updates by itself", async ({ page, baseURL }) => {
  const answer = await fetch(`${baseURL}/acme/tiny/resolve/main/config.json`);
  expect(await answer.text()).toBe("{}");
  await page.goto("/#downloads");
  const job = page.locator(".item:visible", { hasText: "tiny" }).first();
  await expect(job).toContainText("asked for by a program");
  await expect(job).toContainText("waiting for more files");
  await expect(job).toContainText("saved", { timeout: 15_000 });

  // The test server doesn't look for updates by itself (CHECK_EVERY_HOURS=0); pretend it does.
  await tab(page, "Library");
  const model = row(page, "tiny");
  await model.getByRole("button", { name: "acme / tiny" }).click();
  await expect(model.getByLabel("Update by itself")).toBeDisabled();
  await page.route("**/api/library", async (route) => {
    const response = await route.fetch();
    await route.fulfill({ response, json: { ...(await response.json()), checks_daily: true } });
  });
  await page.reload();
  await model.getByRole("button", { name: "acme / tiny" }).click();
  await model.getByLabel("Update by itself").check();
  await expect(model).toContainText("updates itself");
  await model.getByLabel("Update by itself").uncheck();
  await expect(model.getByText("updates itself")).toHaveCount(0);

  await model.getByTitle("Delete", { exact: true }).click();
  await page.getByRole("alertdialog").getByRole("button", { name: "Delete it" }).click();
  await expect(model).toHaveCount(0);
});

test("a test notification", async ({ page }) => {
  await page.goto("/");
  await page.getByTitle("Settings").click();
  const settings = page.getByRole("dialog", { name: "Hugging Face token" });
  await expect(settings).toContainText("Going to a webhook at 127.0.0.1");
  await settings.getByRole("button", { name: "Send a test" }).click();
  await expect(page.getByText("Test message sent")).toBeVisible();
  const message = await (await fetch(`http://127.0.0.1:${HUB_PORT}/_test/message`)).json();
  expect(message.event).toBe("test");
});

test("the theme is remembered, and applied before the page shows", async ({ page }) => {
  await page.emulateMedia({ colorScheme: "light" });
  await page.goto("/");
  await page.getByTitle("Paper / chalkboard").click();
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  await page.goto("/", { waitUntil: "commit" });
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
});

test("a phone screen has no sideways scrolling", async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 740 });
  for (const name of ["library", "browse", "downloads"]) {
    await page.goto(`/#${name}`);
    await expect(page.locator("section:visible")).toBeVisible();
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(360);
  }
});
