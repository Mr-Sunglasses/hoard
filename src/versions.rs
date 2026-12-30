//! Old versions of a model, kept when an update replaces its files.
//!
//! ```text
//! <model>/.hoard-versions/<commit>/   a complete copy of the model as it was
//! ```
//!
//! The copies are hard links: a file that didn't change between two versions exists once on the
//! disk, under several names. That's safe because Hoard never writes into a finished file; it
//! puts a new one in its place.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs, io,
    os::unix::fs::{MetadataExt, symlink},
    path::{Path, PathBuf},
};

use chrono::{SecondsFormat, Utc};
use serde::Serialize;

use crate::{
    error::{Error, Result},
    selection,
    storage::{self, FileRecord, Meta, VERSIONS_DIR},
};

pub struct Version {
    pub sha: String,
    pub dir: PathBuf,
    pub meta: Meta,
}

/// A version as the API shows it.
#[derive(Serialize)]
pub struct VersionView {
    sha: String,
    downloaded_at: Option<String>,
    /// Some of its selected files were never downloaded.
    incomplete: bool,
    path: String,
    file_count: usize,
    size: u64,
    /// What deleting it would free. The rest is shared with other versions.
    own_bytes: u64,
    pinned: bool,
    note: Option<String>,
}

/// A note is a reminder, not a document.
const NOTE_LENGTH: usize = 200;

/// Stands in for a commit nobody wrote down.
const UNKNOWN: &str = "0000000000000000000000000000000000000000";

type Files = BTreeMap<String, FileRecord>;

/// A commit id is a hash, so it can't be a path that leads elsewhere.
pub fn is_sha(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The most recently replaced first.
pub fn list(model: &Path) -> Vec<Version> {
    let mut versions: Vec<_> = fs::read_dir(model.join(VERSIONS_DIR))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let sha = entry.file_name().into_string().ok().filter(|name| is_sha(name))?;
            Some(Version { sha, meta: storage::read_meta(&entry.path())?, dir: entry.path() })
        })
        .collect();
    versions.sort_by(|a, b| b.meta.kept_at.cmp(&a.meta.kept_at));
    versions
}

fn find(model: &Path, sha: &str) -> Result<Version> {
    let version = list(model).into_iter().find(|v| v.sha == sha);
    version.ok_or_else(|| Error::not_found("This version isn't on the shelf"))
}

/// Let a model update by itself, or not.
pub fn set_auto_update(model: &Path, on: bool) -> Result<()> {
    let meta = storage::read_meta(model);
    let mut meta = meta.ok_or_else(|| Error::bad_request("This folder was not downloaded by Hoard"))?;
    if on && meta.pinned {
        return Err(Error::conflict("This model is pinned to its version. Unpin it first"));
    }
    meta.auto_update = on;
    storage::write_meta(model, &meta).map_err(|err| Error::io("write to", model, err))
}

/// Pin the current or an old version, or write a note on it. None leaves things as they are.
pub fn annotate(model: &Path, sha: &str, pinned: Option<bool>, note: Option<&str>) -> Result<()> {
    let current = storage::read_meta(model).filter(|meta| meta.sha.as_deref() == Some(sha));
    let (dir, mut meta) = match current {
        Some(meta) => (model.to_owned(), meta),
        None => find(model, sha).map(|v| (v.dir, v.meta))?,
    };
    if let Some(pinned) = pinned {
        meta.pinned = pinned;
        meta.auto_update &= !pinned;
    }
    if let Some(note) = note {
        let note = note.split_whitespace().collect::<Vec<_>>().join(" ");
        if note.chars().count() > NOTE_LENGTH {
            return Err(Error::bad_request(format!("A note can have up to {NOTE_LENGTH} characters")));
        }
        meta.note = (!note.is_empty()).then_some(note);
    }
    storage::write_meta(&dir, &meta).map_err(|err| Error::io("write to", &dir, err))
}

/// Is this a version someone used? Not if its first download never finished, or if an unfinished
/// update left it as a mix of two (the one before is kept already).
pub fn worth_keeping(meta: &Meta) -> bool {
    (!meta.incomplete || meta.downloaded_at.is_some()) && !meta.mixed
}

/// The files that belong to a version. If not all are recorded (models saved before version 1.0,
/// or an interrupted repair), also those the selection covers.
pub fn paths(dir: &Path, meta: &Meta) -> BTreeSet<String> {
    let mut paths: BTreeSet<_> = meta.files.keys().filter(|path| storage::is_safe_path(path)).cloned().collect();
    if meta.files.is_empty() || meta.incomplete {
        let files = storage::list_files(dir).into_iter().map(|f| f.path);
        paths.extend(files.filter(|path| selection::selected(path, meta.include.as_deref())));
    }
    paths
}

