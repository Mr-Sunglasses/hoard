# Hoard API

The web UI uses this JSON API, and scripts can too.

| Endpoint | What it does |
|---|---|
| `GET /api/search` | Search models on Hugging Face |
| `GET /api/repo` | One repo's details and files |
| `GET /api/repo/history` | A repo's branches, tags and latest commits |
| `POST /api/downloads` | Start a download |
| `GET /api/downloads` | List downloads |
| `DELETE /api/downloads/{id}` | Stop a download |
| `POST /api/downloads/clear` | Remove finished downloads from the list |
| `GET /api/library` | Models on disk, plus disk space |
| `GET /api/library/{name}/files` | Files in one model |
| `GET /api/library/{name}/check` | Ask Hugging Face: is there an update, is the model still there? |
| `GET /api/library/{name}/changes` | What an update would change |
| `POST /api/library/{name}/update` | Download the newer revision, or finish an unfinished download |
| `POST` · `GET /api/library/{name}/verify` | Check the files against Hugging Face's checksums |
| `POST /api/library/{name}/repair` | Download the files the check found damaged again |
| `GET /api/library/{name}/versions` | Old versions kept by updates |
| `POST /api/library/{name}/versions/{sha}/restore` | Make an old version the current one |
| `PUT /api/library/{name}/versions/{sha}` | Pin a version, or write a note on it |
| `DELETE /api/library/{name}/versions/{sha}` | Delete an old version |
| `PUT /api/library/{name}` | Turn automatic updates on or off |
| `DELETE /api/library/{name}` | Delete a model from disk |
| `GET` · `PUT` · `DELETE /api/settings/token` | Hugging Face token |
| `GET` · `POST /api/settings/notifications` | Where notifications go, and a test message |
| `GET /healthz` | Health check, needs no password |

**Rules for every request:**

- With `APP_PASSWORD` set, use HTTP Basic auth (any username). Ten wrong passwords lock that address out for 15 minutes (`429`). Behind a reverse proxy, see `TRUSTED_PROXIES`.
- The `Host` header must be an IP, a local name, or listed in `ALLOWED_HOSTS`, or the server answers `421`.
- `POST`, `PUT` and `DELETE` need the header `X-Requested-With: hoard`, or the server answers `403`.
- Errors look like `{"detail": "message"}`. Errors from Hugging Face keep their status code, such as `404` for a missing model. `503` means Hugging Face can't be reached.
- `{name}` is the model's folder name, like `org__model`.

```bash
curl -u me:secret -X POST http://nas:8080/api/downloads \
  -H 'X-Requested-With: hoard' -H 'Content-Type: application/json' \
  -d '{"repo_id": "bartowski/Llama-3.2-3B-Instruct-GGUF", "include": ["*Q4_K_M.gguf"]}'
```

## Browse

**`GET /api/search`**: `q` (text), `sort` (`downloads`, `likes`, `trending_score`, `last_modified`, `created_at`), `task` (a pipeline tag like `text-generation`), `limit` (1–100, default 30).

```json
[{ "id": "Qwen/Qwen2.5-7B-Instruct", "downloads": 1234567, "likes": 890,
   "pipeline_tag": "text-generation", "library_name": "transformers",
   "last_modified": "2026-09-01T10:00:00.000Z" }]
```

**`GET /api/repo?repo_id=org/name&revision=main`**

```json
{ "id": "org/name", "sha": "5f91d94...", "gated": false, "license": "apache-2.0",
  "pipeline_tag": "text-generation", "library_name": "transformers",
  "downloads": 100, "likes": 5,
  "in_library": true, "local_sha": "5f91d94...", "local_pinned": false,
  "files": [{ "path": "pytorch_model.bin", "size": 662, "pickle": true, "always_saved": false }],
  "security": { "scanned": true, "issues": [{ "path": "training_args.bin", "level": "caution" }] } }
```

`gated` is `false`, `"auto"` or `"manual"`. `pickle` marks files that can run code when loaded with `torch.load()`. `always_saved` marks the model card and license files, which every download includes. `security` is Hugging Face's own scan of the repo. `revision` can be a branch, a tag or a commit. `local_sha` is the commit on the shelf, or `null`.

**`GET /api/repo/history?repo_id=org/name&revision=main`**: the branches and tags, and the 50 latest commits of `revision`, newest first.

```json
{ "refs": { "branches": [{ "name": "main" }], "tags": [] },
  "commits": [{ "sha": "5f91d94...", "title": "Fix the tokenizer", "date": "2026-09-01T10:00:00.000Z" }] }
```

## Downloads

**`POST /api/downloads`**

```json
{ "repo_id": "org/name", "revision": "main", "include": ["config.json", "*.safetensors"] }
```

`include` takes exact paths or patterns (`*`, `?`, `[a-z]`). Leave it out for the whole repo. The model card and license come along either way. If the model is already on disk, the selection is merged with the saved one, and the job covers all of it. Returns the new job.

