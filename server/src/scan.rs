//! Which files belong to the index, and walking the workspace folders.
//!
//! Rules: wanted extensions only, `.gitignore`/`.ignore`/`.git/info/exclude`
//! respected (also without a `.git` directory), hidden entries skipped,
//! built-in excluded directories plus the user's `exclude` globs, symlinks
//! never followed (neither files, directories nor ignore files) and nothing
//! outside the workspace folders read (no parent or global gitignore, no
//! `.git` file of a worktree or submodule either). A full walk and the check
//! of a single path share the same code.

use std::collections::HashMap;
use std::fs::{File, Metadata};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::Match;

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

/// An ignore file larger than this is not one.
const MAX_IGNORE_FILE: u64 = 4 * 1024 * 1024;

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

    /// Components of `path` below this folder; `None` if it is not inside
    /// (or contains `..`). Compared by key: on Windows the same file may be
    /// spelled `C:\\Repo\\a.c` or `c:\\repo\\A.C`.
    pub fn relative(&self, path: &Path) -> Option<PathBuf> {
        if !is_within_native(&path_key(path), &self.key) {
            return None;
        }
        let rel: PathBuf = path
            .components()
            .skip(self.path.components().count())
            .collect();
        rel.components()
            .all(|c| matches!(c, Component::Normal(_)))
            .then_some(rel)
    }
}

#[derive(Debug, Clone)]
pub struct Found {
    pub path: PathBuf,
    pub key: String,
    pub mtime: u64,
    pub size: u64,
    pub deprioritized: bool,
    pub preferred: bool,
}

/// What a walk found.
#[derive(Debug, Default)]
pub struct Walked {
    /// Files of the index, sorted by key.
    pub files: Vec<Found>,
    /// Keys of directories that exist but could not be listed (locked, no
    /// permission, network trouble): nothing is known about their files.
    pub unreadable: Vec<String>,
}

pub struct FileFilter {
    pub roots: Vec<Root>,
    exts: Vec<String>,
    exclude: GlobSet,
    prefer: GlobSet,
    deprioritize: Vec<String>,
    pub max_size: u64,
}

pub fn mtime_of(md: &Metadata) -> u64 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

/// The file or directory is gone (as opposed to: cannot be accessed now).
pub fn is_missing(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

fn is_real_file(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_file())
}

/// Hidden for the operating system: a leading dot, or the attribute on
/// Windows.
fn is_hidden(name: &str, md: Option<&Metadata>) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 2;
        if md.is_some_and(|m| m.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0) {
            return true;
        }
    }
    #[cfg(not(windows))]
    let _ = md;
    name.starts_with('.')
}

/// Open a regular file of at most `max` bytes, read-only. (On Windows the
/// handle shares reading, writing, renaming and deleting.)
pub fn open_file(path: &Path, max: u64) -> io::Result<(File, u64)> {
    let f = File::open(path)?;
    let md = f.metadata()?;
    if !md.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    if md.len() > max {
        return Err(too_large());
    }
    Ok((f, md.len()))
}

fn too_large() -> io::Error {
    io::Error::new(io::ErrorKind::FileTooLarge, "larger than maxFileSizeMB")
}

/// Text of a source file as VS Code shows it: without a byte order mark,
/// UTF-16 (recognized by its mark) converted, everything else as it is.
/// The file is closed on return.
pub fn read_text(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    let (f, len) = open_file(path, max)?;
    let mut buf = Vec::with_capacity(len as usize + 1);
    // The file may be growing right now.
    f.take(max.saturating_add(1)).read_to_end(&mut buf)?;
    if buf.len() as u64 > max {
        return Err(too_large());
    }
    Ok(crate::text::decode_bom(buf))
}

