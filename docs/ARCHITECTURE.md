# How Hoard works

Hoard is one Rust program (Axum + Tokio) with the web UI built in. There's no database: the models folder is the state.

```
Browser ──JSON──▶ Hoard ──▶ Hugging Face API
                    │
                    ├──▶ downloads: 4 files at a time ──▶ /models/<org>__<name>/
                    └──▶ reads and writes ─────────────▶ /models, /config/{hf_token,jobs.json,upstream.json}
```

## Code map

```
src/
├── main.rs        starts the server, stops it cleanly, `hoard healthcheck`
├── config.rs      settings from environment variables
├── routes.rs      the HTTP API and the built-in UI files
├── guard.rs       security headers, host check, password, CSRF guard
├── hub.rs         Hugging Face: which token to use, the API client, readable errors
├── jobs.rs        download jobs: queue, retries, saved to /config/jobs.json
├── download.rs    fetching one file: resume, retry, verify
├── verify.rs      checking saved files against their checksums
├── versions.rs    old versions: keep, restore, delete, pin
├── upstream.rs    the daily question to Hugging Face: updates, renames, removed models
├── mirror.rs      Hoard as a Hugging Face for other programs
├── demand.rs      models other programs ask for that aren't here yet (FETCH_MISSING)
├── routine.rs     acting on what the daily question brought up: automatic updates, messages
├── notify.rs      messages to ntfy, Discord, Slack or a webhook
├── claims.rs      one download, check or delete per model at a time
├── checksum.rs    SHA-256 and git blob ids
├── selection.rs   which files a selection covers
├── storage.rs     the models folder: names, .hoard.json, sizes, disk space
└── error.rs       one error type: a status code and a message
tests/api/         the whole server, tested against a fake Hugging Face
ui/                Svelte 5 + TypeScript, built by Vite into ui/dist
├── index.html     page skeleton, pencil SVG filters
├── public/        files served as they are: icons, favicon, theme-init.js (sets the theme before first paint)
├── src/
│   ├── App.svelte     top bar, tabs, the "/" shortcut
│   ├── css/           theme (colors, fonts) · base (pencil outline) · components · views
│   ├── lib/           no DOM: API client and types, formatting, speed, file-selection rules
│   ├── state/         what's shared: ui (tab, theme, dialogs, toasts), library, downloads, token
│   ├── components/    small reusable pieces, and the overlays
│   └── views/         library, browse, model panel, downloads, settings
└── e2e/           browser tests: the real server against a fake Hugging Face
```

Routes stay thin: they check input and call `hub`, `storage`, `jobs` or `verify`.