Two more fields are optional:

- `commit`: download this commit instead of the newest one of `revision`. The model is pinned to it.
- `keep`: `true` or `false` to keep or replace the version that's on the shelf, whatever `KEEP_VERSIONS` says.

Errors: `400` if no files match, `409` if this repo is already downloading, its files are being checked, its folder holds a different repo, or the model is pinned to another version and no `commit` was given, `507` if it would leave less than `MIN_FREE_GB` free (counting other active downloads).

**`GET /api/downloads`** lists jobs since the server started, newest first:

```json
[{ "id": "8563f4c3", "repo_id": "org/name", "name": "org__name",
   "revision": "main", "sha": "5f91d94...", "include": ["..."],
   "file_count": 5, "total_bytes": 3413593, "needed_bytes": 3413593, "done_bytes": 1200000,
   "status": "downloading", "attempt": 1, "retry_at": null, "error": null,
   "started_at": "2026-11-12T16:03:39+00:00", "finished_at": null, "pinned": false,
   "demand": false }]
```

`status` is `queued`, `downloading`, `retrying`, `done`, `cancelled` or `error`. While `retrying`, `error` holds the reason and `retry_at` the time of the next try. `needed_bytes` is what wasn't on disk yet. `done_bytes` includes what was, so a resumed download doesn't start at zero. `demand` marks a download another program asked for (`FETCH_MISSING`); it can take on more files while it runs, and there's one per model in the list. The list survives restarts.

**`DELETE /api/downloads/{id}`** stops or unqueues a download, and answers once it has stopped. Starting it again resumes. **`POST /api/downloads/clear`** removes every job that isn't running.

## Library

**`GET /api/library`**

```json
{ "models_dir": "/models",
  "disk": { "total": 494384795648, "used": 417989922816, "free": 76394872832, "reserve": 2147483648 },
  "problems": [],
  "keep_versions": null, "fetch_missing": false, "checks_daily": true,
  "models": [{ "name": "org__name", "repo_id": "org/name",
               "managed": true, "incomplete": false, "downloading": false, "pickle": false,
               "size": 272629760, "partial_bytes": 0, "file_count": 12, "formats": ["safetensors"],
               "version_count": 1, "version_bytes": 269060552,
               "upstream": { "checked_at": "...", "gone_since": null, "moved_to": null, "update_available": false,
                             "latest_sha": "...", "local_sha": "..." },
               "...": "plus every field from .hoard.json except files" }] }
```

- `managed` is false for folders added by hand. Those have only the disk fields.
- `incomplete` means the last download didn't finish. Call `update` to finish it. `partial_bytes` is the space its partly downloaded files take.
- `pinned` and `note` are there if the current version has them. A pinned model can still have `update_available`, but `update` is refused.
- `auto_update` is true for a model that updates by itself.
- `keep_versions` is the `KEEP_VERSIONS` setting; `null` means all. `fetch_missing` is `FETCH_MISSING`. `checks_daily` is false if `CHECK_EVERY_HOURS` is `0`.
- `version_bytes` is the space old versions take on top of `size`.
- `upstream` is what Hugging Face last said, or `null` before the first check. `gone_since` is when it first said it doesn't have the model (deleted, taken down or private), `moved_to` the new id of a renamed one.
- `problems` lists setup errors, such as a folder the server can't write to.
- Summaries are cached for 5 minutes to avoid waking sleeping disks; add `?refresh=true` to rescan now.

- **`GET /api/library/{name}/files`**: `[{ "path": "config.json", "size": 861 }]`
- **`GET /api/library/{name}/check`**: asks Hugging Face now, and returns the same fields as `upstream` above. A model that's gone is a normal answer with `gone_since` set; `503` means it couldn't be asked.
- **`GET /api/library/{name}/changes`**: compares the saved files with the newest version, without downloading anything:
  `{ "sha": "...", "known": true, "added": [], "changed": [{ "path": "model.safetensors", "size": 300, "old_size": 200 }], "removed": [{ "path": "old.json", "size": 2 }], "download_bytes": 300, "commits": [...] }`.
  `known` is false for models saved before version 1.0, whose files can't be compared; the lists are empty then. `commits` are the ones since your version, as in `history`.
- **`POST /api/library/{name}/update`**: starts a download with the saved selection and returns the job. The version it replaces is kept, unless `KEEP_VERSIONS=0`. Send `{ "keep": true }` or `{ "keep": false }` to choose for this update; the choice still holds if it's stopped and resumed. With `false`, files that left the repo are deleted. `409` if the model is pinned and there's a newer version. An unfinished pinned model is finished at its own commit.
- **`POST /api/library/{name}/verify`** starts a check in the background; poll **`GET`** for its progress:
  `{ "status": "running", "checked_bytes": 1048576, "total_bytes": 723675601, "file_count": 2, "problems": [], "error": null }`.
  `status` goes `waiting` → `running` → `done` or `error`. Each problem is `{ "path": "...", "issue": "missing" | "wrong size" | "changed or corrupted" }`. Checks run one at a time. `POST` returns `409` while the model is downloading or already being checked; `GET` returns `404` until a check has run, and again after the model's files change.