/// Whether `path` may be read now: a regular file of at most `max` bytes
/// inside one of the workspace folders, with no symlink on the way from that
/// folder to the file. Checked right before every read of an indexed file,
/// which may have changed since.
pub fn readable(path: &Path, roots: &[Root], max: u64) -> bool {
    let key = path_key(path);
    let Some((root, rel)) = roots
        .iter()
        .filter(|r| is_within_native(&key, &r.key))
        .max_by_key(|r| r.key.len())
        .and_then(|r| Some((r, r.relative(path)?)))
    else {
        return false;
    };
    let mut cur = root.path.clone();
    let n = rel.components().count();
    for (i, c) in rel.components().enumerate() {
        cur.push(c);
        let Ok(md) = std::fs::symlink_metadata(&cur) else {
            return false;
        };
        let ok = if i + 1 < n {
            md.file_type().is_dir()
        } else {
            md.file_type().is_file() && md.len() <= max
        };
        if !ok {
            return false;
        }
    }
    n > 0
}

/// Ignore rules that apply inside one directory, linked to those of its
/// parent directory. Same precedence as git and ripgrep: deeper files win,
/// `.ignore` over `.gitignore` over `.git/info/exclude`, and the rules of a
/// repository do not reach into a nested one.
struct Rules {
    parent: Option<Rc<Rules>>,
    /// This directory, relative to the workspace folder.
    dir: PathBuf,
    ignore: Option<Gitignore>,
    git: Option<Gitignore>,
    exclude: Option<Gitignore>,
    has_git: bool,
}

/// Parse an ignore file (never through a symlink).
fn ignore_file(path: &Path) -> Option<Gitignore> {
    if !is_real_file(path) {
        return None;
    }
    let bytes = match read_text(path, MAX_IGNORE_FILE) {
        Ok(b) => b,
        Err(e) => {
            crate::log_info!("cannot read {}: {e}", path.display());
            return None;
        }
    };
    // Candidates are given relative to the directory of the file.
    let mut b = GitignoreBuilder::new("");
    let _ = b.case_insensitive(cfg!(windows));
    for line in String::from_utf8_lossy(&bytes).lines() {
        if let Err(e) = b.add_line(None, line) {
            crate::log_debug!("{}: {e}", path.display());
        }
    }
    b.build().ok().filter(|g| !g.is_empty())
}

impl Rules {
    fn load(root: &Root, dir: PathBuf, parent: Option<Rc<Rules>>) -> Rules {
        let full = root.path.join(&dir);
        let git = full.join(".git");
        let git_md = std::fs::symlink_metadata(&git).ok();
        let exclude = if git_md.as_ref().is_some_and(|m| m.file_type().is_dir()) {
            let info = git.join("info");
            std::fs::symlink_metadata(&info)
                .is_ok_and(|m| m.file_type().is_dir())
                .then(|| ignore_file(&info.join("exclude")))
                .flatten()
        } else {
            None
        };
        Rules {
            ignore: ignore_file(&full.join(".ignore")),
            git: ignore_file(&full.join(".gitignore")),
            exclude,
            has_git: git_md.is_some(),
            parent,
            dir,
        }
    }

    /// Whether `rel` (an entry of this directory, relative to the workspace
    /// folder) is ignored. Its parent directories are not looked at.
    fn ignored(&self, rel: &Path, is_dir: bool) -> bool {
        let mut hits: [Option<bool>; 3] = [None; 3];
        let mut saw_git = false;
        let mut cur = Some(self);
        while let Some(r) = cur {
            if let Ok(p) = rel.strip_prefix(&r.dir) {
                for (k, g) in [&r.ignore, &r.git, &r.exclude].into_iter().enumerate() {
                    let Some(g) = g else { continue };
                    if hits[k].is_some() || k > 0 && saw_git {
                        continue;
                    }
                    hits[k] = match g.matched(p, is_dir) {
                        Match::Ignore(_) => Some(true),
                        Match::Whitelist(_) => Some(false),
                        Match::None => None,
                    };
                }
            }
            saw_git |= r.has_git;
            cur = r.parent.as_deref();
        }
        hits.into_iter().flatten().next().unwrap_or(false)
    }
}

/// Ignore rules of the directories visited during one update, so that every
/// ignore file is read once.
#[derive(Default)]
pub struct RuleCache {
    dirs: HashMap<(String, PathBuf), Rc<Rules>>,
}