**CI** (`.github/workflows/ci.yml`) runs on every push and pull request: formatting, clippy, type checks, the server, UI and browser tests, a vulnerability audit of the locked dependencies, and a start and stop of the hardened container. **Releases** (`release.yml`) run on a `v*` tag: the same checks, then a multi-arch image pushed to GHCR with provenance and an SBOM, and a GitHub release from `CHANGELOG.md`. See [Contributing](../CONTRIBUTING.md#releasing-maintainers).

## Run it locally

Install [Rust](https://rustup.rs/), a C compiler and [Node.js](https://nodejs.org/) 24 or newer.

```bash
(cd ui && npm ci && npm run build)
mkdir -p models config
MODELS_DIR=$PWD/models CONFIG_DIR=$PWD/config LISTEN=127.0.0.1:8080 cargo run
```

To work on the UI, leave that running and start `npm run dev` in `ui/`. It serves the page at <http://localhost:5173/static/>, passes API calls on to the server, and shows changes as you save. Release builds have `ui/dist` inside the binary; debug builds read it from disk.

[Contributing](../CONTRIBUTING.md#before-you-open-a-pull-request) lists the checks to run. The tests need no internet. `HF_ENDPOINT` points Hoard at another server that speaks the Hugging Face API.

## The models folder

Each repo is saved to `/models/<org>__<name>/` with its own file layout, plus three extras:

- `.hoard.json`: what Hoard downloaded. While a download runs, or after one fails, it has `"incomplete": true`, so the model shows as *unfinished* instead of looking healthy.
- `.cache/hoard/`: partly downloaded files. Removed when the download finishes.
- `.hoard-versions/<commit>/`: old versions, each a complete copy with its own `.hoard.json`.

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
  "files": {
    "model.safetensors": { "size": 269060552, "checksum": "sha256:5af571cb…" }
  }
}
```

- `revision` is the branch you asked for; `sha` is the commit you have. Update checks compare the two.
- `include` is the file selection (`null` means the whole repo). Downloading more files into a model merges them into it, so updates refresh everything. The model card and license files at the top of the repo (`README`, `LICENSE`, `NOTICE`, `USE_POLICY`…) are added to every selection.
- `pinned` and `note` are there if someone set them. They belong to the version, so they move with it. `keep` is the choice made for an unfinished update.
- `files` holds every selected file with the checksum it was verified against: `sha256:` for large (LFS) files, `git:` (the git blob id) for the rest. Models from before version 1.0 don't have it until their first **Check files** or update.

The library is a scan of that folder, remembered for five minutes and redone whenever Hoard changes a model. Folders without `.hoard.json` are listed as *added by hand*. Hidden folders (like `.hf-home`, the Hugging Face cache) are skipped.

## Downloads

```
queued ──▶ downloading ──▶ done
              │  ▲
              ▼  │   network trouble: tried again after 15 s, 1 min, 5 min
           retrying
              │
              ▼
       error / cancelled
```

1. `Jobs::start` fetches the file list, checksums and current commit, works out what isn't on disk yet, and refuses (`507`) if that plus the other active downloads would leave less than `MIN_FREE_GB`. Picking more files for a model you already have adds them to its selection, and the whole selection is counted, since files that changed upstream are fetched again too. The job joins the queue.
2. At most `MAX_PARALLEL_DOWNLOADS` run at once, oldest first. When one starts, `.hoard.json` is marked incomplete.
3. Files are fetched from that exact commit, four at a time, so everything comes from the same revision even if the repo changes meanwhile. A file that's already there with the right checksum is skipped.
4. Data goes to a `.part` file. If the connection breaks, the next request asks for the rest with a `Range` header. After four attempts in a row without progress, the whole job waits (`retrying`) and tries again later. Errors where waiting can't help (gated, not found, disk full, permissions) end it right away.
5. A complete part is compared with its checksum, flushed to disk and renamed into place. Damaged data is thrown away and fetched once more. The old version of a file stays until its replacement is verified.
6. On success the incomplete mark goes away. If a job ends without having changed anything (stopped early, or a gated model), the model goes back to how it was.

A running download stops if free space falls below half of `MIN_FREE_GB`, in case something else is filling the disk.

**Resuming:** a part is named after the file's path and checksum, so it's picked up again after a stop, a crash or an update of Hoard, but never mixed with another version of the file. Its content is read back first, so the final checksum covers all of it.

**Restarts:** the job list is saved to `/config/jobs.json` on every status change, and at startup unfinished jobs are queued again, except ones that had started and whose folder has since been deleted. On `docker stop`, Hoard saves the list, freezes it so the interrupted downloads stay "unfinished" on disk, and stops them within a few seconds.

**One thing at a time:** `claims.rs` makes sure a model is only being downloaded, checked, deleted or switched to another version, never two of those at once. A claim is released when the work ends, even if it crashes.

## Old versions

When an update starts, `versions.rs` first keeps the current version as `.hoard-versions/<commit>/`. The files in it are hard links: second names for the same data, so this is instant and takes no space. The download then puts new files in place by renaming them, which leaves the old data to the old version. Files that didn't change stay shared.

- The copy is built under a temporary name and renamed when complete, so a crash never leaves half a version.
- Only versions someone could use are kept: not a first download that never finished, nor the mix of two versions an interrupted update leaves (the one before it was kept already). If the update ends without changing anything, or loses nothing (it only adds files), there's no old version, except one that's pinned or has a note.
- Files that left the repo are removed from the current version, since the old one has them.
- **Pinned** versions are never replaced or deleted without being asked: updates are refused while one is current, an explicitly picked commit keeps it as an old version, and `KEEP_VERSIONS` skips it. Picking a commit pins it, or the next update would undo the choice.
- **Keep or replace** can be chosen per update. The choice is saved in `.hoard.json` until the update is finished, so it survives a stop or a restart. Choosing to replace also deletes files that left the repo, if Hoard downloaded them. After any explicit choice at least one old version stays, so `KEEP_VERSIONS=0` doesn't delete what someone just asked to keep.
- **Going back** swaps the two, the same way and without internet. An update looks in the old versions before downloading: a file with the right checksum is taken from there.
- **Repair** puts the good file into every version that shared the damaged one.
- If the disk can't make hard links, the update fails before changing anything and says so. `KEEP_VERSIONS=0` turns all this off.

## Loading models from Hoard

`mirror.rs` answers the requests Hugging Face clients make, so they work with `HF_ENDPOINT` pointed at Hoard. It gets every request no other route takes.

- **Only finished models.** The commit, sizes and checksums come from `.hoard.json`. While a model is being updated, its old version is offered, so nobody gets a mix of two. A file whose size doesn't match its record is left out.
- **Only listed files.** A path must match an entry in the model's file list, so it can't lead anywhere else. Hoard's own files and strays aren't in the list.
- **Not a web page.** Files are sent as `application/octet-stream` attachments with `nosniff`, so a file from a stranger's repo can't run as a page or script on Hoard's address.
- **Missing checksums.** Folders added by hand get a made-up commit and file ids, based on names, sizes and modification times. They change when the files do.
- **Password.** Clients send it as HTTP Basic auth, from the address. A Hugging Face token (`Bearer`) is never accepted, and isn't counted as a wrong guess either.

### Fetch on demand

With `FETCH_MISSING=true`, `mirror.rs` turns to `demand.rs` for whatever isn't on the shelf.

- **Lists come from Hugging Face** and are remembered for five minutes. Only a `GET` of a file downloads something. When Hugging Face can't be reached, Hoard answers from the shelf as if the setting were off.
- **Nothing on the shelf is replaced.** Missing files of a model come from the commit that's there.
- **Commits.** Clients first ask what `main` is, then for files at that commit. Hoard checks whether a commit is the newest of `main`; if so, the model follows `main`, otherwise it's pinned.
- **One growing download.** Clients ask for several files at once. The first starts a job, the rest join it. The job stays open for five seconds after its last file, in case more follow. It doesn't wait for a slot, and files someone is waiting for don't count towards the four at a time, since a program would give up in the queue.
- **Reading along.** Clients hang up after about ten seconds of silence, so the answer is read from the `.part` file while it grows. The last byte is held back until the checksum is right. If the data turns out to be damaged, the connection breaks, and the client asks again.
- **A finished model stays finished** while a file is added this way, so what's there keeps working even if the new file never arrives.
- **Browsers are refused.** This is the one place where a `GET` changes something, so another website could trigger it with an image tag. Browsers can't hide that they're browsers in such a request, so anything that calls itself Mozilla only gets what's on the shelf.

## Watching Hugging Face

`upstream.rs` asks about every model once per `CHECK_EVERY_HOURS`, one per second, starting a minute after launch at the earliest. Only repo ids and branch names are sent, with your token if there is one, like any other request to Hugging Face. The answers are kept in `/config/upstream.json`.

A model counts as gone only if Hugging Face itself says it has no such repo. It gives the same answer for deleted and private repos, so Hoard can't tell which. Outages, rate limits, rejected tokens and answers from something in between (a proxy, a login page) change nothing. If the model comes back, the tag goes away.

After each round, `routine.rs` updates the models that have `auto_update` in their `.hoard.json` and sends one message about the rest. `upstream.json` notes what was reported, so nobody hears the same thing twice. An automatic update that can't start or breaks off is tried again after the next round, unless someone stopped it.

Hugging Face redirects renamed repos. The model stays in its folder, and the next update writes down the new name.

## Verifying files

`verify.rs` re-reads every selected file and compares it with the checksums in `.hoard.json`, so it needs no internet. For models saved before version 1.0, it asks Hugging Face for the checksums of the exact commit, once. It runs in the background, one model at a time to go easy on the disks, and the UI polls for progress. A file the disk can't read counts as damaged.

**Repair** downloads the flagged files again from the same commit. The damaged ones stay in place until their replacements are verified. Starting a download clears the model's earlier check result.

## Token

`Hub::token()` uses `HF_TOKEN` from the environment first, then `/config/hf_token` saved from the UI. It's only sent to Hugging Face, not to the CDN that file downloads are redirected to.

A token saved from the UI is checked for format, then with Hugging Face (`whoami`), and rejected tokens are never stored. It's written to a `0600` temp file and renamed into place. The API only ever returns its last four characters, the account, and the token's name and role. Who a token belongs to is remembered for ten minutes, since Hugging Face limits how often it can be asked.

## Request protection

`guard.rs` does this on every request, in order:

1. **Security headers:** a Content Security Policy that allows scripts, styles, fonts and requests only from Hoard itself and nothing inline, `frame-ancestors 'none'` against clickjacking, `nosniff`, and `no-referrer`.
2. **Host check:** the `Host` header must be an IP address, `localhost`, a single-word name, a local suffix (`.local`, `.lan`, `.home.arpa`, `.internal`…), or match `ALLOWED_HOSTS`. Otherwise the answer is `421`. This blocks DNS rebinding, where a website points its own domain at your server to reach Hoard from inside your browser.
3. **Password:** with `APP_PASSWORD` set, every request except `/healthz` needs HTTP Basic auth. The comparison takes the same time whether the password is right or wrong. After 10 wrong passwords in 15 minutes, that address gets `429` until the window passes. Behind a reverse proxy every request comes from the proxy's address, so list the proxy in `TRUSTED_PROXIES`: for requests from it, the address is the last `X-Forwarded-For` entry that isn't a trusted proxy. Headers from anyone else are ignored, so they can't dodge the lockout with made-up addresses.
4. **CSRF:** `POST`/`PUT`/`DELETE` under `/api/` need `X-Requested-With: hoard`. Browsers can't add that header to a cross-site request without a CORS preflight, which Hoard never answers. Fetch on demand, the only `GET` that changes something, refuses browsers instead.
5. **Cache headers:** `no-store` for API responses. Built UI files have a hash in their name and are kept forever; the page itself is checked every time, so an update shows up at once.

Folder names from URLs go through `storage::model_dir()`, and file paths from Hugging Face through `storage::is_safe_path()`, so nothing can reach outside `MODELS_DIR`.

## Container

The image holds one static binary and the CA certificates, nothing else. It runs as user 1000 by default; the compose file sets your own `PUID:PGID`. The compose file also sets these protections:

- **Read-only filesystem:** only `/models` and `/config` are writable.
- **No privileges:** all Linux capabilities dropped, `no-new-privileges`, and a process limit.
- **Log rotation:** 3 × 10 MB. Requests aren't logged.
- **Health check:** `hoard healthcheck` asks `/healthz`, since the image has no shell or curl.

Base images are pinned by digest. Dependabot proposes updates for them, the Rust crates and the CI actions.

If a folder isn't writable, Hoard still starts: it logs how to fix it and shows the problem in the UI.

## Frontend

Svelte 5 with runes, in TypeScript. Vite builds it to static files that go inside the binary, so Node.js is only needed for building. There's no server-side rendering: the page is empty without data anyway.

- **State** lives in small classes in `state/*.svelte.ts`. Views read from them and call their methods; they don't talk to each other.
- **Data flow.** `GET /api/downloads` is polled every 1.5 s while the page is visible, and drives the badge, the list and library refreshes. Search waits 400 ms after typing. Answers that arrive out of order are ignored.
- **Tabs are hidden, not removed,** so searches, filters and open rows stay as they were.
- **Overlays** (`components/Overlays.svelte`): while one is open the rest of the page is `inert`, so the keyboard stays inside. Focus goes back to where it was when it closes.
- **Escaping:** Svelte escapes every value, and `{@html}` isn't used. Computed widths and colors use `style:` directives, which the Content Security Policy allows; `style` attributes are blocked.

**The hand-drawn look:**

- **Pencil outlines:** `.sk` draws its border on `::before`/`::after` with uneven radii. An SVG turbulence filter (`#rough`, inline in `index.html` because CSS can only reference filters in the same page) makes it wobble without blurring text.
- **Highlighter:** a slightly rotated yellow block behind the active tab and primary buttons.
- **Shading:** progress bars use `repeating-linear-gradient` hatching.
- **Themes:** CSS variables in `theme.css`. `theme-init.js`, loaded before the stylesheets, sets `data-theme` before first paint, so there's no flash.

## Known limits

- Downloads use plain HTTPS, not Hugging Face's Xet protocol.
- Old versions need a disk with hard links. Editing a model file in place changes it in every version that shares it.
- With `KEEP_VERSIONS=0`, files deleted from a repo upstream stay on disk after an update, unless you chose to replace the old version yourself.
- Library summaries are cached for 5 minutes, so changes made outside Hoard can take that long to show up (`GET /api/library?refresh=true` rescans at once). Whether the folders are writable is tested by writing a file, so once that passes it isn't tested again until a restart.
- Search covers models only, not datasets or Spaces.
