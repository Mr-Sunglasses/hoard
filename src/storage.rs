//! The models folder. There's no database: each model is a folder, and the folder is the state.
//!
//! ```text
//! MODELS_DIR/<org>__<name>/              the repo's files, in their normal layout
//! MODELS_DIR/<org>__<name>/.hoard.json   what Hoard downloaded (repo, commit, selection, checksums)
//! MODELS_DIR/<org>__<name>/.cache/hoard/ unfinished files, kept so a download can resume
//! ```

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::error::{Error, Result};

pub const META_FILE: &str = ".hoard.json";
const CACHE_DIR: &str = ".cache";

// ---------- names ----------

/// "Qwen/Qwen2.5-7B" → "Qwen__Qwen2.5-7B"
pub fn folder_for(repo_id: &str) -> String {
    repo_id.replace('/', "__")
}

/// Folder for a name that came from a URL. A single, non-hidden path component can't leave `models_dir`.
/// (The folder itself may be a symlink the owner made, e.g. to a second disk.)
pub fn model_dir(models_dir: &Path, name: &str) -> Result<PathBuf> {
    if name.is_empty() || name.starts_with('.') || name.contains(['/', '\\', '\0']) {
        return Err(Error::bad_request("Invalid model name"));
    }
    Ok(models_dir.join(name))
}

pub fn existing_model_dir(models_dir: &Path, name: &str) -> Result<PathBuf> {
    let path = model_dir(models_dir, name)?;
    if path.is_dir() { Ok(path) } else { Err(Error::not_found("Not found")) }
}

/// Can this repo path be written inside a model folder? Refuses anything that would escape it
/// or overwrite Hoard's own files.
pub fn is_safe_path(path: &str) -> bool {
    !path.contains('\0')
        && !path.starts_with(META_FILE)
        && path.split('/').next() != Some(CACHE_DIR)
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

// ---------- metadata ----------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct FileRecord {
    pub size: u64,
    /// "sha256:…" or "git:…" (see `Checksum`), as verified when the file was saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checksum: Option<String>,
}

/// `.hoard.json`. Files written by older versions lack `complete` and `files`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Meta {
    #[serde(default)]
    pub repo_id: String,
    /// The branch asked for.
    #[serde(default = "main_branch")]
    pub revision: String,
    /// The exact commit downloaded.
    pub sha: Option<String>,
    /// The file selection; None means the whole repo.
    pub include: Option<Vec<String>>,
    pub license: Option<String>,
    pub pipeline_tag: Option<String>,
    pub library_name: Option<String>,
    #[serde(default)]
    pub gated: bool,
    pub downloaded_at: Option<String>,
    /// False from the moment a download starts until every file is in place.
    #[serde(default = "yes")]
    pub complete: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub files: BTreeMap<String, FileRecord>,
    /// Anything Hoard doesn't know is kept as it is.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn yes() -> bool {
    true
}

fn main_branch() -> String {
    "main".into()
}

/// The folder's `.hoard.json`, or None for folders Hoard didn't download.
pub fn read_meta(dir: &Path) -> Option<Meta> {
    let mut meta: Meta = serde_json::from_slice(&fs::read(dir.join(META_FILE)).ok()?).ok()?;
    if meta.repo_id.is_empty() {
        return None;
    }
    // Older versions treated an empty selection as the whole repo.
    meta.include = meta.include.filter(|patterns| !patterns.is_empty());
    Some(meta)
}

pub fn write_meta(dir: &Path, meta: &Meta) -> io::Result<()> {
    write_atomic(&dir.join(META_FILE), &serde_json::to_vec_pretty(meta)?, 0o644)
}

/// Write through a temporary file, so a crash or a full disk never leaves half a file.
pub fn write_atomic(path: &Path, content: &[u8], mode: u32) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let _ = fs::remove_file(&tmp); // a leftover could have wider permissions
    let write = || {
        let mut file = OpenOptions::new().write(true).create_new(true).mode(mode).open(&tmp)?;
        file.write_all(content)?;
        file.sync_all()?;
        fs::rename(&tmp, path)
    };
    write().inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

// ---------- unfinished files ----------

pub fn parts_dir(dir: &Path) -> PathBuf {
    dir.join(CACHE_DIR).join("hoard")
}

/// Leftovers of the old Python backend, which could never resume them.
fn legacy_parts(dir: &Path) -> impl Iterator<Item = (PathBuf, fs::Metadata)> {
    dir_files(&dir.join(CACHE_DIR).join("huggingface").join("download"))
        .filter(|(path, _)| path.extension().is_some_and(|e| e == "incomplete"))
}

fn dir_files(dir: &Path) -> impl Iterator<Item = (PathBuf, fs::Metadata)> + use<> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some((e.path(), e.metadata().ok()?)))
        .filter(|(_, m)| m.is_file())
}

/// Bytes held by unfinished files.
pub fn partial_bytes(dir: &Path) -> u64 {
    dir_files(&parts_dir(dir)).chain(legacy_parts(dir)).map(|(_, m)| m.len()).sum()
}

/// After a finished download nothing needs resuming, so the space can be freed.
pub fn clean_parts(dir: &Path) {
    let _ = fs::remove_dir_all(parts_dir(dir));
    let _ = fs::remove_dir(dir.join(CACHE_DIR)); // only if empty
    // Another tool could be downloading here with huggingface_hub, so only take old ones.
    let an_hour_ago = SystemTime::now() - Duration::from_secs(3600);
    for (path, meta) in legacy_parts(dir) {
        if meta.modified().is_ok_and(|t| t < an_hour_ago) {
            let _ = fs::remove_file(path);
        }
    }
}

