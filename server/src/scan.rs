//! Which files belong to the index, and walking the workspace folders.
//!
//! Rules: wanted extensions only, `.gitignore`/`.ignore` respected (also
//! without a `.git` directory), hidden entries skipped, built-in excluded
//! directories plus the user's `exclude` globs, symlinks never followed and
//! symlinked files skipped, nothing outside the workspace folders read
//! (no parent or global gitignore either).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::{Match, WalkBuilder};

use crate::config::Config;
use crate::uri::{is_within_native, path_key};

pub const DEFAULT_EXCLUDED_DIRS: &[&str] = &[
    ".git",
    ".svn",
    ".hg",
    ".vs",
    ".vscode",
    ".cache",
    "node_modules",
    "build",
    "out",
    "Debug",
    "Release",
];

#[derive(Debug, Clone)]
pub struct Root {
    pub path: PathBuf,
    pub key: String,
}

impl Root {
    pub fn new(path: PathBuf) -> Root {
        let key = path_key(&path);
        Root { path, key }
    }
}

#[derive(Debug, Clone)]
pub struct Found {
    pub path: PathBuf,
    pub key: String,
    pub mtime: u64,
    pub size: u64,
    pub deprioritized: bool,
}

pub struct FileFilter {
    pub roots: Vec<Root>,
    exts: Vec<String>,
    exclude: GlobSet,
    deprioritize: Vec<String>,
    pub max_size: u64,
}

pub fn mtime_of(md: &std::fs::Metadata) -> u64 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

impl FileFilter {
    pub fn new(cfg: &Config, roots: Vec<Root>) -> FileFilter {
        let mut b = GlobSetBuilder::new();
        for g in &cfg.exclude {
            let g = g.trim().replace('\\', "/");
            match GlobBuilder::new(&g)
                .case_insensitive(cfg!(windows))
                .literal_separator(false)
                .build()
            {
                Ok(glob) => {
                    b.add(glob);
                }
                Err(e) => crate::log_error!("invalid exclude glob {g:?}: {e}"),
            }
        }
        let exclude = b.build().unwrap_or_else(|_| GlobSet::empty());
        FileFilter {
            roots,
            exts: cfg.file_extensions.clone(),
            exclude,
            deprioritize: cfg.deprioritize_folders.clone(),
            max_size: cfg.max_file_size(),
        }
    }

    pub fn ext_ok(&self, path: &Path) -> bool {
        match path.extension() {
            Some(e) => {
                let e = e.to_string_lossy().to_ascii_lowercase();
                self.exts.contains(&e)
            }
            None => false,
        }
    }

    pub fn dir_name_excluded(name: &str) -> bool {
        DEFAULT_EXCLUDED_DIRS
            .iter()
            .any(|d| d.eq_ignore_ascii_case(name))
    }

    fn glob_excluded(&self, rel: &Path, is_dir: bool) -> bool {
        if self.exclude.is_empty() {
            return false;
        }
        let s = rel.to_string_lossy().replace('\\', "/");
        if self.exclude.is_match(&s) {
            return true;
        }
        is_dir && self.exclude.is_match(format!("{s}/"))
    }

    pub fn root_of(&self, key: &str) -> Option<&Root> {
        // Most specific root wins (nested workspace folders).
        self.roots
            .iter()
            .filter(|r| is_within_native(key, &r.key))
            .max_by_key(|r| r.key.len())
    }

    pub fn is_deprioritized(&self, root: &Root, path: &Path) -> bool {
        let rel = path.strip_prefix(&root.path).unwrap_or(path);
        crate::index::is_deprioritized(rel, &self.deprioritize)
    }

