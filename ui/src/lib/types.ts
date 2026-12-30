// What the server sends (see docs/API.md).

/** A folder on the shelf. Fields after `pickle` come from .hoard.json, so folders added by hand lack them. */
export interface Model {
  name: string;
  repo_id: string;
  size: number;
  partial_bytes: number;
  file_count: number;
  formats: string[];
  managed: boolean;
  incomplete: boolean;
  downloading: boolean;
  pickle: boolean;
  revision?: string;
  /** The commit it's at. */
  sha?: string | null;
  /** Stays at this version until it's unpinned. */
  pinned?: boolean;
  /** Fetches new versions without asking. */
  auto_update?: boolean;
  note?: string | null;
  include?: string[] | null;
  license?: string | null;
  pipeline_tag?: string | null;
  downloaded_at?: string | null;
  /** Old versions, and the space they take on top of `size`. */
  version_count: number;
  version_bytes: number;
  /** What Hugging Face said last; null before the first check. */
  upstream: Upstream | null;
}

export interface Upstream {
  update_available: boolean;
  /** When Hugging Face first said it doesn't have the model. */
  gone_since: string | null;
  /** The new repo id of a renamed model. */
  moved_to: string | null;
}

/** An old version, kept when an update replaced it. */
export interface Version {
  sha: string;
  downloaded_at: string | null;
  incomplete: boolean;
  path: string;
  file_count: number;
  size: number;
  /** What deleting it frees; the rest is shared with other versions. */
  own_bytes: number;
  /** Never deleted by Hoard itself. */
  pinned: boolean;
  note: string | null;
}

/** What an update would do. */
export interface Changes {
  sha: string;
  /** False if Hoard doesn't know which files it has; the lists are empty then. */
  known: boolean;
  added: Change[];
  changed: Change[];
  removed: Change[];
  download_bytes: number;
  /** Newest first. Empty if Hugging Face didn't say. */
  commits: Commit[];
}

export interface Change {
  path: string;
  size: number;
  old_size?: number;
}

export interface Commit {
  sha: string;
  title: string;
  date: string | null;
}

/** The versions of a repo on Hugging Face. */
export interface History {
  refs: { branches: { name: string }[]; tags: { name: string }[] };
  commits: Commit[];
}

export interface Disk {
  total: number;
  used: number;
  free: number;
  /** Space Hoard always keeps free (MIN_FREE_GB). */
  reserve: number;
}

export interface Shelf {
  models_dir: string;
  models: Model[];
  disk: Disk;
  problems: string[];
  /** Old versions kept per model (KEEP_VERSIONS); null keeps them all. */
  keep_versions: number | null;
  /** Files other programs ask for are fetched (FETCH_MISSING). */
  fetch_missing: boolean;
  /** Hoard looks for updates by itself (CHECK_EVERY_HOURS). */
  checks_daily: boolean;
}

/** Where notifications go (NOTIFY_URL); null if nowhere. */
export interface Notifications {
  service: "ntfy" | "discord" | "slack" | "webhook" | null;
  host: string | null;
}

export interface FileEntry {
  path: string;
  size: number;
  pickle: boolean;
  /** Model card or license: saved whatever is selected. Only in a repo's list. */
  always_saved?: boolean;
}

export interface FileCheck {
  status: "waiting" | "running" | "done" | "error";
  checked_bytes: number;
  total_bytes: number;
  file_count: number;
  problems: { path: string; issue: string }[];
  error: string | null;
}

export interface Job {
  id: string;
  repo_id: string;
  name: string;
  revision: string;
  sha: string;
  pinned: boolean;
  /** Another program asked for it. */
  demand: boolean;
  include: string[] | null;
  file_count: number;
  total_bytes: number;
  done_bytes: number;
  status: "queued" | "downloading" | "retrying" | "done" | "cancelled" | "error";
  error: string | null;
  retry_at: string | null;
  finished_at: string | null;
}

export interface SearchResult {
  id: string;
  pipeline_tag?: string | null;
  library_name?: string | null;
  last_modified?: string | null;
  downloads?: number | null;
  likes?: number | null;
}

export interface Repo {
  id: string;
  sha: string;
  /** The version on the shelf, if any. */
  local_sha: string | null;
  local_pinned: boolean;
  pipeline_tag: string | null;
  license: string | null;
  gated: boolean | string;
  downloads: number | null;
  in_library: boolean;
  security: { scanned: boolean; issues: { path: string; level: string | null }[] };
  files: FileEntry[];
}

export interface Token {
  /** Where the token comes from; null when there is none. */
  source: "env" | "ui" | null;
  /** null: Hugging Face couldn't be asked. */
  valid?: boolean | null;
  hint?: string;
  user?: string | null;
  token_name?: string | null;
  role?: string | null;
  error?: string | null;
  /** False when it comes from HF_TOKEN on the server. */
  ui_writable: boolean;
  /** Is APP_PASSWORD set? */
  protected: boolean;
}
