//! `preferPaths`: matching files come first; with exactly one preferred
//! match, F12 jumps right to it.
mod common;
use common::*;
use serde_json::{json, Value};

const HEADER: &str = "\
#define DEV_CLOCK 1
typedef struct { struct { int EN; } CTL_b; } R_X_Type;
#define R_X ((R_X_Type *) 0x100)
void dev_init(void);
";
const SOURCE: &str = "void dev_init(void) { dev_step(); }\nvoid dev_step(void) { }\n";
const MAIN: &str = "\
void run(void)
{
    R_X->CTL_b.EN = DEV_CLOCK;
    dev_init();
    own();
}
static void own(void) { }
";

fn fixture() -> Fixture {
    Fixture::with(&[
        ("app/main.c", MAIN),
        ("app/other.c", "void own(void) { }\n"),
        ("dev/a1/dev.h", HEADER),
        ("dev/a1/dev.c", SOURCE),
        ("dev/b2/dev.h", HEADER),
        ("dev/b2/dev.c", SOURCE),
        ("dev/b2/tests/dev.c", SOURCE),
        ("dev/c3/dev.h", HEADER),
        ("dev/c3/dev.c", SOURCE),
    ])
}

fn files(v: Vec<(String, u32, u32)>) -> Vec<String> {
    v.into_iter().map(|x| x.0).collect()
}

fn prefer(globs: Value) -> Value {
    json!({ "preferPaths": globs })
}

#[test]
fn one_preferred_match_is_a_direct_jump() {
    let f = fixture();
    // Without the setting all of them are offered.
    let mut l = f.server(json!({}));
    l.open("app/main.c");
    assert_eq!(l.def("app/main.c", "= |DEV_CLOCK", 0).len(), 3);
    l.shutdown();
    // The same from the cache: the setting does not cost a new index.
    for glob in [
        "dev/b2/**",
        "dev/b2",
        "dev/b2/",
        "**/b2/**",
        "**/b2",
        "dev\\b2\\**",
        "dev/{b2,x}",
    ] {
        let mut l = f.server(prefer(json!([glob])));
        l.open("app/main.c");
        let m = "app/main.c";
        for (needle, file) in [
            ("= |DEV_CLOCK", "dev/b2/dev.h"),
            ("R_X->|CTL_b", "dev/b2/dev.h"),
            ("CTL_b.|EN", "dev/b2/dev.h"),
            ("|R_X->", "dev/b2/dev.h"),
            // Test folders stay behind the others.
            ("|dev_init()", "dev/b2/dev.c"),
            // What the file defines itself is what it uses.
            ("|own()", "app/main.c"),
        ] {
            assert_eq!(files(l.def(m, needle, 0)), [file], "{glob} {needle}");
        }
        assert_eq!(files(l.decl(m, "|dev_init()", 0)), ["dev/b2/dev.h"]);
        let md = l.hover(m, "= |DEV_CLOCK", 0);
        assert!(
            md.contains("dev/b2/dev.h:1") && !md.contains("more"),
            "{md}"
        );
        l.shutdown();
    }
}

#[test]
fn several_or_no_preferred_matches() {
    let f = fixture();
    let m = "app/main.c";
    let all = ["dev/a1/dev.h", "dev/b2/dev.h", "dev/c3/dev.h"];
    for (globs, want) in [
        (json!(["dev/c3", "**/a1/*.h"]), vec![all[0], all[2]]),
        (json!(["dev/**"]), all.to_vec()),
        (json!(["nowhere/**", " ", "dev/[", 7]), all.to_vec()),
        (json!([]), all.to_vec()),
        // Relative to the workspace folder.
        (json!(["b2/**"]), all.to_vec()),
    ] {
        let mut l = f.server(prefer(globs.clone()));
        l.open(m);
        assert_eq!(files(l.def(m, "= |DEV_CLOCK", 0)), want, "{globs}");
        l.shutdown();
    }
}

#[test]
fn preferred_files_come_first_in_lists() {
    let f = fixture();
    let mut l = f.server(prefer(json!(["dev/c3"])));
    l.open("app/main.c");
    let r = l.request("workspace/symbol", json!({"query": "dev_step"}));
    let found: Value = r
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["location"].clone())
        .collect();
    let names = files(l.locations(&found));
    assert_eq!(names[0], "dev/c3/dev.c");
    assert_eq!(names[3], "dev/b2/tests/dev.c", "{names:?}");
    let r = l.at_request("textDocument/references", "app/main.c", "= |DEV_CLOCK", 0);
    assert_eq!(files(l.locations(&r))[..2], ["app/main.c", "dev/c3/dev.h"]);
    // Call hierarchy: the function called.
    let r = l.at_request(
        "textDocument/prepareCallHierarchy",
        "app/main.c",
        "void |run",
        0,
    );
    let r = l.request("callHierarchy/outgoingCalls", json!({"item": r[0]}));
    let to: Vec<&str> = r
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["to"]["name"] == "dev_init")
        .filter_map(|c| c["to"]["uri"].as_str())
        .collect();
    assert_eq!(to, [l.uri("dev/c3/dev.c")]);
    // Files added later count, too.
    f.write("dev/c3/new.h", b"#define LATE 1\n");
    f.write("dev/a1/new.h", b"#define LATE 1\n");
    f.write("app/late.c", b"int x = LATE;\n");
    let changes: Vec<Value> = ["dev/c3/new.h", "dev/a1/new.h", "app/late.c"]
        .iter()
        .map(|p| json!({"uri": l.uri(p), "type": 1}))
        .collect();
    l.notify(
        "workspace/didChangeWatchedFiles",
        json!({"changes": changes}),
    );
    l.wait_next_ready();
    l.open("app/late.c");
    assert_eq!(files(l.def("app/late.c", "= |LATE", 0)), ["dev/c3/new.h"]);
    l.shutdown();
}
