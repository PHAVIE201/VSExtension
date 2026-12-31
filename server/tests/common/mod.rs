//! Minimal LSP client driving the real server binary over stdin/stdout.
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError};
use serde_json::{json, Value};

/// Number of files in `testdata/` (see scripts/make_testdata.py).
pub const TESTDATA_FILES: u64 = 29;

pub fn testdata() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("testdata")
}

pub fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let t = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &t);
        } else {
            std::fs::copy(e.path(), &t).unwrap();
        }
    }
}

/// A private copy of testdata + a separate storage directory.
pub struct Fixture {
    pub _tmp: tempfile::TempDir,
    pub root: PathBuf,
    pub storage: PathBuf,
}

impl Fixture {
    pub fn new() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("ws");
        copy_dir(&testdata(), &root);
        let storage = tmp.path().join("storage");
        // Canonical (long, non-verbatim) paths so that comparisons with
        // server output are exact on every platform.
        let root = canonical(&root);
        Fixture {
            _tmp: tmp,
            root,
            storage,
        }
    }
}

impl Fixture {
    /// A workspace with just these files (path relative to the root, text).
    pub fn with(files: &[(&str, &str)]) -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        let root = canonical(&root);
        let storage = tmp.path().join("storage");
        let f = Fixture {
            _tmp: tmp,
            root,
            storage,
        };
        for (rel, text) in files {
            f.write(rel, text.as_bytes());
        }
        f
    }

    pub fn write(&self, rel: &str, text: &[u8]) {
        let p = self.root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    /// Server with default settings plus `opts`, index complete.
    pub fn server(&self, opts: Value) -> Lsp {
        let mut l = self.server_without_waiting(opts);
        l.wait_ready();
        l
    }

    pub fn server_without_waiting(&self, opts: Value) -> Lsp {
        Lsp::start(&self.root, Some(&self.storage), opts)
    }
}

/// `canonicalize` without the Windows `\\?\` prefix.
pub fn canonical(p: &Path) -> PathBuf {
    let c = std::fs::canonicalize(p).unwrap();
    PathBuf::from(c_nav_lite::uri::strip_verbatim(&c.to_string_lossy()))
}

pub fn path_to_uri(p: &Path) -> String {
    c_nav_lite::uri::path_to_uri(p)
}

pub struct Lsp {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Value>,
    next_id: i64,
    pub root: PathBuf,
    pub notifications: Vec<Value>,
}

fn reader(stdout: impl Read + Send + 'static, tx: crossbeam_channel::Sender<Value>) {
    std::thread::spawn(move || {
        let mut r = BufReader::new(stdout);
        loop {
            let mut len = 0usize;
            loop {
                let mut line = String::new();
                if r.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let line = line.trim_end();
                if line.is_empty() {
                    break;
                }
                if let Some(v) = line.strip_prefix("Content-Length: ") {
                    len = v.parse().unwrap();
                }
            }
            let mut buf = vec![0u8; len];
            if r.read_exact(&mut buf).is_err() {
                return;
            }
            let v: Value = serde_json::from_slice(&buf).unwrap();
            if tx.send(v).is_err() {
                return;
            }
        }
    });
}

impl Lsp {
    pub fn start(root: &Path, storage: Option<&Path>, opts: Value) -> Lsp {
        Self::start_roots(&[root], storage, opts)
    }

    pub fn start_roots(roots: &[&Path], storage: Option<&Path>, opts: Value) -> Lsp {
        let mut child = Command::new(env!("CARGO_BIN_EXE_c-nav-lite-server"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if std::env::var("CNAV_TEST_LOG").is_ok() {
                Stdio::inherit()
            } else {
                Stdio::null()
            })
            .spawn()
            .expect("spawn server");
        let stdin = child.stdin.take().unwrap();
        let (tx, rx) = crossbeam_channel::unbounded();
        reader(child.stdout.take().unwrap(), tx);
        let mut lsp = Lsp {
            child,
            stdin,
            rx,
            next_id: 1,
            root: roots[0].to_path_buf(),
            notifications: Vec::new(),
        };
        let mut options = json!({ "logLevel": if std::env::var("CNAV_TEST_LOG").is_ok() { "debug" } else { "error" } });
        if let Some(s) = storage {
            options["storagePath"] = json!(s.to_string_lossy());
        }
        if let (Some(o), Some(extra)) = (options.as_object_mut(), opts.as_object()) {
            for (k, v) in extra {
                o.insert(k.clone(), v.clone());
            }
        }
        let folders: Vec<Value> = roots
            .iter()
            .map(|r| json!({"uri": path_to_uri(r), "name": "ws"}))
            .collect();
        let res = lsp.request(
            "initialize",
            json!({
                "processId": null,
                "rootUri": path_to_uri(roots[0]),
                "capabilities": {},
                "workspaceFolders": folders,
                "initializationOptions": options,
            }),
        );
        assert!(res["capabilities"]["definitionProvider"].as_bool().unwrap());
        lsp.notify("initialized", json!({}));
        lsp
    }

    pub fn send(&mut self, v: Value) {
        let s = serde_json::to_string(&v).unwrap();
        write!(self.stdin, "Content-Length: {}\r\n\r\n{}", s.len(), s).unwrap();
        self.stdin.flush().unwrap();
    }

    pub fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    fn recv(&mut self, deadline: Instant) -> Option<Value> {
        match self
            .rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            Ok(v) => Some(v),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => None,
        }
    }