    /// Check a single path (from a file event / opened document) against the
    /// same rules as the walker, except `.gitignore` (see [`GitignoreCache`]).
    pub fn accepts(&self, path: &Path) -> Option<&Root> {
        if !self.ext_ok(path) {
            return None;
        }
        let key = path_key(path);
        let root = self.root_of(&key)?;
        let rel = path.strip_prefix(&root.path).ok()?;
        let comps: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if comps.is_empty() || comps.iter().any(|c| c == ".." || c.starts_with('.')) {
            return None;
        }
        if comps[..comps.len() - 1]
            .iter()
            .any(|c| Self::dir_name_excluded(c))
        {
            return None;
        }
        // Excluded by a glob on the file or any parent directory.
        let mut acc = PathBuf::new();
        for (i, c) in comps.iter().enumerate() {
            acc.push(c);
            if self.glob_excluded(&acc, i + 1 < comps.len()) {
                return None;
            }
        }
        Some(root)
    }

    /// Walk all roots. Returns files sorted by path.
    pub fn walk(&self, cancel: &AtomicBool) -> Vec<Found> {
        let mut out = Vec::new();
        for root in &self.roots {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            self.walk_root(root, cancel, &mut out);
        }
        out.sort_by(|a, b| a.key.cmp(&b.key));
        out.dedup_by(|a, b| a.key == b.key);
        out
    }

    fn walk_root(&self, root: &Root, cancel: &AtomicBool, out: &mut Vec<Found>) {
        let root_path = root.path.clone();
        let mut wb = WalkBuilder::new(&root.path);
        wb.follow_links(false)
            .hidden(true)
            .parents(false)
            .git_global(false)
            .git_exclude(true)
            .git_ignore(true)
            .ignore(true)
            .require_git(false)
            .same_file_system(false);
        let rp = root_path.clone();
        let globs = self.exclude.clone();
        wb.filter_entry(move |e| {
            let is_dir = e.file_type().is_some_and(|t| t.is_dir());
            if is_dir && e.depth() > 0 && Self::dir_name_excluded(&e.file_name().to_string_lossy())
            {
                return false;
            }
            if globs.is_empty() || e.depth() == 0 {
                return true;
            }
            let rel = e.path().strip_prefix(&rp).unwrap_or(e.path());
            let s = rel.to_string_lossy().replace('\\', "/");
            !(globs.is_match(&s) || (is_dir && globs.is_match(format!("{s}/"))))
        });
        for entry in wb.build() {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let entry = match entry {
                Ok(e) => e,
                Err(e) => {
                    crate::log_debug!("walk: {e}");
                    continue;
                }
            };
            // Regular files only: symlinks (to files or dirs) are skipped.
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let path = entry.path();
            if !self.ext_ok(path) {
                continue;
            }
            let md = match entry.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            };
            let size = md.len();
            if size > self.max_size {
                crate::log_info!(
                    "skipping {} ({} MB > maxFileSizeMB)",
                    path.display(),
                    size / (1024 * 1024)
                );
                continue;
            }
            out.push(Found {
                key: path_key(path),
                deprioritized: self.is_deprioritized(root, path),
                path: path.to_path_buf(),
                mtime: mtime_of(&md),
                size,
            });
        }
    }
}

/// `.gitignore` / `.ignore` checks for single paths, caching the parsed
/// files per directory. Only files inside the workspace folder are read.
#[derive(Default)]
pub struct GitignoreCache {
    dirs: HashMap<PathBuf, Option<Gitignore>>,
}