impl RuleCache {
    /// Rules inside the directory `dir` (relative) of `root`.
    fn get(&mut self, root: &Root, dir: &Path) -> Rc<Rules> {
        let slot = (root.key.clone(), dir.to_path_buf());
        if let Some(r) = self.dirs.get(&slot) {
            return r.clone();
        }
        // Outermost first (`ancestors` ends with ""); no recursion.
        let mut dirs: Vec<&Path> = dir.ancestors().collect();
        dirs.reverse();
        let mut rules: Option<Rc<Rules>> = None;
        for d in dirs {
            let r = self
                .dirs
                .entry((root.key.clone(), d.to_path_buf()))
                .or_insert_with(|| Rc::new(Rules::load(root, d.to_path_buf(), rules.take())));
            rules = Some(r.clone());
        }
        rules.unwrap_or_else(|| Rc::new(Rules::load(root, PathBuf::new(), None)))
    }
}

/// What a changed path means for the index.
#[derive(Debug)]
pub enum Change {
    /// Not a file of the index (any more), nor is anything below it.
    Remove,
    /// A file to (re-)index if it differs from the indexed state.
    File(Found),
    /// A directory whose files may have changed.
    Dir,
    /// An ignore file: other files may have become (un)wanted.
    Rules,
    /// Cannot be accessed at the moment.
    Busy,
}

