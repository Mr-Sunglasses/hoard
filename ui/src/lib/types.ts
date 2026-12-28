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
