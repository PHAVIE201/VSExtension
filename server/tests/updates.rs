//! The index follows the disk: folders that appear, move or vanish, ignore
//! files, workspace folders, files that cannot be read for a moment.
mod common;
use common::*;
use serde_json::json;
use std::path::Path;
use std::time::{Duration, Instant};

fn found(l: &mut Lsp, name: &str) -> usize {
    let r = l.request("workspace/symbol", json!({ "query": name }));
    r.as_array()
        .unwrap()
        .iter()
        .filter(|s| s["name"] == name)
        .count()
}

/// Wait until `name` is found `n` times.
fn wait_found(l: &mut Lsp, name: &str, n: usize) {
    let t = Instant::now();
    loop {
        let k = found(l, name);
        if k == n {
            return;
        }
        assert!(
            t.elapsed() < Duration::from_secs(20),
            "{name}: found {k} times, expected {n}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// File events: 1 = created, 2 = changed, 3 = deleted.
fn events(l: &mut Lsp, changes: &[(&Path, u32)]) {
    let v: Vec<_> = changes
        .iter()
        .map(|(p, t)| json!({"uri": path_to_uri(p), "type": t}))
        .collect();
    l.notify("workspace/didChangeWatchedFiles", json!({ "changes": v }));
}

fn folders(l: &mut Lsp, added: &[&Path], removed: &[&Path]) {
    let v = |p: &[&Path]| -> Vec<_> {
        p.iter()
            .map(|p| json!({"uri": path_to_uri(p), "name": "f"}))
            .collect()
    };
    l.notify(
        "workspace/didChangeWorkspaceFolders",
        json!({"event": {"added": v(added), "removed": v(removed)}}),
    );
}

#[test]
fn a_folder_that_appears_or_moves_is_indexed() {
    let f = Fixture::with(&[("a.c", "int first;\n"), (".gitignore", "skip/\n")]);
    let mut l = f.server(json!({}));
    // Copied into the workspace: only the folder is reported.
    f.write("mod/src/new.c", b"int from_new_folder;\n");
    f.write("mod/skip/no.c", b"int ignored_symbol;\n");
    f.write("mod/build/no.c", b"int built_symbol;\n");
    events(&mut l, &[(&f.root.join("mod"), 1)]);
    wait_found(&mut l, "from_new_folder", 1);
    assert_eq!(found(&mut l, "ignored_symbol"), 0);
    assert_eq!(found(&mut l, "built_symbol"), 0);
    // Renamed.
    std::fs::rename(f.root.join("mod"), f.root.join("moved")).unwrap();
    events(
        &mut l,
        &[(&f.root.join("mod"), 3), (&f.root.join("moved"), 1)],
    );
    l.wait_next_ready();
    wait_found(&mut l, "from_new_folder", 1);
    // Files that vanished together with a folder event.
    std::fs::remove_file(f.root.join("moved/src/new.c")).unwrap();
    f.write("moved/src/other.c", b"int other_symbol;\n");
    events(&mut l, &[(&f.root.join("moved/src"), 1)]);
    wait_found(&mut l, "other_symbol", 1);
    assert_eq!(found(&mut l, "from_new_folder"), 0);
    assert_eq!(found(&mut l, "first"), 1);
    l.shutdown();
}

#[test]
fn a_changed_gitignore_takes_effect() {
    let f = Fixture::with(&[("a.c", "int first;\n"), ("gen/g.c", "int generated;\n")]);
    let mut l = f.server(json!({}));
    assert_eq!(found(&mut l, "generated"), 1);
    f.write(".gitignore", b"gen/\n");
    events(&mut l, &[(&f.root.join(".gitignore"), 1)]);
    wait_found(&mut l, "generated", 0);
    std::fs::remove_file(f.root.join(".gitignore")).unwrap();
    events(&mut l, &[(&f.root.join(".gitignore"), 3)]);
    wait_found(&mut l, "generated", 1);
    assert_eq!(found(&mut l, "first"), 1);
    l.shutdown();
}

#[test]
fn quick_folder_changes_are_all_applied() {
    let f = Fixture::with(&[("a.c", "int root_a;\n")]);
    let more: Vec<Fixture> = (0..4)
        .map(|i| Fixture::with(&[("x.c", format!("int root_x{i};\n").as_str())]))
        .collect();
    let mut l = f.server(json!({}));
    // One notification per folder, as fast as possible.
    for m in &more {
        folders(&mut l, &[&m.root], &[]);
    }
    folders(&mut l, &[], &[&more[0].root]);
    for i in 1..4 {
        wait_found(&mut l, &format!("root_x{i}"), 1);
    }
    wait_found(&mut l, "root_x0", 0);
    assert_eq!(found(&mut l, "root_a"), 1);
    l.shutdown();
}

#[test]
fn an_interrupted_scan_does_not_leave_half_a_file_behind() {
    // Large enough to be parsed in several chunks.
    let mut big = String::new();
    for i in 0..60_000 {
        big.push_str(&format!(
            "int big_function_{i}(int a) {{ return a + {i}; }}\n"
        ));
    }
    let f = Fixture::with(&[("big.c", &big)]);
    let other = Fixture::with(&[("o.c", "int other;\n")]);
    // Whenever the interruption comes, all symbols must be there at the end.
    for delay in [20, 60, 120, 250] {
        let _ = std::fs::remove_dir_all(&f.storage);
        let mut l = Lsp::start(&f.root, Some(&f.storage), json!({}));
        std::thread::sleep(Duration::from_millis(delay));
        folders(&mut l, &[&other.root], &[]);
        wait_found(&mut l, "other", 1);
        wait_found(&mut l, "big_function_59999", 1);
        assert_eq!(found(&mut l, "big_function_0"), 1);
        l.shutdown();
    }
}

#[test]
fn updates_are_not_postponed_forever() {
    let f = Fixture::with(&[("a.c", "int first;\n"), ("log.c", "int n0;\n")]);
    let mut l = f.server(json!({}));
    f.write("b.c", b"int second;\n");
    events(&mut l, &[(&f.root.join("b.c"), 1)]);
    // A build keeps touching files, never pausing for the debounce time.
    let t = Instant::now();
    let mut i = 0;
    while found(&mut l, "second") == 0 {
        assert!(t.elapsed() < Duration::from_secs(8), "update starved");
        i += 1;
        f.write("log.c", format!("int n{i};\n").as_bytes());
        events(&mut l, &[(&f.root.join("log.c"), 2)]);
        std::thread::sleep(Duration::from_millis(100));
    }
    l.shutdown();
}

/// A file that exists but cannot be opened for a moment keeps its symbols
/// and is indexed again once it is readable.
#[cfg(windows)]
#[test]
fn a_locked_file_is_not_forgotten() {
    use std::os::windows::fs::OpenOptionsExt;
    let f = Fixture::with(&[("a.c", "int locked_one;\n")]);
    let mut l = f.server(json!({}));
    let p = f.root.join("a.c");
    f.write("a.c", b"int locked_one, locked_two;\n");
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&p)
        .unwrap();
    events(&mut l, &[(&p, 2)]);
    l.wait_next_ready();
    assert_eq!(found(&mut l, "locked_one"), 1);
    assert_eq!(found(&mut l, "locked_two"), 0);
    drop(lock);
    // No further event is needed.
    wait_found(&mut l, "locked_two", 1);
    l.shutdown();
}

#[cfg(unix)]
#[test]
fn an_unreadable_file_is_not_forgotten() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::with(&[("a.c", "int locked_one;\n")]);
    let mut l = f.server(json!({}));
    let p = f.root.join("a.c");
    let mode = |m: u32| std::fs::set_permissions(&p, std::fs::Permissions::from_mode(m)).unwrap();
    f.write("a.c", b"int locked_one, locked_two;\n");
    mode(0);
    if std::fs::read(&p).is_ok() {
        return; // running as root: nothing is unreadable
    }
    events(&mut l, &[(&p, 2)]);
    l.wait_next_ready();
    assert_eq!(found(&mut l, "locked_one"), 1);
    assert_eq!(found(&mut l, "locked_two"), 0);
    mode(0o644);
    wait_found(&mut l, "locked_two", 1);
    l.shutdown();
}
