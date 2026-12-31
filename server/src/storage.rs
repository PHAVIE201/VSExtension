//! The only module that writes to the disk.
//!
//! The extension must never change the user's repository, so every write the
//! server makes (one cache file, its temporary file and the directory that
//! holds them) goes through [`Storage`], which refuses any path that is not
//! directly inside the extension's storage directory, and any storage
//! directory that is, or resolves to, a place inside a workspace folder.
//! `scripts/check_rule_zero.py` (run by CI) fails when a write API is used
//! anywhere else.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use crate::uri::{is_within_native, path_key, strip_verbatim};

pub const CACHE_FILE: &str = "c-nav-lite.index";
/// Temporary files are `c-nav-lite.index.<pid>.tmp` (v0.2.0 and older:
/// `c-nav-lite.index.tmp`).
const TMP_SUFFIX: &str = ".tmp";

#[derive(Debug, Clone)]
pub struct Storage {
    /// Real path (no symlinks) of the storage directory.
    dir: PathBuf,
    /// The workspace folders, as given by the client.
    roots: Vec<PathBuf>,
}

fn refused(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, msg.into())
}

fn is_missing(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// Real path of `path`, whose last components may not exist yet.
fn real_path(path: &Path) -> io::Result<PathBuf> {
    let mut missing = Vec::new();
    let mut cur = path;
    loop {
        match fs::canonicalize(cur) {
            Ok(mut p) => {
                p.extend(missing.iter().rev());
                return Ok(p);
            }
            // A dangling symlink "does not exist" either: never go through it.
            Err(e) if e.kind() == io::ErrorKind::NotFound && fs::symlink_metadata(cur).is_err() => {
                let (Some(parent), Some(name)) = (cur.parent(), cur.file_name()) else {
                    return Err(e);
                };
                missing.push(name.to_os_string());
                cur = parent;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Fails if `dir` (a real path) is inside one of the workspace folders, or if
/// that cannot be told.
fn check_outside(dir: &Path, roots: &[PathBuf]) -> io::Result<()> {
    let key = path_key(dir);
    for r in roots {
        if is_within_native(&key, &path_key(r)) {
            return Err(refused("the storage directory is inside the workspace"));
        }
        match fs::canonicalize(r) {
            Ok(real) if is_within_native(&key, &path_key(&real)) => {
                return Err(refused("the storage directory is inside the workspace"));
            }
            Ok(_) => {}
            Err(e) if is_missing(&e) => {}
            Err(e) => return Err(refused(format!("cannot resolve {}: {e}", r.display()))),
        }
    }
    Ok(())
}

impl Storage {
    /// Use `dir` for the cache; it is created if needed. Nothing is touched
    /// when it is refused.
    pub fn open(dir: &Path, roots: &[PathBuf]) -> io::Result<Storage> {
        if dir.as_os_str().is_empty() || !dir.is_absolute() {
            return Err(refused("the storage directory is not an absolute path"));
        }
        check_outside(dir, roots)?;
        let real = real_path(dir)?;
        check_outside(&real, roots)?;
        fs::create_dir_all(&real)?;
        let s = Storage {
            dir: real,
            roots: roots.to_vec(),
        };
        s.guard(&s.cache_file())?;
        Ok(s)
    }

    pub fn cache_file(&self) -> PathBuf {
        self.dir.join(CACHE_FILE)
    }

    /// The cache file as shown to the user.
    pub fn display(&self) -> String {
        strip_verbatim(&self.cache_file().to_string_lossy())
    }

    /// Refuse everything but this extension's own files directly inside the
    /// storage directory. Runs before every write: the directory or a
    /// workspace folder may have been replaced by a symlink meanwhile.
    fn guard(&self, path: &Path) -> io::Result<()> {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if path.parent() != Some(self.dir.as_path()) || !is_own_file(name) {
            return Err(refused(format!("not a cache file: {}", path.display())));
        }
        if fs::canonicalize(&self.dir)? != self.dir {
            return Err(refused("the storage directory was moved"));
        }
        check_outside(&self.dir, &self.roots)
    }

    /// Replace the cache file by what `write` produces: a temporary file in
    /// the same directory is written, flushed and renamed over it. On any
    /// error the previous cache file stays as it was.
    pub fn replace(&self, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<u64> {
        let path = self.cache_file();
        let tmp = self
            .dir
            .join(format!("{CACHE_FILE}.{}{TMP_SUFFIX}", std::process::id()));
        self.remove(&tmp)?;
        self.guard(&path)?;
        // `create_new` never opens an existing file and never follows a link.
        let mut f = File::create_new(&tmp)?;
        let result = write(&mut f).and_then(|()| {
            f.sync_all()?;
            Ok(f.metadata()?.len())
        });
        drop(f);
        let result = result.and_then(|len| {
            self.guard(&path)?;
            fs::rename(&tmp, &path)?;
            Ok(len)
        });
        if result.is_err() {
            let _ = self.remove(&tmp);
        }
        result
    }

    /// Remove one of the extension's own files; not an error if missing.
    fn remove(&self, path: &Path) -> io::Result<()> {
        self.guard(path)?;
        match fs::remove_file(path) {
            Err(e) if !is_missing(&e) => Err(e),
            _ => Ok(()),
        }
    }

    /// Remove the cache file.
    pub fn clear(&self) -> io::Result<()> {
        self.remove(&self.cache_file())
    }

    /// Remove temporary files left behind by an interrupted write.
    pub fn remove_leftovers(&self) {
        let Ok(rd) = fs::read_dir(&self.dir) else {
            return;
        };
        for e in rd.flatten() {
            let name = e.file_name();
            if let Some(n) = name.to_str() {
                if is_own_file(n) && n != CACHE_FILE {
                    let _ = self.remove(&self.dir.join(n));
                }
            }
        }
    }
}

/// `c-nav-lite.index`, `c-nav-lite.index.tmp` or `c-nav-lite.index.<pid>.tmp`.
fn is_own_file(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(CACHE_FILE) else {
        return false;
    };
    if rest.is_empty() || rest == TMP_SUFFIX {
        return true;
    }
    rest.strip_prefix('.')
        .and_then(|r| r.strip_suffix(TMP_SUFFIX))
        .is_some_and(|pid| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn dirs() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(t.path()).unwrap();
        let ws = base.join("ws");
        fs::create_dir(&ws).unwrap();
        (t, ws, base.join("storage").join("c-nav-lite"))
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn a_directory_inside_the_workspace_is_refused_and_not_created() {
        let (_t, ws, _) = dirs();
        for d in ["storage", ".vscode/x/y", "."] {
            assert!(Storage::open(&ws.join(d), std::slice::from_ref(&ws)).is_err());
        }
        assert!(Storage::open(&ws, std::slice::from_ref(&ws)).is_err());
        assert!(names(&ws).is_empty(), "nothing may be created");
        assert!(Storage::open(Path::new("relative/dir"), &[]).is_err());
        assert!(Storage::open(Path::new(""), &[]).is_err());
        assert!(!Path::new("relative").exists());
    }

    #[test]
    fn dot_dot_does_not_get_around_the_check() {
        let (_t, ws, storage) = dirs();
        fs::create_dir_all(&storage).unwrap();
        let sneaky = storage.join("..").join("..").join("ws").join("cache");
        assert!(Storage::open(&sneaky, std::slice::from_ref(&ws)).is_err());
        assert!(names(&ws).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_into_the_workspace_is_refused() {
        use std::os::unix::fs::symlink;
        let (t, ws, storage) = dirs();
        // The storage directory, or a parent of it, leads into the workspace.
        let link = t.path().join("link");
        symlink(&ws, &link).unwrap();
        assert!(Storage::open(&link, std::slice::from_ref(&ws)).is_err());
        assert!(Storage::open(&link.join("new"), std::slice::from_ref(&ws)).is_err());
        // The workspace itself was opened through a link.
        assert!(Storage::open(&ws.join("s"), std::slice::from_ref(&link)).is_err());
        assert!(names(&ws).is_empty());
        // The directory is replaced by a link after the start.
        let s = Storage::open(&storage, std::slice::from_ref(&ws)).unwrap();
        fs::remove_dir(&storage).unwrap();
        symlink(&ws, &storage).unwrap();
        assert!(s.replace(|f| f.write_all(b"x")).is_err());
        assert!(s.clear().is_err());
        assert!(names(&ws).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_planted_link_is_never_written_through() {
        use std::os::unix::fs::symlink;
        let (_t, ws, storage) = dirs();
        let victim = ws.join("main.c");
        fs::write(&victim, "int main;").unwrap();
        let s = Storage::open(&storage, std::slice::from_ref(&ws)).unwrap();
        let tmp = format!("{CACHE_FILE}.{}{TMP_SUFFIX}", std::process::id());
        for n in [CACHE_FILE, &tmp] {
            symlink(&victim, storage.join(n)).unwrap();
        }
        s.replace(|f| f.write_all(b"cache")).unwrap();
        assert_eq!(fs::read(&victim).unwrap(), b"int main;");
        assert_eq!(fs::read(s.cache_file()).unwrap(), b"cache");
        assert_eq!(names(&storage), [CACHE_FILE]);
    }

    #[test]
    fn only_own_files_directly_inside_are_accepted() {
        let (_t, ws, storage) = dirs();
        let s = Storage::open(&storage, std::slice::from_ref(&ws)).unwrap();
        assert!(s.guard(&s.cache_file()).is_ok());
        for p in [
            ws.join(CACHE_FILE),
            s.dir.join("other.txt"),
            s.dir.join("sub").join(CACHE_FILE),
            s.dir.join("..").join(CACHE_FILE),
            s.dir.clone(),
            s.dir.join("c-nav-lite.index.12x.tmp"),
            s.dir.join("c-nav-lite.index.bak"),
        ] {
            assert!(s.guard(&p).is_err(), "{}", p.display());
            assert!(s.remove(&p).is_err(), "{}", p.display());
        }
    }

    #[test]
    fn a_failed_write_keeps_the_previous_cache() {
        let (_t, ws, storage) = dirs();
        let s = Storage::open(&storage, &[ws]).unwrap();
        assert_eq!(s.replace(|f| f.write_all(b"one")).unwrap(), 3);
        let r = s.replace(|f| {
            f.write_all(b"half of the ne")?;
            Err(io::Error::from(io::ErrorKind::StorageFull))
        });
        assert_eq!(r.unwrap_err().kind(), io::ErrorKind::StorageFull);
        assert_eq!(fs::read(s.cache_file()).unwrap(), b"one");
        assert_eq!(names(&storage), [CACHE_FILE]);
        s.clear().unwrap();
        s.clear().unwrap();
        assert!(names(&storage).is_empty());
    }

    #[test]
    fn leftovers_are_removed_and_nothing_else() {
        let (_t, ws, storage) = dirs();
        let s = Storage::open(&storage, &[ws]).unwrap();
        s.replace(|f| f.write_all(b"one")).unwrap();
        for n in ["c-nav-lite.index.tmp", "c-nav-lite.index.77.tmp", "x.tmp"] {
            fs::write(storage.join(n), b"junk").unwrap();
        }
        s.remove_leftovers();
        assert_eq!(names(&storage), [CACHE_FILE, "x.tmp"]);
    }
}