/// Would going from one set of files to another lose anything?
pub fn loses_files(old: &Files, new: &Files) -> bool {
    old.is_empty() || old.iter().any(|(path, record)| new.get(path) != Some(record))
}

/// Keep the model as it is now. Returns where.
pub fn keep(model: &Path, meta: &Meta) -> Result<PathBuf> {
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, false);
    let sha = meta.sha.as_deref().filter(|sha| is_sha(sha)).unwrap_or(UNKNOWN);
    let failed = |err: io::Error| {
        if matches!(err.kind(), io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded) {
            return Error::internal("The disk is full");
        }
        Error::internal(format!(
            "Can't keep the current version ({err}), so nothing was changed. The disk may not support hard links, \
             or the files belong to another user. KEEP_VERSIONS=0 on the server replaces old versions instead."
        ))
    };

    // Built under another name, so a crash never leaves half a version.
    let staging = model.join(VERSIONS_DIR).join(".new");
    let build = || {
        remove_dir(&staging)?;
        fs::create_dir_all(&staging)?;
        for path in paths(model, meta) {
            match link(&model.join(&path), &staging.join(&path)) {
                // Someone deleted it. The record stays, so checking the files will tell.
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                result => result?,
            }
        }
        storage::write_meta(&staging, &Meta { kept_at: Some(now), keep: None, auto_update: false, ..meta.clone() })?;
        let target = model.join(VERSIONS_DIR).join(sha);
        remove_dir(&target)?;
        fs::rename(&staging, &target)?;
        Ok(target)
    };
    build().map_err(|err| {
        let _ = remove_dir(&staging);
        remove_if_empty(model);
        failed(err)
    })
}

/// Give a file a second name. The content isn't copied.
fn link(from: &Path, to: &Path) -> io::Result<()> {
    let kind = fs::symlink_metadata(from)?;
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    if kind.is_symlink() {
        // The owner keeps this file elsewhere.
        return symlink(fs::canonicalize(from)?, to);
    }
    fs::hard_link(from, to)
}

/// Put a kept file into the model, replacing what's there in one step.
pub fn put_in_place(model: &Path, kept: &Path, path: &str) -> io::Result<()> {
    let tmp = storage::parts_dir(model).join(format!("{}.link", uuid::Uuid::new_v4().simple()));
    let target = model.join(path);
    link(kept, &tmp)?;
    let result = target.parent().map_or(Ok(()), fs::create_dir_all).and_then(|()| fs::rename(&tmp, &target));
    // If both names already meant the same file, renaming does nothing and leaves the first.
    let _ = fs::remove_file(&tmp);
    result
}

/// Kept files by content, so an update doesn't download what's still here.
pub fn by_content(model: &Path) -> HashMap<FileRecord, PathBuf> {
    let mut found = HashMap::new();
    for version in list(model) {
        for (path, record) in version.meta.files {
            let file = version.dir.join(&path);
            if record.checksum.is_some()
                && storage::is_safe_path(&path)
                && fs::metadata(&file).is_ok_and(|m| m.is_file() && m.len() == record.size)
            {
                found.insert(record, file);
            }
        }
    }
    found
}

/// Remove files the new version no longer has, if an old version still holds them. With `for_good`,
/// also if none does. Files Hoard didn't download are never touched.
pub fn remove_dropped(model: &Path, old: &Files, new: &Files, for_good: bool) {
    let versions = list(model);
    for (path, record) in old.iter().filter(|(path, _)| !new.contains_key(*path) && storage::is_safe_path(path)) {
        let held = versions
            .iter()
            .any(|v| v.meta.files.get(path) == Some(record) && v.dir.join(path).symlink_metadata().is_ok());
        let expendable = held
            || for_good && fs::symlink_metadata(model.join(path)).is_ok_and(|m| m.is_file() && m.len() == record.size);
        if expendable && fs::remove_file(model.join(path)).is_ok() {
            let parents = Path::new(path).ancestors().skip(1).filter(|p| !p.as_os_str().is_empty());
            for parent in parents {
                let _ = fs::remove_dir(model.join(parent)); // only if empty
            }
        }
    }
}

/// After a repair: old versions shared the damaged file, so they get the good one too.
pub fn share_repaired(model: &Path, repaired: &[String], files: &Files) {
    for version in list(model) {
        for path in repaired.iter().filter(|p| version.meta.files.get(*p).is_some_and(|r| files.get(*p) == Some(r))) {
            if let Err(err) = put_in_place(&version.dir, &model.join(path), path) {
                tracing::warn!("can't repair {path} in {}: {err}", version.dir.display());
            }
        }
        let _ = fs::remove_dir_all(version.dir.join(".cache"));
    }
}

