//! Call hierarchy (name based) over LSP.
mod common;
use common::*;
use serde_json::{json, Value};

fn server(opts: Value) -> (Fixture, Lsp) {
    let f = Fixture::new();
    let mut lsp = Lsp::start(&f.root, Some(&f.storage), opts);
    lsp.wait_ready();
    (f, lsp)
}

fn prepare(l: &mut Lsp, rel: &str, needle: &str) -> Value {
    l.at_request("textDocument/prepareCallHierarchy", rel, needle, 0)
}

fn names(v: &Value, side: &str) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .map(|c| c[side]["name"].as_str().unwrap().to_string())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn incoming_and_outgoing_calls() {
    let (_f, mut l) = server(json!({}));
    let c = "calls/calls.c";
    l.open(c);
    let items = prepare(&mut l, c, "    |mid();\n    (void)fact");
    let mid = items[0].clone();
    assert_eq!(items.as_array().unwrap().len(), 1);
    assert_eq!(mid["name"], "mid");
    let (line, ch) = l.pos(c, "static void |mid(void)", 0);
    assert_eq!(
        mid["selectionRange"]["start"],
        json!({"line": line, "character": ch})
    );

    let inc = l.request("callHierarchy/incomingCalls", json!({ "item": mid }));
    assert_eq!(names(&inc, "from"), vec!["Calls_Top", "Calls_Other"]);
    let (tl, tc) = l.pos(c, "void |Calls_Top(", 0);
    assert_eq!(
        inc[0]["from"]["selectionRange"]["start"],
        json!({"line": tl, "character": tc})
    );
    let (cl, cc) = l.pos(c, "    |mid();\n    (void)fact", 0);
    assert_eq!(
        inc[0]["fromRanges"][0]["start"],
        json!({"line": cl, "character": cc})
    );

    // Outgoing: function pointers, fields and unknown macros are skipped.
    let top = prepare(&mut l, c, "void |Calls_Top(")[0].clone();
    let out = l.request("callHierarchy/outgoingCalls", json!({ "item": top }));
    assert_eq!(names(&out, "to"), vec!["mid", "fact"]);

    // Two calls of leaf() in mid(): one item, two ranges.
    let leaf = prepare(&mut l, c, "static void |leaf(void)")[0].clone();
    let inc = l.request("callHierarchy/incomingCalls", json!({ "item": leaf }));
    assert_eq!(names(&inc, "from"), vec!["mid"]);
    assert_eq!(inc[0]["fromRanges"].as_array().unwrap().len(), 2);

    // Recursion.
    let fact = prepare(&mut l, c, "n * |fact(n - 1u)")[0].clone();
    let inc = l.request(
        "callHierarchy/incomingCalls",
        json!({ "item": fact.clone() }),
    );
    assert_eq!(names(&inc, "from"), vec!["fact", "Calls_Top"]);
    let out = l.request("callHierarchy/outgoingCalls", json!({ "item": fact }));
    assert_eq!(names(&out, "to"), vec!["fact"]);

    // Not functions: nothing to prepare.
    assert!(prepare(&mut l, c, "    |fp(1u);").is_null());
    assert!(prepare(&mut l, c, "    |cb_table[0](2u);").is_null());
    l.shutdown();
}

#[test]
fn calls_from_tests_and_other_files() {
    let (_f, mut l) = server(json!({}));
    l.open("app/main.c");
    let init = prepare(&mut l, "app/main.c", "(void)|Can_Init(0u)")[0].clone();
    assert_eq!(init["name"], "Can_Init");
    assert!(init["uri"].as_str().unwrap().ends_with("can/can_driver.c"));
    let inc = l.request("callHierarchy/incomingCalls", json!({ "item": init }));
    let from = names(&inc, "from");
    // A macro-declared test calls it too.
    assert!(from.contains(&"InitSetsResetMode".to_string()), "{from:?}");
    assert!(from.contains(&"main".to_string()), "{from:?}");
    let test = inc
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["from"]["name"] == "InitSetsResetMode")
        .unwrap();
    let (tl, tc) = l.pos("unity/test_can.c", "TEST(CanDriver, |InitSetsResetMode)", 0);
    assert_eq!(
        test["from"]["selectionRange"]["start"],
        json!({"line": tl, "character": tc})
    );
    // Outgoing calls of a test.
    l.open("unity/test_can.c");
    let t = prepare(
        &mut l,
        "unity/test_can.c",
        "TEST(CanDriver, |InitSetsResetMode)",
    )[0]
    .clone();
    let out = l.request("callHierarchy/outgoingCalls", json!({ "item": t }));
    assert_eq!(names(&out, "to"), vec!["Can_Init"]);
    // Edits in an open document are seen before saving.
    l.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": l.uri("unity/test_can.c"), "version": 2}, "contentChanges": [{"text": "void extra(void) { Can_Init(1u); }\n"}]}),
    );
    let _ = l.request(
        "textDocument/documentSymbol",
        json!({"textDocument": {"uri": l.uri("unity/test_can.c")}}),
    );
    let init = prepare(&mut l, "app/main.c", "(void)|Can_Init(0u)")[0].clone();
    let inc = l.request("callHierarchy/incomingCalls", json!({ "item": init }));
    let from = names(&inc, "from");
    assert!(from.contains(&"extra".to_string()), "{from:?}");
    assert!(!from.contains(&"InitSetsResetMode".to_string()), "{from:?}");
    l.shutdown();
}

#[test]
fn call_hierarchy_can_be_disabled() {
    let f = Fixture::new();
    let mut l = Lsp::start(
        &f.root,
        Some(&f.storage),
        json!({"callHierarchy": {"enable": false}}),
    );
    l.wait_ready();
    l.open("calls/calls.c");
    assert!(prepare(&mut l, "calls/calls.c", "    |mid();\n    (void)fact").is_null());
    l.shutdown();
}

#[test]
fn calls_from_functions_declared_by_a_macro() {
    let f = Fixture::with(&[(
        "tasks.c",
        "\
static void helper(void *p) { }
static TASK_FUNCTION( idle, pvArg )
{
    helper( pvArg );
}
TASK_FUNCTION( timer, pvArg ) /* no parameter is used */
{
    helper( 0 );
}
",
    )]);
    let mut l = f.server(json!({}));
    l.open("tasks.c");
    let item = prepare(&mut l, "tasks.c", "void |helper(")[0].clone();
    let inc = l.request("callHierarchy/incomingCalls", json!({ "item": item }));
    let mut from = names(&inc, "from");
    from.sort();
    assert_eq!(from[0], "idle");
    assert_eq!(from.len(), 2, "{from:?}");
    l.shutdown();
}
