// The models on the shelf, and what we know about each: updates and file checks.

import { api, errorText } from "../lib/api.ts";
import type { Changes, Disk, FileCheck, FileEntry, Model, Shelf, Upstream, Version } from "../lib/types.ts";
import { downloads } from "./downloads.svelte.ts";

export type Update = "checking" | "gone" | "available" | "held" | "current" | { error: string };

const CHECK_POLL_MS = 1000;
const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const url = (name: string, action = "") => `/api/library/${encodeURIComponent(name)}${action}`;

export const isRunning = (check: FileCheck | undefined) => check?.status === "waiting" || check?.status === "running";

class Library {
  loaded = $state(false);
  error = $state("");
  models = $state.raw<Model[]>([]);
  disk = $state.raw<Disk | null>(null);
  dir = $state("");
  /** Folders the server can't write to. */
  problems = $state.raw<string[]>([]);
  /** Does an update keep the version it replaces, if nobody says otherwise? */
  keepsVersions = $state(true);
  fetchesMissing = $state(false);
  checksDaily = $state(true);
  /** Update checks made on this page, by folder name. What they found is in the model's `upstream`. */
  private asked = $state<Record<string, "checking" | "done" | { error: string }>>({});
  /** By folder name. */
  checks = $state<Record<string, FileCheck>>({});

  private latestLoad = 0;

  async load() {
    const load = ++this.latestLoad;
    try {
      const shelf = await api.get<Shelf>("/api/library");
      if (load !== this.latestLoad) return; // a newer answer is on its way
      this.models = shelf.models;
      this.disk = shelf.disk;
      this.dir = shelf.models_dir;
      this.problems = shelf.problems;
      this.keepsVersions = shelf.keep_versions !== 0;
      this.fetchesMissing = shelf.fetch_missing;
      this.checksDaily = shelf.checks_daily;
      this.error = "";
      this.loaded = true;
    } catch (error) {
      if (load === this.latestLoad) this.error = errorText(error);
    }
  }

  files(name: string) {
    return api.get<FileEntry[]>(url(name, "/files"));
  }

  // ---------- updates ----------

  async checkForUpdate(name: string) {
    this.asked[name] = "checking";
    try {
      const upstream = await api.get<Upstream>(url(name, "/check"));
      this.models = this.models.map((m) => (m.name === name ? { ...m, upstream } : m));
      this.asked[name] = "done";
    } catch (error) {
      this.asked[name] = { error: errorText(error) };
    }
  }

  /** What to show about updates. "Up to date" only after someone asked, or every row would say it. */
  updateOf(model: Model): Update | undefined {
    const asked = this.asked[model.name];
    if (asked && asked !== "done") return asked;
    if (model.upstream?.gone_since) return "gone";
    if (model.incomplete) return undefined;
    if (model.upstream?.update_available) return model.pinned ? "held" : "available";
    return asked && "current";
  }

  /** Returns how many models have an update, are gone from Hugging Face, or couldn't be checked. */
  async checkAll() {
    const names = this.models.filter((m) => m.managed && !m.incomplete).map((m) => m.name);
    for (const name of names) await this.checkForUpdate(name);
    const results = this.models.filter((m) => names.includes(m.name)).map((m) => this.updateOf(m));
    return {
      available: results.filter((r) => r === "available").length,
      gone: results.filter((r) => r === "gone").length,
      failed: results.filter((r) => typeof r === "object").length,
    };
  }

  /** What an update would change. */
  changes(name: string) {
    return api.get<Changes>(url(name, "/changes"));
  }

  /** Fetch the newest version, or the rest of an unfinished download. */
  async update(name: string, keep?: boolean) {
    await api.post(url(name, "/update"), { keep });
    this.filesWillChange(name);
  }

  async setAutoUpdate(name: string, on: boolean) {
    await api.put(url(name), { auto_update: on });
    await this.load();
  }

  // ---------- checking files ----------

  async checkFiles(name: string) {
    this.checks[name] = await api.post<FileCheck>(url(name, "/verify"));
    while (isRunning(this.checks[name])) {
      await sleep(CHECK_POLL_MS);
      // Forgotten meanwhile, because the model is being changed.
      if (!this.checks[name]) return;
      try {
        this.checks[name] = await api.get<FileCheck>(url(name, "/verify"));
      } catch (error) {
        this.checks[name] = { ...this.checks[name], status: "error", error: errorText(error) };
      }
    }
  }

  async repair(name: string) {
    await api.post(url(name, "/repair"));
    this.filesWillChange(name);
  }

  // ---------- versions ----------

  /** Pin a version, or write a note on it. */
  async annotate(name: string, sha: string, what: { pinned?: boolean; note?: string }) {
    await api.put(url(name, `/versions/${sha}`), what);
    await this.load();
  }

  versions(name: string) {
    return api.get<Version[]>(url(name, "/versions"));
  }

  async restoreVersion(name: string, sha: string) {
    await api.post(url(name, `/versions/${sha}/restore`));
    this.forget(name);
    await this.load();
  }

  async deleteVersion(name: string, sha: string) {
    await api.delete(url(name, `/versions/${sha}`));
    await this.load();
  }

  // ---------- changes ----------

  async delete(name: string) {
    await api.delete(url(name));
    this.forget(name);
    await this.load();
  }

  /** What we found out about a model no longer holds. */
  forget(name: string) {
    delete this.asked[name];
    delete this.checks[name];
  }

  private filesWillChange(name: string) {
    this.forget(name);
    void downloads.poll();
    void this.load();
  }
}

export const library = new Library();