impl GitignoreCache {
    fn matcher(&mut self, dir: &Path) -> Option<&Gitignore> {
        self.dirs
            .entry(dir.to_path_buf())
            .or_insert_with(|| {
                let mut b = GitignoreBuilder::new(dir);
                let mut any = false;
                for name in [".gitignore", ".ignore"] {
                    let p = dir.join(name);
                    // Never follow a symlinked ignore file.
                    let real_file =
                        std::fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_file());
                    if real_file {
                        any = true;
                        if let Some(e) = b.add(&p) {
                            crate::log_debug!("{}: {e}", p.display());
                        }
                    }
                }
                if !any {
                    return None;
                }
                b.build().ok()
            })
            .as_ref()
    }

    /// Whether `path` (inside `root`) is ignored by an ignore file between
    /// `root` and the file. Deeper files override shallower ones.
    pub fn is_ignored(&mut self, root: &Path, path: &Path) -> bool {
        let Ok(rel) = path.strip_prefix(root) else {
            return false;
        };
        let mut dirs = vec![root.to_path_buf()];
        let mut acc = root.to_path_buf();
        let comps: Vec<_> = rel.components().collect();
        for c in &comps[..comps.len().saturating_sub(1)] {
            acc.push(c);
            dirs.push(acc.clone());
        }
        let mut ignored = false;
        for d in dirs {
            if let Some(m) = self.matcher(&d) {
                match m.matched_path_or_any_parents(path, false) {
                    Match::Ignore(_) => ignored = true,
                    Match::Whitelist(_) => ignored = false,
                    Match::None => {}
                }
            }
        }
        ignored
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn setup() -> (tempfile::TempDir, FileFilter) {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        for p in [
            "src/a.c",
            "src/a.h",
            "src/readme.txt",
            "build/gen.c",
            "Debug/x.c",
            "node_modules/m.c",
            ".hidden/h.c",
            "gen/skip.c",
            "ign/i.c",
            "keep/k.inc",
            "deep/x/y/z.C",
        ] {
            let full = r.join(p);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(&full, b"int x;").unwrap();
        }
        fs::write(r.join(".gitignore"), b"ign/\n").unwrap();
        fs::write(r.join("big.c"), vec![b' '; 2 * 1024 * 1024]).unwrap();
        let cfg = Config {
            exclude: vec!["gen/**".into()],
            max_file_size_mb: 1.0,
            ..Config::default()
        };
        let f = FileFilter::new(&cfg, vec![Root::new(r.to_path_buf())]);
        (d, f)
    }

    #[test]
    fn walk_applies_all_rules() {
        let (d, f) = setup();
        let found = f.walk(&AtomicBool::new(false));
        let mut rels: Vec<String> = found
            .iter()
            .map(|x| {
                x.path
                    .strip_prefix(d.path())
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        rels.sort();
        assert_eq!(
            rels,
            vec!["deep/x/y/z.C", "keep/k.inc", "src/a.c", "src/a.h"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_not_followed() {
        let (d, f) = setup();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret.c"), b"int secret;").unwrap();
        std::os::unix::fs::symlink(outside.path(), d.path().join("link_dir")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret.c"), d.path().join("link.c"))
            .unwrap();
        let found = f.walk(&AtomicBool::new(false));
        assert!(found
            .iter()
            .all(|x| !x.path.to_string_lossy().contains("secret") && !x.path.ends_with("link.c")));
    }

    #[test]
    fn single_path_checks() {
        let (d, f) = setup();
        let r = d.path();
        assert!(f.accepts(&r.join("src/a.c")).is_some());
        assert!(f.accepts(&r.join("src/readme.txt")).is_none());
        assert!(f.accepts(&r.join("build/gen.c")).is_none());
        assert!(f.accepts(&r.join("gen/skip.c")).is_none());
        assert!(f.accepts(&r.join(".hidden/h.c")).is_none());
        assert!(f.accepts(Path::new("/elsewhere/a.c")).is_none());
        let mut gi = GitignoreCache::default();
        assert!(gi.is_ignored(r, &r.join("ign/i.c")));
        assert!(!gi.is_ignored(r, &r.join("src/a.c")));
    }

    #[test]
    fn deprioritized_flag() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir_all(d.path().join("tests")).unwrap();
        fs::write(d.path().join("tests/t.c"), b"").unwrap();
        fs::write(d.path().join("m.c"), b"").unwrap();
        let f = FileFilter::new(&Config::default(), vec![Root::new(d.path().to_path_buf())]);
        let found = f.walk(&AtomicBool::new(false));
        let t = found.iter().find(|x| x.path.ends_with("t.c")).unwrap();
        let m = found.iter().find(|x| x.path.ends_with("m.c")).unwrap();
        assert!(t.deprioritized && !m.deprioritized);
    }
}
