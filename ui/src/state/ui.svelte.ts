// What's on screen: the tab, the theme, open overlays and toasts.

import { errorText, storage } from "../lib/api.ts";
import type { Model } from "../lib/types.ts";

export const TABS = ["library", "browse", "downloads"] as const;
export type Tab = (typeof TABS)[number];

export interface Question {
  title: string;
  /** Shown in bold at the start of the message. */
  subject: string;
  message: string;
  confirmLabel: string;
  /** Nothing is lost by saying yes. */
  safe?: boolean;
  answer: (yes: boolean) => void;
}

const TOAST_MS = 4000;
let lastToast = 0;

const tabFromUrl = () => TABS.find((tab) => location.hash === `#${tab}`);
const systemDark = matchMedia("(prefers-color-scheme: dark)");

class Ui {
  tab = $state<Tab>(tabFromUrl() ?? "library");
  // theme-init.js already applied the saved or system theme before first paint.
  theme = $state(document.documentElement.dataset.theme);
  toasts = $state<{ id: number; message: string; isError: boolean }[]>([]);

  /** Repo id of the open model panel. */
  panel = $state<string | null>(null);
  settingsOpen = $state(false);
  question = $state<Question | null>(null);
  /** The model whose update is being decided on. */
  updating = $state.raw<Model | null>(null);
  modalOpen = $derived(this.settingsOpen || this.question !== null || this.updating !== null);

  constructor() {
    // Follow the system until the user picks a theme themselves.
    systemDark.addEventListener("change", (event) => {
      if (!storage.get("theme")) this.setTheme(event.matches ? "dark" : "light");
    });
    addEventListener("hashchange", () => { this.tab = tabFromUrl() ?? this.tab; });
  }

  show(tab: Tab) {
    this.tab = tab;
    history.replaceState(null, "", `#${tab}`);
  }

  private setTheme(theme: string) {
    this.theme = theme;
    document.documentElement.dataset.theme = theme;
  }

  toggleTheme() {
    this.setTheme(this.theme === "dark" ? "light" : "dark");
    storage.set("theme", this.theme!);
  }

  toast(message: string, isError = false) {
    const id = ++lastToast;
    this.toasts.push({ id, message, isError });
    setTimeout(() => { this.toasts = this.toasts.filter((t) => t.id !== id); }, TOAST_MS);
  }

  /** Run an action the user asked for, and tell them if it fails. */
  async attempt(action: () => Promise<unknown>) {
    try {
      await action();
    } catch (error) {
      this.toast(errorText(error), true);
    }
  }

  /** Ask a yes/no question. True only if the confirm button is clicked. */
  ask(question: Omit<Question, "answer">): Promise<boolean> {
    return new Promise((resolve) => {
      const answer = (yes: boolean) => {
        this.question = null;
        resolve(yes);
      };
      this.question = { ...question, answer };
    });
  }

  /** Close whatever is on top: a dialog first, then the model panel. */
  closeTopmost() {
    if (this.question) this.question.answer(false);
    else if (this.updating) this.updating = null;
    else if (this.settingsOpen) this.settingsOpen = false;
    else this.panel = null;
  }
}

export const ui = new Ui();
