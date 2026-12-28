# How Hoard works

Hoard is one Rust program (Axum + Tokio) with the web UI built in. There's no database: the models folder is the state.

```
Browser ──JSON──▶ Hoard ──▶ Hugging Face API
                    │
                    ├──▶ downloads: 4 files at a time ──▶ /models/<org>__<name>/
                    └──▶ reads and writes ─────────────▶ /models, /config/hf_token
```

## Code map

```
src/
├── main.rs        starts the server, stops it cleanly, `hoard healthcheck`
├── config.rs      settings from environment variables
├── routes.rs      the HTTP API and the built-in UI files
├── guard.rs       password, host check, CSRF guard, security headers
├── hub.rs         Hugging Face: which token to use, the API client, readable errors
├── jobs.rs        download jobs: start, progress, stop, and how they end
├── download.rs    fetching one file: resume, retry, verify
├── checksum.rs    SHA-256 and git blob ids
├── selection.rs   which files a selection covers
├── storage.rs     the models folder: names, .hoard.json, sizes and formats
└── error.rs       one error type: a status code and a message
tests/api/         the whole server, tested against a fake Hugging Face
ui/
├── index.html     page skeleton, pencil SVG filters, theme set before first paint
├── icons.svg      hand-drawn icon sprite
├── css/           theme (colors, fonts) · base (pencil outline) · components · views
└── js/
    ├── main.js    entry point: theme, tabs, shortcuts, polling
    ├── state.js   shared state and a tiny on()/emit() event bus
    ├── lib/       no DOM: html`` templates, API client, formatting, file-selection rules
    ├── ui/        modal, drawer, toasts, shared components
    └── views/     library, browse, model panel, downloads, settings
```

Routes stay thin: they check input and call `hub`, `storage` or `jobs`.

## Run it locally

Install [Rust](https://rustup.rs/) and a C compiler.

```bash
mkdir -p models config
MODELS_DIR=$PWD/models CONFIG_DIR=$PWD/config LISTEN=127.0.0.1:8080 cargo run
```

There's no frontend build. Debug builds read `ui/` from disk, so edit a file and reload the page; release builds have it inside the binary.

Before you commit: `cargo fmt`, `cargo clippy --all-targets` and `cargo test`. The tests need no internet. `HF_ENDPOINT` points Hoard at another server that speaks the Hugging Face API.

## The models folder

Each repo is saved to `/models/<org>__<name>/` with its own file layout, plus two extras:

- `.hoard.json`: what Hoard downloaded. Written when a download starts, and again when it ends.
- `.cache/hoard/`: unfinished files. Removed when the download finishes.

```json
{
  "repo_id": "HuggingFaceTB/SmolLM2-135M-Instruct",
  "revision": "main",
  "sha": "5f91d94bd9cd7190a9f3216ff93cd1dd95f2c7be",
  "include": ["*.json", "model.safetensors"],
  "license": "apache-2.0",
  "pipeline_tag": "text-generation",
  "library_name": "transformers",
  "gated": false,
  "downloaded_at": "2026-11-12T16:03:44+00:00",
  "complete": true,
  "files": {
    "model.safetensors": { "size": 269060552, "checksum": "sha256:5af571cb…" }
  }
}
```

- `revision` is the branch you asked for; `sha` is the commit you have. Update checks compare the two.
- `include` is the file selection (`null` means the whole repo). Downloading more files into a model merges them into it, so updates refresh everything.
- `complete` is false until every selected file is in place. Files from before version 0.2 don't have it, and count as complete.
- `files` holds the checksum of each file as it was verified: `sha256:` for large files, `git:` (a git blob id) for the rest.

The library is a fresh scan of the folder on every request. Folders without `.hoard.json` are listed as *added by hand*. Hidden folders (like `.hf-home`, the Hugging Face cache) are skipped.

## Downloads

1. `Jobs::start` fetches the repo's file list, sizes, checksums and current commit, checks that the selection fits on the disk, and marks the model as unfinished.
2. Files are fetched from that exact commit, four at a time, so everything comes from the same revision even if the repo changes meanwhile. A file that's already there with the right checksum is skipped.
3. Data goes to a `.part` file. If the connection breaks, the next request asks for the rest with a `Range` header, up to six times in a row without progress.
4. A complete part is compared with its checksum, flushed to disk and renamed into place. Damaged data is thrown away and fetched once more.
5. The job ends by updating `.hoard.json`. If nothing changed (stopped early, or a gated model), the model goes back to how it was.

**Stop** cancels the job and keeps its parts. A part is named after the file's path and checksum, so it's picked up again after a restart, but never mixed with another version of the file. Its content is read back first, so the final checksum covers all of it.

One download or delete per model at a time (a second gets `409`); different models download in parallel.

## Token

`Hub::token()` uses `HF_TOKEN` from the environment first, then `/config/hf_token` saved from the UI. It's only sent to Hugging Face, not to the CDN that file downloads are redirected to.

A token saved from the UI is checked for format, then with Hugging Face (`whoami`), and rejected tokens are never stored. It's written to a `0600` temp file and renamed into place. The API only ever returns its last four characters, the account, and the token's name and role. Who a token belongs to is remembered for ten minutes, since Hugging Face limits how often it can be asked.

## Request protection

- **Password:** with `APP_PASSWORD` set, every request needs HTTP Basic auth. The check takes the same time whether the password is right or wrong.
- **CSRF:** `POST`/`PUT`/`DELETE` under `/api/` need `X-Requested-With: hoard`. Browsers can't add that header to a cross-site request without a CORS preflight, which Hoard never answers.
- **Host names:** without a password, Hoard only answers to IP addresses, local names and `ALLOWED_HOSTS`. Otherwise a website could point its own domain at your server (DNS rebinding) and pass as Hoard.
- **Framing:** other sites can't show Hoard in a frame.
- **Paths:** folder names from URLs go through `storage::model_dir()`, which rejects anything that could leave the models folder. File names from repos are checked too.

## Frontend

Plain HTML, CSS and ES modules, with no framework and no bundler. The server sends `Cache-Control: no-cache`, so after an update the browser never mixes old and new modules. Unchanged files come back as `304`s.

- **Escaped templates.** Views build markup with `` html`…` `` from `lib/dom.js`, which escapes every value. Nested templates and arrays go in as-is, and `null`/`false` render nothing, so optional parts read `${cond && html`…`}`. Use `raw()` only for trusted markup like icons.
- **Views stay separate.** They talk through events on `state.js` (`library:changed`, `downloads:changed`), and buttons switch tabs with `data-goto="browse"`.
- **Logic apart from DOM.** Formatting and file-selection rules live in `lib/`.
- **Data flow.** `GET /api/downloads` is polled every 1.5 s and drives the badge, the list and library refreshes. Search waits 400 ms after typing and ignores responses that arrive out of order.

**The hand-drawn look:**

- **Pencil outlines:** `.sk` draws its border on `::before`/`::after` with uneven radii. An SVG turbulence filter (`#rough`, inline in `index.html` because CSS can only reference filters in the same page) makes it wobble without blurring text.
- **Highlighter:** a slightly rotated yellow block behind the active tab and primary buttons.
- **Shading:** progress bars use `repeating-linear-gradient` hatching.
- **Themes:** CSS variables in `theme.css`. An inline script sets `data-theme` before first paint, so there's no flash.

## Known limits

- The job list lives in memory; after a restart, resume unfinished models from the library.
- Files deleted from a repo upstream stay on disk after an update.
- Downloads use plain HTTPS, not Hugging Face's Xet protocol.
- An update replaces the old revision.
- Search covers models only, not datasets or Spaces.