/// Make an old version the current one. The current one is kept in its place, unless it's unfinished.
pub fn restore(model: &Path, sha: &str) -> Result<()> {
    let version = find(model, sha)?;
    let current = storage::read_meta(model);
    if let Some(current) = current.as_ref().filter(|m| worth_keeping(m)) {
        keep(model, current)?;
    }

    let failed = |err| Error::io("restore the old version in", model, err);
    let restored = Meta { kept_at: None, ..version.meta.clone() };
    // Until every file is in place the model counts as unfinished, with no file known to be right.
    let unfinished = Meta { incomplete: true, files: Files::new(), ..restored.clone() };
    storage::write_meta(model, &unfinished).map_err(failed)?;
    for path in paths(&version.dir, &version.meta) {
        match put_in_place(model, &version.dir.join(&path), &path) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            result => result.map_err(failed)?,
        }
    }
    if let Some(current) = current {
        remove_dropped(model, &current.files, &restored.files, false);
    }
    storage::write_meta(model, &restored).map_err(failed)?;
    storage::clean_parts(model);
    delete_dir(model, &version.dir)
}

pub fn delete(model: &Path, sha: &str) -> Result<()> {
    delete_dir(model, &find(model, sha)?.dir)
}

pub fn delete_dir(model: &Path, dir: &Path) -> Result<()> {
    remove_dir(dir).map_err(|err| Error::io("delete", dir, err))?;
    remove_if_empty(model);
    Ok(())
}

/// Once a commit is the current one again, it needn't be kept as an old version too.
pub fn drop_duplicate(model: &Path, current: &Meta) {
    let same = list(model).into_iter().find(|v| current.sha.as_ref() == Some(&v.sha));
    if let Some(same) = same.filter(|v| !loses_files(&v.meta.files, &current.files))
        && let Err(err) = delete_dir(model, &same.dir)
    {
        tracing::warn!("{}", err.message);
    }
}

/// Delete the oldest versions beyond the limit. Pinned ones stay, and don't count.
pub fn prune(model: &Path, limit: usize) {
    for version in list(model).into_iter().filter(|v| !v.meta.pinned).skip(limit) {
        tracing::info!("deleting the old version {}", version.dir.display());
        if let Err(err) = delete_dir(model, &version.dir) {
            tracing::warn!("{}", err.message);
        }
    }
}

fn remove_dir(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn remove_if_empty(model: &Path) {
    let _ = fs::remove_dir(model.join(VERSIONS_DIR));
}

// ---------- sizes ----------

/// Sizes by inode: names of the same file count once.
fn inodes(dir: &Path) -> HashMap<(u64, u64), u64> {
    let files = storage::list_files(dir).into_iter();
    files.filter_map(|f| fs::metadata(dir.join(f.path)).ok()).map(|m| ((m.dev(), m.ino()), m.len())).collect()
}

/// How many versions, and the space they take on top of the model itself.
pub fn totals(model: &Path) -> (usize, u64) {
    let versions = list(model);
    if versions.is_empty() {
        return (0, 0);
    }
    let mut extra: HashMap<_, _> = versions.iter().flat_map(|v| inodes(&v.dir)).collect();
    for inode in inodes(model).keys() {
        extra.remove(inode);
    }
    (versions.len(), extra.values().sum())
}

pub fn views(model: &Path) -> Vec<VersionView> {
    let versions: Vec<_> = list(model).into_iter().map(|v| (inodes(&v.dir), v)).collect();
    let mut names: HashMap<(u64, u64), usize> = HashMap::new();
    for inode in inodes(model).into_keys().chain(versions.iter().flat_map(|(files, _)| files.keys().copied())) {
        *names.entry(inode).or_default() += 1;
    }
    versions
        .into_iter()
        .map(|(files, version)| VersionView {
            incomplete: version.meta.incomplete,
            path: version.dir.to_string_lossy().into_owned(),
            sha: version.sha,
            downloaded_at: version.meta.downloaded_at,
            pinned: version.meta.pinned,
            note: version.meta.note,
            file_count: storage::list_files(&version.dir).len(),
            size: storage::list_files(&version.dir).iter().map(|f| f.size).sum(),
            own_bytes: files.iter().filter(|(inode, _)| names[*inode] == 1).map(|(_, size)| size).sum(),
        })
        .collect()
}