    /// Returns `result` (or the whole error object under "error").
    pub fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            let v = self
                .recv(deadline)
                .unwrap_or_else(|| panic!("no response to {method}"));
            if v.get("id") == Some(&json!(id)) && v.get("method").is_none() {
                if let Some(e) = v.get("error") {
                    return json!({ "error": e });
                }
                return v["result"].clone();
            }
            if v.get("method").is_some() && v.get("id").is_none() {
                self.notifications.push(v);
            }
        }
    }

    /// Wait until the server reports the end of an indexing run.
    pub fn wait_ready(&mut self) -> Value {
        let deadline = Instant::now() + Duration::from_secs(300);
        // Already received?
        if let Some(i) = self.notifications.iter().position(|n| {
            n["method"] == "cNavLite/status"
                && n["params"]["state"] == "ready"
                && n["params"].get("seen").is_none()
        }) {
            let mut n = self.notifications.remove(i);
            n["params"]["seen"] = json!(true);
            // Only accept a "ready" that follows an "indexing".
            let after_indexing = self.notifications[..i]
                .iter()
                .any(|m| m["params"]["state"] == "indexing");
            if after_indexing {
                self.notifications
                    .retain(|m| m["params"]["state"] != "indexing");
                return n["params"].clone();
            }
        }
        let mut seen_indexing = self
            .notifications
            .iter()
            .any(|m| m["params"]["state"] == "indexing");
        loop {
            let v = self.recv(deadline).expect("server never became ready");
            if v["method"] == "cNavLite/status" {
                if v["params"]["state"] == "indexing" {
                    seen_indexing = true;
                } else if v["params"]["state"] == "ready" && seen_indexing {
                    self.notifications
                        .retain(|m| m["method"] != "cNavLite/status");
                    return v["params"].clone();
                }
            }
        }
    }

    /// Wait for the next "ready" notification (after an incremental update).
    pub fn wait_next_ready(&mut self) -> Value {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let v = self.recv(deadline).expect("no ready notification");
            if v["method"] == "cNavLite/status" && v["params"]["state"] == "ready" {
                return v["params"].clone();
            }
        }
    }

    pub fn file_text(&self, rel: &str) -> String {
        String::from_utf8_lossy(&std::fs::read(self.root.join(rel)).unwrap()).into_owned()
    }

    pub fn uri(&self, rel: &str) -> String {
        path_to_uri(&self.root.join(rel))
    }

    pub fn open(&mut self, rel: &str) {
        let text = self.file_text(rel);
        let lang = if rel.ends_with(".cpp") || rel.ends_with(".hpp") {
            "cpp"
        } else {
            "c"
        };
        let uri = self.uri(rel);
        self.notify(
            "textDocument/didOpen",
            json!({"textDocument": {"uri": uri, "languageId": lang, "version": 1, "text": text}}),
        );
    }

    /// Position of the `|` marker in `needle` (nth occurrence of the needle
    /// without the marker) inside `rel`, as (line, UTF-16 column).
    pub fn pos(&self, rel: &str, needle: &str, nth: usize) -> (u32, u32) {
        let bar = needle.find('|').expect("needle needs a | marker");
        let plain = needle.replace('|', "");
        let text = self.file_text(rel);
        let mut from = 0;
        let mut at = None;
        for _ in 0..=nth {
            let i = text[from..]
                .find(&plain)
                .unwrap_or_else(|| panic!("{plain:?} not found in {rel}"));
            at = Some(from + i);
            from += i + 1;
        }
        let off = at.unwrap() + bar;
        let before = &text[..off];
        let line = before.matches('\n').count() as u32;
        let line_start = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
        let col = text[line_start..off].encode_utf16().count() as u32;
        (line, col)
    }

    fn rel_of(&self, uri: &str) -> String {
        let p = c_nav_lite::uri::uri_to_path(uri).unwrap();
        // Compare normalized keys (case-insensitive on Windows).
        let pk = c_nav_lite::uri::path_key(&p);
        let rk = c_nav_lite::uri::path_key(&self.root);
        let s = p.to_string_lossy();
        if pk.len() > rk.len() && pk.starts_with(&rk) && s.len() == pk.len() {
            return s[rk.len()..]
                .trim_start_matches(['/', '\\'])
                .replace('\\', "/");
        }
        s.replace('\\', "/")
    }

    pub fn locations(&self, v: &Value) -> Vec<(String, u32, u32)> {
        let arr = match v {
            Value::Array(a) => a.clone(),
            Value::Null => vec![],
            o => vec![o.clone()],
        };
        arr.iter()
            .map(|l| {
                let uri = l["uri"].as_str().unwrap();
                (
                    self.rel_of(uri),
                    l["range"]["start"]["line"].as_u64().unwrap() as u32,
                    l["range"]["start"]["character"].as_u64().unwrap() as u32,
                )
            })
            .collect()
    }

    pub fn goto(
        &mut self,
        method: &str,
        rel: &str,
        needle: &str,
        nth: usize,
    ) -> Vec<(String, u32, u32)> {
        let (line, character) = self.pos(rel, needle, nth);
        let uri = self.uri(rel);
        let r = self.request(method, json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": character}}));
        assert!(r.get("error").is_none(), "{r}");
        self.locations(&r)
    }

    /// Request with a text document position given by a `|` marker.
    pub fn at_request(&mut self, method: &str, rel: &str, needle: &str, nth: usize) -> Value {
        let (line, character) = self.pos(rel, needle, nth);
        let uri = self.uri(rel);
        let mut p = json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": character}});
        if method == "textDocument/references" {
            p["context"] = json!({"includeDeclaration": true});
        }
        let r = self.request(method, p);
        assert!(r.get("error").is_none(), "{method}: {r}");
        r
    }

    /// Markdown of a hover (empty string when there is none).
    pub fn hover(&mut self, rel: &str, needle: &str, nth: usize) -> String {
        let r = self.at_request("textDocument/hover", rel, needle, nth);
        r["contents"]["value"].as_str().unwrap_or("").to_string()
    }

    /// Code block of a hover.
    pub fn hover_code(&mut self, rel: &str, needle: &str, nth: usize) -> String {
        let md = self.hover(rel, needle, nth);
        let start = md.find('\n').map(|i| i + 1).unwrap_or(0);
        let end = md.rfind("\n```").unwrap_or(md.len());
        md[start..end.max(start)].to_string()
    }

    pub fn def(&mut self, rel: &str, needle: &str, nth: usize) -> Vec<(String, u32, u32)> {
        self.goto("textDocument/definition", rel, needle, nth)
    }

    pub fn decl(&mut self, rel: &str, needle: &str, nth: usize) -> Vec<(String, u32, u32)> {
        self.goto("textDocument/declaration", rel, needle, nth)
    }

    /// Expected location: `|` marker in needle inside file.
    pub fn at(&self, rel: &str, needle: &str, nth: usize) -> (String, u32, u32) {
        let (l, c) = self.pos(rel, needle, nth);
        (rel.to_string(), l, c)
    }

    pub fn shutdown(mut self) {
        let r = self.request("shutdown", Value::Null);
        assert!(r.is_null(), "{r}");
        self.notify("exit", Value::Null);
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(st) = self.child.try_wait().unwrap() {
                assert!(st.success(), "server exit status {st}");
                return;
            }
            assert!(Instant::now() < deadline, "server did not exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Lsp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Check "Go to Definition" for marked places of `m.c`. A `|` in a line marks
/// the name to look up, the comment `//=TAG` the line of the definition, which
/// ends with `//@TAG` (`/*@TAG*/ \\` in a macro) in any file. All results must match (`//=A,B` in this
/// order, `//=NONE` for no result).
pub fn check(files: &[(&str, &str)], code: &str) {
    let mut wrong = String::new();
    let plain = code.replace('|', "");
    let mut all = files.to_vec();
    all.push(("m.c", &plain));
    let place = |tag: &str| -> (String, u32) {
        let marks = [format!("//@{tag}"), format!("/*@{tag}*/ \\")];
        all.iter()
            .find_map(|(name, t)| {
                let i = t
                    .lines()
                    .position(|l| marks.iter().any(|m| l.trim_end().ends_with(m)))?;
                Some((name.to_string(), i as u32))
            })
            .unwrap_or_else(|| panic!("no {}", marks[0]))
    };
    let f = Fixture::with(&all);
    let mut l = f.server(serde_json::json!({}));
    l.open("m.c");
    let mut seen = 0;
    for (n, line) in code.lines().enumerate() {
        let Some((text, tags)) = line.split_once("//=") else {
            continue;
        };
        let want: Vec<_> = tags
            .split(',')
            .map(str::trim)
            .filter(|t| *t != "NONE")
            .map(place)
            .collect();
        let col = text.find('|').expect("no cursor") as u32;
        let r = l.request(
            "textDocument/definition",
            serde_json::json!({"textDocument": {"uri": l.uri("m.c")},
                   "position": {"line": n, "character": col}}),
        );
        let got: Vec<(String, u32)> = l.locations(&r).into_iter().map(|x| (x.0, x.1)).collect();
        if got != want {
            wrong += &format!("{}\n   want {want:?}\n   got  {got:?}\n", text.trim());
        }
        seen += 1;
    }
    l.shutdown();
    assert!(seen > 0);
    assert!(wrong.is_empty(), "\n{wrong}");
}
