# Changelog

Notable changes to Hoard. Versions follow [semantic versioning](https://semver.org/).

## [1.0.0] - not released yet

The first release with published images.

### Changed

- The server is now written in Rust instead of Python. The API, the folder layout and the look stay the same. It needs a fraction of the memory, and the image holds a single program.
- Downloads continue from the exact byte after **Stop**, a restart or a lost connection. Before, a partly downloaded file started over.
- Every file is verified against Hugging Face's checksum before it's put in place.
- The web UI is now built with Svelte. It looks the same, works fully with a keyboard, and loads as one small cached bundle.

### Added

- Other computers can load models from Hoard as if it were Hugging Face: set `HF_ENDPOINT` to Hoard's address. Works offline with `huggingface_hub`, transformers and llama.cpp.
- Fetch on demand: with `FETCH_MISSING=true`, a model another program asks for is fetched from Hugging Face and kept, and the program gets it while it's being saved.
- Notifications on ntfy, Discord, Slack or any webhook (`NOTIFY_URL`) when a download finishes or fails, an update is out, or a model disappears from Hugging Face.
- Models can update by themselves: tick **Update by itself** in a model's versions. Pinned models never do.
- Download speed limit (`MAX_SPEED_MB`), shared by all downloads.
- Updating a model keeps the version you had. Go back to it from the library, also offline, or delete it. Unchanged files are stored once. `KEEP_VERSIONS` limits how many are kept.
- Pin a version so Hoard never replaces or deletes it by itself, and write notes on versions.
- **Update** first shows what changed and how much there is to download, and lets you keep or replace the version you have.
- Download another branch or an older commit of a model, from **Other versions** in its panel.
- The model card and license are saved with every model, whichever files you pick.
- Models that disappear from Hugging Face are tagged, with a warning before you delete one. Hoard checks once a day (`CHECK_EVERY_HOURS`), which also finds updates.
- Docker images for amd64 and arm64 at `ghcr.io/mr-sunglasses/hoard`, with signed build provenance and an SBOM.
- `TRUSTED_PROXIES` setting: behind a reverse proxy, a visitor who gets the password wrong ten times no longer locks everyone else out.
- **Check files** compares every file with Hugging Face's checksums for the downloaded commit, also offline; **Repair** downloads damaged or missing files again.
- Unfinished downloads continue after a restart or power cut, and network errors are retried automatically (after 15 s, 1 min and 5 min).
- Download queue: `MAX_PARALLEL_DOWNLOADS` run at once, the rest wait their turn.
- Free-space reserve (`MIN_FREE_GB`): downloads that would fill the disk are refused, and a running one stops before the disk is full.
- Pickle warnings for `.bin`, `.pt` and `.pth` files, and Hugging Face's security scan results on each repo.
- Host check (`ALLOWED_HOSTS`) against DNS rebinding, a lockout after ten wrong passwords, and a strict Content Security Policy.
- Deployment guide (reverse proxies, updates, backups, monitoring), security policy and contributing guide.
- A logo of its own: an H that is a shelf, with a model on it.

### Fixed

- Downloads waiting in the queue were lost when Hoard restarted.
- Adding files to a model you already have under-counted the space needed, and the progress could pass 100%.
- An old **Check files** result stayed visible after an update, and a check could run while the same model was downloading.
- Two repos whose names map to the same folder (`a/b__c` and `a__b/c`) could be mixed up; the second is now refused.
- Opening the library wrote a test file on every load, waking sleeping disks.
- On `docker stop`, a running download could be saved as failed instead of unfinished. Hoard now stops downloads cleanly and continues them on the next start.
- Being offline gives a clear message quickly, and an outage at Hugging Face no longer looks like a rejected token.
- Updating a model that was renamed on Hugging Face downloaded it all again into a second folder.
- Files with `[` or `]` in their name were skipped without a word.
- Models that are symlinks could be listed but not opened. Deleting one removes only the link.

## [0.1.0]

First version: browse and search Hugging Face, pick files, download into plain folders, library with update checks, password protection and the hand-drawn UI.
