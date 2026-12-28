// The models on the shelf, and what we know about each: updates and file checks.

import { api, errorText } from "../lib/api.ts";
import type { Disk, FileCheck, FileEntry, Model, Shelf, UpdateInfo } from "../lib/types.ts";
import { downloads } from "./downloads.svelte.ts";

export type Update = "checking" | "available" | "current" | { error: string };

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
  /** By folder name. */
  updates = $state<Record<string, Update>>({});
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
    this.updates[name] = "checking";
    try {
      const info = await api.get<UpdateInfo>(url(name, "/check"));
      this.updates[name] = info.update_available ? "available" : "current";
    } catch (error) {
      this.updates[name] = { error: errorText(error) };
    }
  }

  /** Returns how many models have an update, and how many couldn't be checked. */
  async checkAll() {
    const names = this.models.filter((m) => m.managed && !m.incomplete).map((m) => m.name);
    for (const name of names) await this.checkForUpdate(name);
    const results = names.map((name) => this.updates[name]);
    return {
      available: results.filter((r) => r === "available").length,
      failed: results.filter((r) => typeof r === "object").length,
    };
  }

  /** Fetch the newest version, or the rest of an unfinished download. */
  async update(name: string) {
    await api.post(url(name, "/update"));
    this.filesWillChange(name);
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

  // ---------- changes ----------

  async delete(name: string) {
    await api.delete(url(name));
    this.forget(name);
    await this.load();
  }

  /** What we found out about a model no longer holds. */
  forget(name: string) {
    delete this.updates[name];
    delete this.checks[name];
  }

  private filesWillChange(name: string) {
    this.forget(name);
    void downloads.poll();
    void this.load();
  }
}

export const library = new Library();