// ---------- scanning ----------

/// File extension → the format name shown in the UI.
fn format_of(path: &str) -> Option<&'static str> {
    let extension = path.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match extension.as_str() {
        "safetensors" => "safetensors",
        "gguf" => "gguf",
        "bin" => "bin",
        "pt" | "pth" => "pytorch",
        "onnx" => "onnx",
        "h5" | "keras" => "keras",
        "msgpack" => "flax",
        "mlmodel" => "coreml",
        "tflite" => "tflite",
        _ => return None,
    })
}

#[derive(Serialize)]
pub struct FileEntry {
    pub path: String,
    pub size: u64,
}

/// Every file of a model, sorted by path, without Hoard's own files.
/// Symlinked files count; symlinked subfolders aren't followed, since they could loop.
pub fn list_files(dir: &Path) -> Vec<FileEntry> {
    fn walk(dir: &Path, prefix: &str, out: &mut Vec<FileEntry>) {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                if name != CACHE_DIR {
                    walk(&entry.path(), &format!("{prefix}{name}/"), out);
                }
            } else if name != META_FILE
                && let Ok(meta) = fs::metadata(entry.path())
                && meta.is_file()
            {
                out.push(FileEntry { path: format!("{prefix}{name}"), size: meta.len() });
            }
        }
    }
    let mut files = Vec::new();
    walk(dir, "", &mut files);
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
}

/// One library entry: the saved metadata plus what's actually on disk.
pub fn summarize(dir: &Path, downloading: bool) -> Value {
    let name = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let meta = read_meta(dir);
    let files = list_files(dir);
    let formats: BTreeSet<_> = files.iter().filter_map(|f| format_of(&f.path)).collect();

    let mut entry = match meta.as_ref().map(serde_json::to_value) {
        Some(Ok(Value::Object(fields))) => fields,
        _ => Map::new(),
    };
    entry.remove("files"); // checksums: too long for a listing
    let repo_id = meta.as_ref().map_or_else(|| name.replace("__", "/"), |m| m.repo_id.clone());
    for (key, value) in [
        ("name", json!(name)),
        ("repo_id", json!(repo_id)),
        ("managed", json!(meta.is_some())), // false for folders copied in by hand
        ("complete", json!(meta.is_none_or(|m| m.complete))),
        ("size", json!(files.iter().map(|f| f.size).sum::<u64>())),
        ("partial_bytes", json!(partial_bytes(dir))),
        ("file_count", json!(files.len())),
        ("formats", json!(formats)),
        ("downloading", json!(downloading)),
    ] {
        entry.insert(key.into(), value);
    }
    Value::Object(entry)
}

/// Every model folder, sorted by name. Hidden folders (like .hf-home) are skipped.
pub fn model_folders(models_dir: &Path) -> Result<Vec<PathBuf>> {
    fs::create_dir_all(models_dir).map_err(|e| Error::io("create", models_dir, e))?;
    let mut folders: Vec<_> = fs::read_dir(models_dir)
        .map_err(|e| Error::io("read", models_dir, e))?
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    folders.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    Ok(folders)
}

#[derive(Serialize)]
pub struct Disk {
    pub total: u64,
    pub used: u64,
    pub free: u64,
}

pub fn disk_usage(path: &Path) -> Result<Disk> {
    let fs = rustix::fs::statvfs(path).map_err(|e| Error::io("read disk space of", path, e.into()))?;
    Ok(Disk {
        total: fs.f_blocks * fs.f_frsize,
        used: (fs.f_blocks - fs.f_bfree) * fs.f_frsize,
        free: fs.f_bavail * fs.f_frsize,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_could_escape_are_refused() {
        for bad in ["", ".", "..", ".hf-home", "a/b", "..\\x", "a\0b"] {
            assert!(model_dir(Path::new("/models"), bad).is_err(), "{bad:?}");
        }
        assert!(model_dir(Path::new("/models"), "org__name").is_ok());
    }

    #[test]
    fn repo_paths_that_could_escape_are_refused() {
        for bad in ["", "/etc/passwd", "../x", "a/../b", "a//b", ".hoard.json", ".cache/x", "a/"] {
            assert!(!is_safe_path(bad), "{bad:?}");
        }
        for good in ["config.json", "onnx/model.onnx", ".gitattributes", "a..b/c"] {
            assert!(is_safe_path(good), "{good:?}");
        }
    }

    #[test]
    fn reads_metadata_from_the_python_version() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join(META_FILE),
            r#"{"repo_id":"o/m","revision":"main","sha":"abc","include":["*.json"],"license":"mit",
                "pipeline_tag":null,"library_name":null,"gated":false,"downloaded_at":"2026-11-12T16:03:44+00:00",
                "mine":1}"#,
        )
        .unwrap();
        let meta = read_meta(dir.path()).unwrap();
        assert!(meta.complete);
        write_meta(dir.path(), &meta).unwrap();
        assert_eq!(read_meta(dir.path()).unwrap().extra["mine"], 1);
    }

    #[test]
    fn broken_metadata_means_added_by_hand() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(META_FILE), "{\"repo_id\": \"o/").unwrap();
        assert!(read_meta(dir.path()).is_none());
        assert_eq!(summarize(dir.path(), false)["managed"], false);
    }
}
