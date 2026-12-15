//! documentSymbol, workspace/symbol, references over LSP.
mod common;
use common::*;
use serde_json::{json, Value};

fn server(opts: Value) -> (Fixture, Lsp) {
    let f = Fixture::new();
    let mut lsp = Lsp::start(&f.root, Some(&f.storage), opts);
    lsp.wait_ready();
    (f, lsp)
}

fn find<'a>(syms: &'a [Value], name: &str) -> &'a Value {
    syms.iter()
        .find(|s| s["name"] == name)
        .unwrap_or_else(|| panic!("{name} not in outline"))
}

fn children(v: &Value) -> Vec<Value> {
    v["children"].as_array().cloned().unwrap_or_default()
}

#[test]
fn document_symbols_are_nested() {
    let (_f, mut l) = server(json!({}));
    l.open("can/can_driver.h");
    let r = l.request(
        "textDocument/documentSymbol",
        json!({"textDocument": {"uri": l.uri("can/can_driver.h")}}),
    );
    let top = r.as_array().unwrap().clone();
    for n in [
        "CAN_MAX_CH",
        "CAN_CH_ENABLED",
        "Can_StateType",
        "Can_MsgType",
        "Can_CtrlType",
        "Can_Ctrl",
        "Can_Init",
        "Can_MainFunction",
    ] {
        find(&top, n);
    }
    let msg = find(&top, "Can_MsgType");
    let tag = children(msg);
    let tag = find(&tag, "Can_Msg_tag");
    let fields: Vec<String> = children(tag)
        .iter()
        .map(|c| c["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(fields, vec!["id", "dlc", "data"]);
    let st = children(find(&top, "Can_StateType"));
    let consts: Vec<&str> = st.iter().map(|c| c["name"].as_str().unwrap()).collect();
    assert_eq!(
        consts,
        vec!["CAN_STATE_STOPPED", "CAN_STATE_STARTED", "CAN_STATE_SLEEP"]
    );
    let ctrl = children(find(&top, "Can_CtrlType"));
    let counters = find(&ctrl, "counters");
    let c: Vec<&str> = counters["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(c, vec!["tx", "rx"]);
    // Ranges are well formed: selectionRange inside range.
    fn check(v: &Value) {
        let r = &v["range"];
        let s = &v["selectionRange"];
        let p = |x: &Value| {
            (
                x["line"].as_u64().unwrap(),
                x["character"].as_u64().unwrap(),
            )
        };
        assert!(
            p(&r["start"]) <= p(&s["start"]) && p(&s["end"]) <= p(&r["end"]),
            "{v}"
        );
        for c in v["children"].as_array().into_iter().flatten() {
            check(c);
        }
    }
    for s in &top {
        check(s);
    }
    // Register header outline
    l.open("can/can_regs.h");
    let r = l.request(
        "textDocument/documentSymbol",
        json!({"textDocument": {"uri": l.uri("can/can_regs.h")}}),
    );
    let top = r.as_array().unwrap().clone();
    let st = find(&top, "st_rscan");
    let cfg = find(&children(st), "C0CFG").clone();
    assert!(children(&cfg).iter().any(|c| c["name"] == "BIT"));
    l.shutdown();
}

#[test]
fn workspace_symbols_rank_and_limit() {
    let (_f, mut l) = server(json!({"workspaceSymbol": {"maxResults": 3}}));
    let r = l.request("workspace/symbol", json!({"query": "Can_Init"}));
    let a = r.as_array().unwrap();
    assert!(!a.is_empty() && a.len() <= 3);
    assert_eq!(a[0]["name"], "Can_Init");
    // Only definitions when a definition exists (no prototype duplicates).
    let uris: Vec<&str> = a
        .iter()
        .filter(|s| s["name"] == "Can_Init")
        .map(|s| s["location"]["uri"].as_str().unwrap())
        .collect();
    assert!(uris.iter().all(|u| u.ends_with(".c")), "{uris:?}");
    // fuzzy + case-insensitive
    let r = l.request("workspace/symbol", json!({"query": "can_mainfunc"}));
    assert_eq!(r[0]["name"], "Can_MainFunction");
    let r = l.request("workspace/symbol", json!({"query": "cmf"}));
    assert!(r
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["name"] == "Can_MainFunction"));
    let r = l.request("workspace/symbol", json!({"query": ""}));
    assert_eq!(r.as_array().unwrap().len(), 0);
    // Fields carry their container
    let r = l.request("workspace/symbol", json!({"query": "TSEG1"}));
    assert_eq!(r[0]["containerName"], "st_rscan::C0CFG::BIT");
    l.shutdown();
}

#[test]
fn references_are_token_matches_with_limits() {
    let (_f, mut l) = server(json!({}));
    l.open("can/can_driver.c");
    let (line, ch) = l.pos("can/can_driver.c", "|Can_ErrorCount += ", 0);
    let uri = l.uri("can/can_driver.c");
    let all = l.request("textDocument/references", json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": ch}, "context": {"includeDeclaration": true}}));
    let locs = l.locations(&all);
    assert_eq!(locs.len(), 4, "{locs:?}");
    assert!(locs.iter().any(|x| x.0 == "can/can_driver.h"));
    let refs = l.request("textDocument/references", json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": ch}, "context": {"includeDeclaration": false}}));
    assert_eq!(l.locations(&refs).len(), 2, "{refs}");
    // Local variable: only within its function.
    let (line, ch) = l.pos("can/can_driver.c", "= |counter;", 0);
    let r = l.request("textDocument/references", json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": ch}, "context": {"includeDeclaration": true}}));
    let locs = l.locations(&r);
    assert_eq!(locs.len(), 2, "{locs:?}");
    l.shutdown();
    // Limit and disable switches.
    let (_f, mut l) = server(json!({"references": {"maxResults": 1}}));
    l.open("can/can_driver.c");
    let (line, ch) = l.pos("can/can_driver.c", "|Can_ErrorCount += ", 0);
    let r = l.request("textDocument/references", json!({"textDocument": {"uri": l.uri("can/can_driver.c")}, "position": {"line": line, "character": ch}, "context": {"includeDeclaration": true}}));
    assert_eq!(l.locations(&r).len(), 1);
    l.shutdown();
    let f = Fixture::new();
    let mut l = Lsp::start(&f.root, None, json!({"references": {"enable": false}}));
    l.wait_ready();
    l.open("can/can_driver.c");
    let r = l.request("textDocument/references", json!({"textDocument": {"uri": l.uri("can/can_driver.c")}, "position": {"line": 4, "character": 8}, "context": {"includeDeclaration": true}}));
    assert!(r.is_null());
    l.shutdown();
}

#[test]
fn stats_and_unknown_requests() {
    let (_f, mut l) = server(json!({}));
    let s = l.request("cNavLite/stats", Value::Null);
    assert_eq!(s["files"], TESTDATA_FILES);
    assert!(s["symbols"].as_u64().unwrap() > 50);
    assert!(s["indexBytes"].as_u64().unwrap() > 0);
    let e = l.request("textDocument/hover", json!({}));
    assert!(e.get("error").is_some());
    // Requests on unknown documents are answered, not crashed on.
    let r = l.request("textDocument/definition", json!({"textDocument": {"uri": "file:///nope/x.c"}, "position": {"line": 0, "character": 0}}));
    assert!(r.is_null());
    let r = l.request("textDocument/definition", json!({"bad": "params"}));
    assert!(r.get("error").is_some());
    l.shutdown();
}
