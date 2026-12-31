//! Disk cache and incremental update tests.
mod common;
use common::*;
use serde_json::{json, Value};
use std::time::Duration;

const FILES: u64 = TESTDATA_FILES;

fn stats(l: &mut Lsp) -> Value {
    l.request("cNavLite/stats", Value::Null)
}

fn storage_files(f: &Fixture) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(&f.storage)
        .map(|r| {
            r.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

#[test]
fn cache_written_reloaded_and_validated() {
    let f = Fixture::new();
    let mut l = Lsp::start(&f.root, Some(&f.storage), json!({}));
    l.wait_ready();
    assert_eq!(stats(&mut l)["lastIndexFiles"], FILES);
    l.shutdown();
    assert_eq!(storage_files(&f), vec!["c-nav-lite.index"]);

    // Reload: nothing re-parsed, results identical.
    let mut l = Lsp::start(&f.root, Some(&f.storage), json!({}));
    l.wait_ready();
    let s = stats(&mut l);
    assert_eq!(s["lastIndexFiles"], 0, "{s}");
    assert!(s["cacheLoadMs"].is_u64());
    assert_eq!(s["files"], FILES);
    l.open("app/main.c");
    let want = l.at(
        "can/can_driver.c",
        "Std_ReturnType |Can_Init(uint8 ch)\n{",
        0,
    );
    assert_eq!(l.def("app/main.c", "(void)|Can_Init(0u)", 0), vec![want]);
    l.shutdown();

    // File modified while the server was not running: only it is re-parsed.
    std::thread::sleep(Duration::from_millis(20));
    let p = f.root.join("app/config.h");
    std::fs::write(&p, "#define APP_CONFIG_VALUE 0\n#define APP_EXTRA 1\n").unwrap();
    std::fs::remove_file(f.root.join("dup/b/config.h")).unwrap();
    std::fs::write(f.root.join("app/new_file.c"), "int brand_new_symbol;\n").unwrap();
    let mut l = Lsp::start(&f.root, Some(&f.storage), json!({}));
    l.wait_ready();
    let s = stats(&mut l);
    assert_eq!(s["lastIndexFiles"], 2, "{s}");
    assert_eq!(s["files"], FILES);
    let ws = l.request("workspace/symbol", json!({"query": "APP_EXTRA"}));
    assert_eq!(ws.as_array().unwrap().len(), 1);
    let ws = l.request("workspace/symbol", json!({"query": "brand_new_symbol"}));
    assert_eq!(ws.as_array().unwrap().len(), 1);
    l.shutdown();

    // Corrupted cache: ignored and rebuilt.
    let cache = f.storage.join("c-nav-lite.index");
    let mut bytes = std::fs::read(&cache).unwrap();
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0xFF;
    std::fs::write(&cache, &bytes).unwrap();
    let mut l = Lsp::start(&f.root, Some(&f.storage), json!({}));
    l.wait_ready();
    assert_eq!(stats(&mut l)["lastIndexFiles"], FILES);
    l.shutdown();
    assert_eq!(storage_files(&f), vec!["c-nav-lite.index"]);

    // Different configuration: cache not reused.
    let mut l = Lsp::start(
        &f.root,
        Some(&f.storage),
        json!({"fileExtensions": ["c", "h", "hpp", "cpp"]}),
    );
    l.wait_ready();
    assert_eq!(stats(&mut l)["lastIndexFiles"], FILES);
    l.shutdown();

    // Truncated file / leftover temp file.
    std::fs::write(&cache, b"CNAVLITE").unwrap();
    std::fs::write(f.storage.join("c-nav-lite.index.tmp"), b"junk").unwrap();
    let mut l = Lsp::start(&f.root, Some(&f.storage), json!({}));
    l.wait_ready();
    assert_eq!(stats(&mut l)["lastIndexFiles"], FILES);
    l.shutdown();
    assert_eq!(storage_files(&f), vec!["c-nav-lite.index"]);
}

#[test]
fn clear_cache_and_rebuild_commands() {
    let f = Fixture::new();
    let mut l = Lsp::start(&f.root, Some(&f.storage), json!({}));
    l.wait_ready();
    // Wait for the first write (immediately after indexing).
    for _ in 0..200 {
        if storage_files(&f).contains(&"c-nav-lite.index".to_string()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let r = l.request("cNavLite/clearCache", Value::Null);
    assert!(r.as_str().unwrap().starts_with("Cache removed"));
    assert!(storage_files(&f).is_empty());
    let r = l.request("cNavLite/rebuildIndex", Value::Null);
    assert_eq!(r, "rebuilding");
    l.wait_ready();
    assert_eq!(stats(&mut l)["files"], FILES);
    l.shutdown();
    assert_eq!(storage_files(&f), vec!["c-nav-lite.index"]);
}

#[test]
fn incremental_updates_from_file_events() {
    let f = Fixture::new();
    let mut l = Lsp::start(&f.root, Some(&f.storage), json!({}));
    l.wait_ready();
    // Created
    let p = f.root.join("app/added.c");
    std::fs::write(&p, "int added_symbol;\n").unwrap();
    l.notify(
        "workspace/didChangeWatchedFiles",
        json!({"changes": [{"uri": path_to_uri(&p), "type": 1}]}),
    );
    l.wait_next_ready();
    let ws = l.request("workspace/symbol", json!({"query": "added_symbol"}));
    assert_eq!(ws.as_array().unwrap().len(), 1);
    // Changed (size differs)
    std::fs::write(&p, "int renamed_symbol_x;\n").unwrap();
    l.notify(
        "workspace/didChangeWatchedFiles",
        json!({"changes": [{"uri": path_to_uri(&p), "type": 2}]}),
    );
    l.wait_next_ready();
    assert_eq!(
        l.request("workspace/symbol", json!({"query": "added_symbol"}))
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        l.request("workspace/symbol", json!({"query": "renamed_symbol_x"}))
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // Saved through the editor
    std::fs::write(&p, "int saved_symbol_yy;\n").unwrap();
    l.notify(
        "textDocument/didSave",
        json!({"textDocument": {"uri": path_to_uri(&p)}}),
    );
    l.wait_next_ready();
    assert_eq!(
        l.request("workspace/symbol", json!({"query": "saved_symbol_yy"}))
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // Deleted file and deleted directory
    std::fs::remove_file(&p).unwrap();
    std::fs::remove_dir_all(f.root.join("lin")).unwrap();
    l.notify(
        "workspace/didChangeWatchedFiles",
        json!({"changes": [{"uri": path_to_uri(&p), "type": 3}, {"uri": path_to_uri(&f.root.join("lin")), "type": 3}]}),
    );
    l.wait_next_ready();
    assert_eq!(
        l.request("workspace/symbol", json!({"query": "saved_symbol_yy"}))
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        l.request("workspace/symbol", json!({"query": "Lin_Isr"}))
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(stats(&mut l)["files"], FILES - 2);
    // Events outside the workspace / excluded / wrong extension are ignored.
    let outside = tempfile::tempdir().unwrap();
    let o = outside.path().join("outside.c");
    std::fs::write(&o, "int outside_symbol;\n").unwrap();
    std::fs::create_dir_all(f.root.join("build")).unwrap();
    let b = f.root.join("build/gen.c");
    std::fs::write(&b, "int build_symbol;\n").unwrap();
    std::fs::write(f.root.join("app/last.c"), "int last_symbol;\n").unwrap();
    l.notify("workspace/didChangeWatchedFiles", json!({"changes": [{"uri": path_to_uri(&o), "type": 1}, {"uri": path_to_uri(&b), "type": 1}, {"uri": l.uri("app/last.c"), "type": 1}]}));
    l.wait_next_ready();
    assert_eq!(
        l.request("workspace/symbol", json!({"query": "last_symbol"}))
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        l.request("workspace/symbol", json!({"query": "outside_symbol"}))
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        l.request("workspace/symbol", json!({"query": "build_symbol"}))
            .as_array()
            .unwrap()
            .len(),
        0
    );
    l.shutdown();
}

#[test]
fn multi_root_workspace() {
    let a = Fixture::new();
    let b = tempfile::tempdir().unwrap();
    let broot = canonical(b.path());
    std::fs::write(broot.join("second.c"), "int second_root_symbol;\n").unwrap();
    let mut l = Lsp::start_roots(&[&a.root, &broot], Some(&a.storage), json!({}));
    l.wait_ready();
    assert_eq!(stats(&mut l)["files"], FILES + 1);
    assert_eq!(
        l.request("workspace/symbol", json!({"query": "second_root_symbol"}))
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // Remove the second folder at runtime.
    l.notify(
        "workspace/didChangeWorkspaceFolders",
        json!({"event": {"added": [], "removed": [{"uri": path_to_uri(&broot), "name": "b"}]}}),
    );
    l.wait_ready();
    assert_eq!(stats(&mut l)["files"], FILES);
    l.shutdown();
}