impl FileFilter {
    pub fn new(cfg: &Config, roots: Vec<Root>) -> FileFilter {
        let mut unique: Vec<Root> = Vec::new();
        for r in roots {
            if !unique.iter().any(|u| u.key == r.key) {
                unique.push(r);
            }
        }
        FileFilter {
            roots: unique,
            exts: cfg.file_extensions.clone(),
            exclude: glob_set(&cfg.exclude, "exclude"),
            prefer: glob_set(&cfg.prefer_paths, "preferPaths"),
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

    /// Whether a file matches `preferPaths`, by itself or with one of its
    /// folders.
    pub fn is_preferred(&self, path: &Path) -> bool {
        !self.prefer.is_empty()
            && self
                .root_of(&path_key(path))
                .and_then(|r| r.relative(path))
                .is_some_and(|rel| self.rel_preferred(&rel))
    }

    fn rel_preferred(&self, rel: &Path) -> bool {
        let mut up = rel.ancestors();
        up.next()
            .is_some_and(|f| glob_match(&self.prefer, f, false))
            || up.any(|d| d != Path::new("") && glob_match(&self.prefer, d, true))
    }

    pub fn root_of(&self, key: &str) -> Option<&Root> {
        // Most specific root wins (nested workspace folders).
        self.roots
            .iter()
            .filter(|r| is_within_native(key, &r.key))
            .max_by_key(|r| r.key.len())
    }

    /// Whether an entry of an indexed directory is skipped, whatever it
    /// contains. `rel` is relative to the workspace folder.
    fn skipped(&self, rel: &Path, name: &str, is_dir: bool, md: Option<&Metadata>) -> bool {
        is_hidden(name, md)
            || is_dir && Self::dir_name_excluded(name)
            || glob_match(&self.exclude, rel, is_dir)
    }

    /// Cheap check, by name only: can this path matter to the index? Used to
    /// drop file events of build outputs, `.git` and the like.
    pub fn may_matter(&self, path: &Path) -> bool {
        let Some(rel) = self.root_of(&path_key(path)).and_then(|r| r.relative(path)) else {
            return false;
        };
        let comps: Vec<_> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect();
        let Some((last, dirs)) = comps.split_last() else {
            return true; // the workspace folder itself
        };
        !dirs
            .iter()
            .any(|d| d.starts_with('.') || Self::dir_name_excluded(d))
            && (is_ignore_file(last) || !last.starts_with('.'))
    }

    fn found(&self, path: PathBuf, rel: &Path, md: &Metadata) -> Option<Found> {
        let size = md.len();
        if size > self.max_size {
            crate::log_info!(
                "skipping {} ({} MB > maxFileSizeMB)",
                path.display(),
                size / (1024 * 1024)
            );
            return None;
        }
        Some(Found {
            key: path_key(&path),
            deprioritized: crate::index::is_deprioritized(rel, &self.deprioritize),
            preferred: self.rel_preferred(rel),
            path,
            mtime: mtime_of(md),
            size,
        })
    }

    /// Look at one changed path (file event, opened or saved document) with
    /// exactly the rules of [`FileFilter::walk`].
    pub fn check(&self, path: &Path, cache: &mut RuleCache) -> Change {
        let Some((root, rel)) = self
            .root_of(&path_key(path))
            .and_then(|r| Some((r, r.relative(path)?)))
        else {
            return Change::Remove;
        };
        let n = rel.components().count();
        if n == 0 {
            return Change::Dir;
        }
        let mut full = root.path.clone();
        let mut cur = PathBuf::new();
        for (i, c) in rel.components().enumerate() {
            let parent = cur.clone();
            full.push(c);
            cur.push(c);
            let last = i + 1 == n;
            let name = c.as_os_str().to_string_lossy();
            if last && is_ignore_file(&name) {
                return Change::Rules; // also when it was deleted
            }
            let md = match std::fs::symlink_metadata(&full) {
                Ok(m) => m,
                Err(e) if is_missing(&e) => return Change::Remove,
                Err(e) => {
                    crate::log_debug!("{}: {e}", full.display());
                    return Change::Busy;
                }
            };
            let (is_dir, is_file) = (md.file_type().is_dir(), md.file_type().is_file());
            if !is_dir && !(last && is_file) {
                return Change::Remove; // a symlink, a device, ...
            }
            if self.skipped(&cur, &name, is_dir, Some(&md))
                || is_file && !self.ext_ok(&cur)
                || cache.get(root, &parent).ignored(&cur, is_dir)
            {
                return Change::Remove;
            }
            if last {
                return match is_file {
                    true => self
                        .found(full, &rel, &md)
                        .map_or(Change::Remove, Change::File),
                    false => Change::Dir,
                };
            }
        }
        Change::Remove
    }

    /// Walk all workspace folders.
    pub fn walk(&self, cancel: &AtomicBool) -> Walked {
        let mut out = Walked::default();
        let mut cache = RuleCache::default();
        for root in &self.roots {
            self.walk_from(root, PathBuf::new(), cancel, &mut cache, &mut out);
        }
        out.sort();
        out
    }

    /// Walk one directory for which [`FileFilter::check`] said `Dir`.
    pub fn walk_dir(&self, dir: &Path, cancel: &AtomicBool, cache: &mut RuleCache) -> Walked {
        let mut out = Walked::default();
        if let Some((root, rel)) = self
            .root_of(&path_key(dir))
            .and_then(|r| Some((r, r.relative(dir)?)))
        {
            self.walk_from(root, rel, cancel, cache, &mut out);
        }
        out.sort();
        out
    }

    fn walk_from(
        &self,
        root: &Root,
        start: PathBuf,
        cancel: &AtomicBool,
        cache: &mut RuleCache,
        out: &mut Walked,
    ) {
        // Workspace folders inside this one are walked on their own.
        let nested: Vec<&str> = self
            .roots
            .iter()
            .filter(|r| r.key != root.key && is_within_native(&r.key, &root.key))
            .map(|r| r.key.as_str())
            .collect();
        let parent = start.parent().map(|p| cache.get(root, p));
        let mut todo: Vec<(PathBuf, Option<Rc<Rules>>)> = vec![(start, parent)];
        while let Some((dir, parent)) = todo.pop() {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let full = root.path.join(&dir);
            // Listed at once: an open directory handle would keep the
            // directory from being deleted or renamed on Windows.
            let entries: Vec<std::fs::DirEntry> =
                match std::fs::read_dir(&full).and_then(|rd| rd.collect::<io::Result<Vec<_>>>()) {
                    Ok(v) => v,
                    Err(e) => {
                        crate::log_info!("cannot list {}: {e}", full.display());
                        if !is_missing(&e) || dir.as_os_str().is_empty() {
                            out.unreadable.push(path_key(&full));
                        }
                        continue;
                    }
                };
            let rules = Rc::new(Rules::load(root, dir.clone(), parent));
            for e in entries {
                // Never follows symlinks; those are neither file nor dir.
                let Ok(t) = e.file_type() else { continue };
                let (is_dir, is_file) = (t.is_dir(), t.is_file());
                if !is_dir && !is_file {
                    continue;
                }
                let os_name = e.file_name();
                let rel = dir.join(&os_name);
                if is_file && !self.ext_ok(&rel) {
                    continue;
                }
                let name = os_name.to_string_lossy();
                // Free of charge on Windows, a system call elsewhere.
                let md = if is_file || cfg!(windows) {
                    e.metadata().ok()
                } else {
                    None
                };
                if self.skipped(&rel, &name, is_dir, md.as_ref()) || rules.ignored(&rel, is_dir) {
                    continue;
                }
                if is_dir {
                    if nested.is_empty() || !nested.contains(&path_key(&e.path()).as_str()) {
                        todo.push((rel, Some(rules.clone())));
                    }
                } else if let Some(md) = md {
                    out.files.extend(self.found(e.path(), &rel, &md));
                }
            }
        }
    }
}

impl Walked {
    fn sort(&mut self) {
        self.files.sort_by(|a, b| a.key.cmp(&b.key));
        self.files.dedup_by(|a, b| a.key == b.key);
    }

    /// Whether `key` lies in a directory that could not be listed.
    pub fn unknown(&self, key: &str) -> bool {
        self.unreadable.iter().any(|d| is_within_native(key, d))
    }
}

fn is_ignore_file(name: &str) -> bool {
    matches!(name, ".gitignore" | ".ignore")
}

/// Compile the globs of a setting; invalid ones are logged and dropped.
/// `rel`: relative to the workspace folder.
fn glob_match(set: &GlobSet, rel: &Path, is_dir: bool) -> bool {
    if set.is_empty() {
        return false;
    }
    let s = rel.to_string_lossy().replace('\\', "/");
    set.is_match(&s) || is_dir && set.is_match(format!("{s}/"))
}

fn glob_set(globs: &[String], setting: &str) -> GlobSet {
    let mut b = GlobSetBuilder::new();
    for g in globs {
        let g = g.trim().replace('\\', "/");
        match GlobBuilder::new(&g)
            .case_insensitive(cfg!(windows))
            .literal_separator(false)
            .build()
        {
            Ok(glob) => {
                b.add(glob);
            }
            Err(e) => crate::log_error!("invalid {setting} glob {g:?}: {e}"),
        }
    }
    b.build().unwrap_or_else(|_| GlobSet::empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A workspace with these files; a name ending in `/` is a directory.
    fn ws(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("ws");
        fs::create_dir(&root).unwrap();
        for (p, text) in files {
            let full = root.join(p);
            if p.ends_with('/') {
                fs::create_dir_all(full).unwrap();
            } else {
                fs::create_dir_all(full.parent().unwrap()).unwrap();
                fs::write(&full, text).unwrap();
            }
        }
        (d, root)
    }

    fn filter(cfg: Config, roots: &[&Path]) -> FileFilter {
        FileFilter::new(
            &cfg,
            roots.iter().map(|r| Root::new(r.to_path_buf())).collect(),
        )
    }

    fn rels(w: &Walked, root: &Path) -> Vec<String> {
        let mut v: Vec<String> = w
            .files
            .iter()
            .map(|x| {
                let rel = x.path.strip_prefix(root).unwrap_or(&x.path);
                rel.to_string_lossy().replace('\\', "/")
            })
            .collect();
        v.sort();
        v
    }

    fn walk(f: &FileFilter) -> Walked {
        f.walk(&AtomicBool::new(false))
    }

    /// The full walk and the check of every single path must agree.
    fn both_agree(f: &FileFilter, root: &Path) -> Vec<String> {
        let walked = rels(&walk(f), root);
        let mut all = Vec::new();
        let mut todo = vec![root.to_path_buf()];
        while let Some(d) = todo.pop() {
            for e in fs::read_dir(d).unwrap() {
                let e = e.unwrap();
                if e.file_type().unwrap().is_dir() {
                    todo.push(e.path());
                }
                all.push(e.path());
            }
        }
        let mut cache = RuleCache::default();
        let mut single: Vec<String> = all
            .iter()
            .filter(|p| matches!(f.check(p, &mut cache), Change::File(_)))
            .map(|p| {
                let rel = p.strip_prefix(root).unwrap();
                rel.to_string_lossy().replace('\\', "/")
            })
            .collect();
        single.sort();
        assert_eq!(walked, single, "walk() and check() differ");
        for p in &all {
            if matches!(f.check(p, &mut cache), Change::File(_)) {
                assert!(f.may_matter(p), "{}", p.display());
            }
        }
        walked
    }

    #[test]
    fn walk_applies_all_rules() {
        let big = " ".repeat(2 * 1024 * 1024);
        let (_d, r) = ws(&[
            ("src/a.c", ""),
            ("src/a.h", ""),
            ("src/readme.txt", ""),
            ("build/gen.c", ""),
            ("Debug/x.c", ""),
            ("node_modules/m.c", ""),
            (".hidden/h.c", ""),
            ("src/.hidden.c", ""),
            ("gen/skip.c", ""),
            ("ign/i.c", ""),
            ("keep/k.inc", ""),
            ("deep/x/y/z.C", ""),
            (".gitignore", "ign/\n"),
            ("big.c", &big),
        ]);
        let cfg = Config {
            exclude: vec!["gen/**".into()],
            max_file_size_mb: 1.0,
            ..Config::default()
        };
        let f = filter(cfg, &[&r]);
        assert_eq!(
            both_agree(&f, &r),
            ["deep/x/y/z.C", "keep/k.inc", "src/a.c", "src/a.h"]
        );
        let mut c = RuleCache::default();
        assert!(matches!(
            f.check(Path::new("/elsewhere/a.c"), &mut c),
            Change::Remove
        ));
        assert!(!f.may_matter(&r.join("build/gen.c")));
        assert!(!f.may_matter(&r.join(".git/index")));
        assert!(f.may_matter(&r.join("src")));
        assert!(f.may_matter(&r.join("src/.gitignore")));
    }

    #[test]
    fn ignore_files_follow_the_git_rules() {
        let (_d, r) = ws(&[
            // Deeper files win; a directory that is ignored stays ignored.
            (".gitignore", "\u{feff}*.inc\ngone/\n/top.c\nsub/one.c\n"),
            ("a.inc", ""),
            ("top.c", ""),
            ("sub/top.c", ""),
            ("sub/one.c", ""),
            ("sub/.gitignore", "!keep.inc\n"),
            ("sub/keep.inc", ""),
            ("sub/other.inc", ""),
            ("gone/.gitignore", "!*.c\n"),
            ("gone/x.c", ""),
            // `.ignore` beats `.gitignore`.
            ("tool/.gitignore", "t1.c\n"),
            ("tool/.ignore", "!t1.c\nt2.c\n"),
            ("tool/t1.c", ""),
            ("tool/t2.c", ""),
            // `.git/info/exclude` of the repository.
            (".git/info/exclude", "private.c\n"),
            ("sub/private.c", ""),
            // The rules do not reach into a nested repository.
            ("nested/.git/HEAD", ""),
            ("nested/top.inc", ""),
            ("nested/private.c", ""),
        ]);
        let f = filter(Config::default(), &[&r]);
        assert_eq!(
            both_agree(&f, &r),
            [
                "nested/private.c",
                "nested/top.inc",
                "sub/keep.inc",
                "sub/top.c",
                "tool/t1.c"
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_not_followed() {
        use std::os::unix::fs::symlink;
        let (d, r) = ws(&[("a.c", ""), ("ign.c", ""), ("sub/b.c", "")]);
        let outside = d.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("secret.c"), "int secret;").unwrap();
        fs::write(outside.join("rules"), "ign.c\n").unwrap();
        symlink(&outside, r.join("link_dir")).unwrap();
        symlink(outside.join("secret.c"), r.join("link.c")).unwrap();
        // Not even to read ignore rules.
        symlink(outside.join("rules"), r.join(".gitignore")).unwrap();
        let f = filter(Config::default(), &[&r]);
        assert_eq!(both_agree(&f, &r), ["a.c", "ign.c", "sub/b.c"]);
        let roots = [Root::new(r.clone())];
        assert!(readable(&r.join("a.c"), &roots, 100));
        assert!(readable(&r.join("sub/b.c"), &roots, 100));
        assert!(!readable(&r.join("link.c"), &roots, 100));
        assert!(!readable(&r.join("link_dir/secret.c"), &roots, 100));
        assert!(!readable(&r.join("sub/../a.c"), &roots, 100));
        assert!(!readable(&outside.join("secret.c"), &roots, 100));
        assert!(!readable(&r.join("sub"), &roots, 100));
        // A workspace opened through a link is fine.
        let link = d.path().join("ws_link");
        symlink(&r, &link).unwrap();
        let f = filter(Config::default(), &[&link]);
        assert_eq!(rels(&walk(&f), &link), ["a.c", "ign.c", "sub/b.c"]);
        assert!(readable(&link.join("a.c"), &f.roots, 100));
    }

    #[test]
    fn changed_paths_are_classified() {
        let (_d, r) = ws(&[("a.c", "x"), ("sub/b.c", ""), ("build/c.c", "")]);
        let f = filter(Config::default(), &[&r]);
        let mut c = RuleCache::default();
        let mut check = |p: &str| f.check(&r.join(p), &mut c);
        assert!(matches!(check("a.c"), Change::File(x) if x.size == 1));
        assert!(matches!(check("sub"), Change::Dir));
        assert!(matches!(check(""), Change::Dir));
        assert!(matches!(check("build"), Change::Remove));
        assert!(matches!(check("none.c"), Change::Remove));
        assert!(matches!(check("a.c/none.c"), Change::Remove));
        assert!(matches!(check(".gitignore"), Change::Rules));
        assert!(matches!(check("sub/.ignore"), Change::Rules));
        assert!(matches!(check("build/.gitignore"), Change::Remove));
    }

    #[test]
    fn nested_workspace_folders_are_walked_once() {
        let (_d, r) = ws(&[
            ("a.c", ""),
            ("tests/lib/b.c", ""),
            ("tests/lib/tests/c.c", ""),
            ("build/d.c", ""),
        ]);
        let (lib, build) = (r.join("tests").join("lib"), r.join("build"));
        let f = filter(Config::default(), &[&r, &lib, &build, &r]);
        assert_eq!(f.roots.len(), 3);
        let w = walk(&f);
        assert_eq!(
            rels(&w, &r),
            ["a.c", "build/d.c", "tests/lib/b.c", "tests/lib/tests/c.c"]
        );
        // Relative to its own folder, `b.c` is not in a test directory.
        let mut c = RuleCache::default();
        for x in &w.files {
            assert_eq!(x.deprioritized, x.path.ends_with("tests/c.c"));
            match f.check(&x.path, &mut c) {
                Change::File(y) => assert_eq!(x.deprioritized, y.deprioritized),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn paths_are_compared_like_the_file_system_does() {
        let root = Root::new(PathBuf::from(if cfg!(windows) {
            r"c:\Work\Repo"
        } else {
            "/Work/Repo"
        }));
        let rel = |p: &str| root.relative(Path::new(p));
        if cfg!(windows) {
            assert_eq!(rel(r"C:\work\repo\Src\A.c"), Some(r"Src\A.c".into()));
            assert_eq!(rel(r"C:/work/repo/a.c"), Some("a.c".into()));
            assert_eq!(rel(r"C:\work\repo2\a.c"), None);
        } else {
            assert_eq!(rel("/Work/Repo/Src/A.c"), Some("Src/A.c".into()));
            assert_eq!(rel("/work/repo/a.c"), None);
        }
        assert_eq!(rel("/Work/Repo/../x.c"), None);
    }

    #[test]
    fn unreadable_directories_are_reported() {
        let (_d, r) = ws(&[("a.c", "")]);
        let missing = r.join("not_mounted");
        let f = filter(Config::default(), &[&missing]);
        let w = walk(&f);
        assert!(w.files.is_empty());
        assert!(w.unknown(&path_key(&missing.join("x.c"))));
        assert!(!w.unknown(&path_key(&r.join("a.c"))));
    }
}
