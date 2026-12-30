// Download jobs, polled from the server.

import { api } from "../lib/api.ts";
import { smoothRate, type Sample } from "../lib/speed.ts";
import type { Job } from "../lib/types.ts";
import { library } from "./library.svelte.ts";

const POLL_MS = 1500;
const ACTIVE = ["queued", "downloading", "retrying"];

export const isActive = (job: Job) => ACTIVE.includes(job.status);

export interface Wanted {
  /** The branch to follow. */
  revision?: string;
  /** An exact commit, which pins the model to it. */
  commit?: string;
  /** Keep the version this replaces? */
  keep?: boolean;
}

class Downloads {
  jobs = $state.raw<Job[]>([]);
  /** Bytes per second, by job id. */
  rates = $state.raw<Record<string, number>>({});
  activeCount = $derived(this.jobs.filter(isActive).length);

  private samples = new Map<string, Sample>();
  private latestPoll = 0;

  /** Keep the list up to date while the page is visible. Returns how to stop. */
  watch() {
    const poll = () => { if (!document.hidden) void this.poll(); };
    poll();
    const timer = setInterval(poll, POLL_MS);
    document.addEventListener("visibilitychange", poll);
    return () => {
      clearInterval(timer);
      document.removeEventListener("visibilitychange", poll);
    };
  }

  async poll() {
    const poll = ++this.latestPoll;
    let jobs: Job[];
    try {
      jobs = await api.get<Job[]>("/api/downloads");
    } catch {
      return; // server briefly unreachable; try again next time
    }
    if (poll < this.latestPoll) return;
    const before = this.activeCount;
    this.jobs = jobs;
    this.measure(jobs);
    if (this.activeCount < before) void library.load(); // something finished
  }

  private measure(jobs: Job[]) {
    const now = Date.now();
    const rates: Record<string, number> = {};
    for (const job of jobs) {
      if (job.status !== "downloading") {
        this.samples.delete(job.id);
        continue;
      }
      const sample = smoothRate(this.samples.get(job.id), job.done_bytes, now);
      this.samples.set(job.id, sample);
      rates[job.id] = sample.rate;
    }
    this.rates = rates;
  }

  async start(repoId: string, include: string[] | null, version: Wanted = {}) {
    const job = await api.post<Job>("/api/downloads", { repo_id: repoId, include, ...version });
    library.forget(job.name);
    void library.load();
    await this.poll();
  }

  async stop(job: Job) {
    await api.delete(`/api/downloads/${job.id}`);
    await this.poll();
  }

  async clearFinished() {
    await api.post("/api/downloads/clear");
    await this.poll();
  }
}

export const downloads = new Downloads();