- **`POST /api/library/{name}/repair`**: downloads the files the last check flagged again, from the same commit. The old ones stay until their replacements are verified. Returns the job.
- **`GET /api/library/{name}/versions`**, most recently replaced first:
  `[{ "sha": "...", "downloaded_at": "...", "incomplete": false, "path": "/models/org__name/.hoard-versions/...", "file_count": 12, "size": 272629760, "own_bytes": 269060552, "pinned": false, "note": null }]`.
  `own_bytes` is what deleting it would free; the rest is shared with other versions.
- **`POST /api/library/{name}/versions/{sha}/restore`**: swaps it with the current version, without internet.
- **`PUT /api/library/{name}/versions/{sha}`** with `{ "pinned": true, "note": "works with my LoRA" }`, or only one of them. `{sha}` can be the current version too. An empty note removes it; the limit is 200 characters. `409` while the model is downloading or being checked.
- **`DELETE /api/library/{name}/versions/{sha}`** deletes it, pinned or not. Like `restore`, it returns `409` while the model is downloading or being checked.
- **`PUT /api/library/{name}`** with `{ "auto_update": true }` lets the model update by itself after each regular check, or stops that with `false`. `409` if it's pinned, downloading or being checked. Pinning a model or going back to an old version turns it off.
- **`DELETE /api/library/{name}`**: deletes the model and its old versions. `409` while the model is downloading, queued or being checked. For a symlink, only the link is removed.

`check`, `update`, `verify` and `repair` return `400` for folders added by hand.

## Hugging Face compatible

With `HF_ENDPOINT` set to Hoard's address, Hugging Face clients load models from the shelf ([README](../README.md#using-hoard)). These answer in Hugging Face's own format, without asking it (unless `FETCH_MISSING` is on, see below):

| Endpoint | What it returns |
|---|---|
| `GET /api/models/{repo}` · `.../revision/{revision}` | The model and its files |
| `GET /api/models/{repo}/refs` | Its branch and commit |
| `GET /api/models/{repo}/tree/{revision}/{folder}` | Files with sizes and checksums; `?recursive=true` includes subfolders |
| `GET` · `HEAD /{repo}/resolve/{revision}/{path}` | One file. Supports `Range`, so downloads can resume |

`{revision}` is the branch the model follows, or the commit of the current or an old version (at least 7 characters of it). While a model is being updated, its branch means the version before. Anything that isn't there is a `404` with `X-Error-Code: RepoNotFound`, `RevisionNotFound` or `EntryNotFound`, and errors look like `{"error": "message"}`.

With `FETCH_MISSING=true`, lists show every file the repo has on Hugging Face, and asking for a file that isn't on the shelf downloads it. The answer starts right away and follows the download. The last byte is held back until the checksum is right, so a damaged file never looks complete. Good to know:

- A model on the shelf stays at its version: missing files come from the same commit, and other revisions are still refused. Folders added by hand are left alone.
- For a new model, any branch, tag or commit works. A commit that isn't the newest one of `main` gets pinned.
- `403` also means that someone stopped this download in Hoard. Resume it there, or clear it from the list. `503` means the model is busy or Hugging Face can't be reached, and `507` that the disk is too full.
- Requests from web browsers never start a download, so other websites can't either.

## Notifications

**`GET /api/settings/notifications`** returns `{ "service": "ntfy", "host": "ntfy.sh" }`, with `null` for both if `NOTIFY_URL` isn't set. `service` is `ntfy`, `discord`, `slack` or `webhook`. The full address is never returned. **`POST`** sends a test message: `400` if there's no address, `502` if it didn't work.

A webhook gets a `POST` with this JSON:

```json
{ "event": "update_available", "message": "Update available for org/name", "repos": ["org/name"] }
```

`event` is `downloaded`, `updated`, `failed`, `update_available`, `gone` or `test`. A message that can't be delivered is tried three times.

## Token

No endpoint ever returns the token itself.

**`GET /api/settings/token`**

```json
{ "source": "ui", "ui_writable": true, "protected": true,
  "hint": "hf_…abcd", "user": "your-hf-username", "token_name": "hoard",
  "role": "read", "valid": true }
```

- `source`: `"env"` (from `HF_TOKEN`), `"ui"` (saved in the UI) or `null`.
- `ui_writable`: false when `HF_TOKEN` is set.
- `protected`: whether `APP_PASSWORD` is set.
- `valid`: `false` if Hugging Face rejected the token, `null` (with an `error` message) if it couldn't be asked.

**`PUT`** with `{ "token": "hf_..." }` checks the token with Hugging Face, saves it, and returns the account details. **`DELETE`** removes it. Both return `409` when `HF_TOKEN` is set; `PUT` returns `400` for a bad token and `503` if Hugging Face can't be reached.
