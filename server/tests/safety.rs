//! Safety: the server only READS the workspace. Every request type is
//! exercised on a copy of testdata; afterwards the workspace must be
//! byte-for-byte identical (same files, sizes, mtimes, contents) and contain
//! no new file or directory. The only write allowed is the cache file in the
//! storage directory.
mod common;
use common::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, PartialEq, Eq)]
struct Entry {
    is_dir: bool,
    size: u64,
    mtime: Option<std::time::SystemTime>,
    hash: u64,
    /// Attributes, owner, id, time of the last change of any kind, ...
    other: Vec<i64>,
}

#[cfg(unix)]
fn other(md: &std::fs::Metadata) -> Vec<i64> {
    use std::os::unix::fs::MetadataExt;
    vec![
        md.mode() as i64,
        md.uid() as i64,
        md.gid() as i64,
        md.ino() as i64,
        md.nlink() as i64,
        md.ctime(),
        md.ctime_nsec(),
    ]
}

#[cfg(windows)]
fn other(md: &std::fs::Metadata) -> Vec<i64> {
    use std::os::windows::fs::MetadataExt;
    vec![md.file_attributes() as i64, md.creation_time() as i64]
}

fn snapshot(root: &Path) -> BTreeMap<String, Entry> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Entry>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let p = e.path();
            let md = std::fs::symlink_metadata(&p).unwrap();
            let rel = p
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if md.is_dir() {
                out.insert(
                    rel,
                    Entry {
                        is_dir: true,
                        size: 0,
                        mtime: md.modified().ok(),
                        hash: 0,
                        other: other(&md),
                    },
                );
                walk(root, &p, out);
            } else {
                let bytes = std::fs::read(&p).unwrap();
                out.insert(
                    rel,
                    Entry {
                        is_dir: false,
                        size: md.len(),
                        mtime: md.modified().ok(),
                        hash: c_nav_lite::hash::hash_bytes(&bytes),
                        other: other(&md),
                    },
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn exercise(l: &mut Lsp) {
    let files = [
        "app/main.c",
        "can/can_driver.c",
        "can/can_driver.h",
        "can/can_regs.h",
        "encoding/sjis.c",
        "encoding/crlf.c",
        "cpp/widget.cpp",
        "broken/broken.c",
        "unity/test_can.c",
        "hover/hover_demo.c",
        "calls/calls.c",
    ];
    for f in files {
        l.open(f);
        let uri = l.uri(f);
        let text = l.file_text(f);
        let lines = text.lines().count() as u32;
        for line in 0..lines.min(40) {
            for character in [0u32, 4, 9, 15, 22] {
                let pos = json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": character}});
                for m in [
                    "textDocument/definition",
                    "textDocument/declaration",
                    "textDocument/hover",
                    "textDocument/prepareCallHierarchy",
                ] {
                    let r = l.request(m, pos.clone());
                    assert!(r.get("error").is_none(), "{m} {r}");
                    if m == "textDocument/prepareCallHierarchy" {
                        if let Some(item) = r.as_array().and_then(|a| a.first()) {
                            for c in ["callHierarchy/incomingCalls", "callHierarchy/outgoingCalls"]
                            {
                                let x = l.request(c, json!({ "item": item }));
                                assert!(x.get("error").is_none(), "{c} {x}");
                            }
                        }
                    }
                }
            }
        }
        let mut refp =
            json!({"textDocument": {"uri": uri}, "position": {"line": 2, "character": 6}});
        refp["context"] = json!({"includeDeclaration": true});
        assert!(l
            .request("textDocument/references", refp)
            .get("error")
            .is_none());
        assert!(l
            .request(
                "textDocument/documentSymbol",
                json!({"textDocument": {"uri": uri}})
            )
            .is_array());
        // Unsaved edit + "save" notification without writing to disk.
        l.notify(
            "textDocument/didChange",
            json!({"textDocument": {"uri": uri, "version": 2}, "contentChanges": [{"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "text": "int edited_in_memory_only;\n"}]}),
        );
        l.notify(
            "textDocument/didSave",
            json!({"textDocument": {"uri": uri}}),
        );
        let _ = l.request(
            "textDocument/definition",
            json!({"textDocument": {"uri": uri}, "position": {"line": 0, "character": 6}}),
        );
        l.notify(
            "textDocument/didClose",
            json!({"textDocument": {"uri": uri}}),
        );
    }
    for q in ["Can", "BIT", "x", "zzzz_not_there"] {
        assert!(l
            .request("workspace/symbol", json!({"query": q}))
            .is_array());
    }
    l.notify("workspace/didChangeWatchedFiles", json!({"changes": [{"uri": l.uri("app/main.c"), "type": 2}, {"uri": l.uri("ghost/none.c"), "type": 3}]}));
    l.wait_next_ready();
    assert!(l.request("cNavLite/stats", Value::Null).is_object());
    assert!(l.request("cNavLite/clearCache", Value::Null).is_string());
    assert_eq!(
        l.request("cNavLite/rebuildIndex", Value::Null),
        "rebuilding"
    );
    l.wait_ready();
}

#[test]
fn workspace_is_never_modified() {
    let f = Fixture::new();
    for (path, text) in [
        (".git/HEAD", "ref: refs/heads/main\n"),
        (".git/index", "DIRC"),
        (".git/objects/ab/cdef", "x"),
        (".git/info/exclude", "local_only/\n"),
        (".vscode/settings.json", "{}\n"),
        ("local_only/a.c", "int a;\n"),
        ("build/out.c", "int b;\n"),
        ("tmp~", ""),
    ] {
        f.write(path, text.as_bytes());
    }
    let mut read_only = std::fs::metadata(f.root.join("build/out.c"))
        .unwrap()
        .permissions();
    read_only.set_readonly(true);
    std::fs::set_permissions(f.root.join("build/out.c"), read_only).unwrap();
    let before = snapshot(&f.root);
    assert!(before.len() > 35);
    let mut l = Lsp::start(&f.root, Some(&f.storage), json!({"logLevel": "debug"}));
    l.wait_ready();
    exercise(&mut l);
    l.shutdown();
    // Second session using the cache.
    let mut l = Lsp::start(&f.root, Some(&f.storage), json!({}));
    l.wait_ready();
    l.open("app/main.c");
    let _ = l.def("app/main.c", "(void)|Can_Init(0u)", 0);
    l.shutdown();
    let after = snapshot(&f.root);
    assert_eq!(before, after, "workspace changed");
    // Storage contains only our single cache file.
    let names: Vec<String> = std::fs::read_dir(&f.storage)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["c-nav-lite.index".to_string()]);
    // And the testdata the copy came from is untouched as well.
    let original = snapshot(&testdata());
    let copy_view: Vec<(&String, u64, u64)> = after
        .iter()
        .filter(|(k, _)| original.contains_key(*k))
        .map(|(k, v)| (k, v.size, v.hash))
        .collect();
    let orig_view: Vec<(&String, u64, u64)> =
        original.iter().map(|(k, v)| (k, v.size, v.hash)).collect();
    assert_eq!(copy_view, orig_view);
}

#[test]
fn storage_inside_workspace_is_refused() {
    let f = Fixture::new();
    let before = snapshot(&f.root);
    let inside = f.root.join(".vscode").join("c-nav-lite");
    let mut l = Lsp::start(&f.root, Some(&inside), json!({}));
    l.wait_ready();
    l.open("app/main.c");
    let _ = l.def("app/main.c", "(void)|Can_Init(0u)", 0);
    l.shutdown();
    assert_eq!(
        before,
        snapshot(&f.root),
        "nothing may be created inside the workspace"
    );
}

#[cfg(unix)]
#[test]
fn files_outside_the_workspace_are_not_read() {
    let f = Fixture::new();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(
        outside.path().join("secret.c"),
        "int outside_secret_symbol;\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(outside.path(), f.root.join("linked_dir")).unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("secret.c"),
        f.root.join("linked_file.c"),
    )
    .unwrap();
    let mut l = Lsp::start(&f.root, Some(&f.storage), json!({}));
    l.wait_ready();
    // Even when told about them explicitly.
    l.notify(
        "workspace/didChangeWatchedFiles",
        json!({"changes": [{"uri": l.uri("linked_dir/secret.c"), "type": 1}, {"uri": l.uri("linked_file.c"), "type": 1}]}),
    );
    l.wait_next_ready();
    let ws = l.request(
        "workspace/symbol",
        json!({"query": "outside_secret_symbol"}),
    );
    assert_eq!(ws.as_array().unwrap().len(), 0);
    l.shutdown();
}

#[cfg(unix)]
#[test]
fn references_never_read_a_file_swapped_for_a_symlink() {
    let f = Fixture::new();
    std::fs::write(f.root.join("swap.c"), "int swap_symbol;\n").unwrap();
    std::fs::write(
        f.root.join("use_swap.c"),
        "int use_swap(void) { return swap_symbol; }\n",
    )
    .unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(
        outside.path().join("secret.c"),
        "int swap_symbol; int leak = swap_symbol;\n",
    )
    .unwrap();
    let mut l = Lsp::start(&f.root, Some(&f.storage), json!({}));
    l.wait_ready();
    // After indexing, the file becomes a symlink to outside the workspace
    // (no file event reaches the server).
    std::fs::remove_file(f.root.join("swap.c")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("secret.c"), f.root.join("swap.c")).unwrap();
    l.open("use_swap.c");
    let (line, ch) = l.pos("use_swap.c", "return |swap_symbol", 0);
    let r = l.request(
        "textDocument/references",
        json!({"textDocument": {"uri": l.uri("use_swap.c")}, "position": {"line": line, "character": ch}, "context": {"includeDeclaration": true}}),
    );
    let files: Vec<String> = l.locations(&r).into_iter().map(|x| x.0).collect();
    assert_eq!(files, vec!["use_swap.c".to_string()]);
    l.shutdown();
}
