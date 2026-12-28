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
  include?: string[] | null;
  license?: string | null;
  pipeline_tag?: string | null;
  downloaded_at?: string | null;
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
}

export interface UpdateInfo {
  update_available: boolean;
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
