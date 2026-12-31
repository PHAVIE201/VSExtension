//! Open documents with unsaved changes: positions refer to what the editor
//! shows, not to what is on the disk.
mod common;
use common::*;
use serde_json::{json, Value};

/// Insert `text` at the top of an open document (nothing is saved).
fn insert_top(l: &mut Lsp, rel: &str, version: i32, text: &str) {
    let uri = l.uri(rel);
    l.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": uri, "version": version}, "contentChanges": [
            {"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "text": text}]}),
    );
}

const API: &str = "/** Starts it. */\nint api_start(int ch)\n{\n  return helper(ch);\n}\n";
const MAIN: &str = "int main(void)\n{\n  api_start(1);\n  return 0;\n}\n";

fn fixture() -> Fixture {
    Fixture::with(&[
        ("api.c", API),
        ("main.c", MAIN),
        ("helper.c", "int helper(int n) { return n; }\n"),
    ])
}

#[test]
fn definition_and_hover_in_another_unsaved_document() {
    let f = fixture();
    let mut l = f.server(json!({}));
    l.open("main.c");
    l.open("api.c");
    insert_top(&mut l, "api.c", 2, "int new_one;\n\n\n");
    let want = vec![("api.c".to_string(), 4, 4)];
    assert_eq!(l.def("main.c", "|api_start(1)", 0), want);
    let code = l.hover_code("main.c", "|api_start(1)", 0);
    assert_eq!(code, "/** Starts it. */\nint api_start(int ch)");
    // Restored by the editor with changes from the last session: the text
    // that is opened differs from the file.
    let uri = l.uri("api.c");
    l.notify(
        "textDocument/didClose",
        json!({"textDocument": {"uri": uri}}),
    );
    l.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": uri, "languageId": "c", "version": 1, "text": format!("\n{API}")}}),
    );
    assert_eq!(
        l.def("main.c", "|api_start(1)", 0),
        vec![("api.c".to_string(), 2, 4)]
    );
    // Closed without saving.
    l.notify(
        "textDocument/didClose",
        json!({"textDocument": {"uri": uri}}),
    );
    assert_eq!(
        l.def("main.c", "|api_start(1)", 0),
        vec![("api.c".to_string(), 1, 4)]
    );
    l.shutdown();
}

#[test]
fn symbols_and_calls_in_unsaved_documents() {
    let f = fixture();
    let mut l = f.server(json!({}));
    l.open("main.c");
    l.open("api.c");
    insert_top(&mut l, "api.c", 2, "\n\n");
    insert_top(&mut l, "main.c", 2, "\n");
    let line = |v: &Value| v["range"]["start"]["line"].as_u64().unwrap();
    let ws = l.request("workspace/symbol", json!({"query": "api_start"}));
    assert_eq!(line(&ws[0]["location"]), 3, "{ws}");

    l.open("helper.c");
    let item = l.at_request(
        "textDocument/prepareCallHierarchy",
        "helper.c",
        "int |helper",
        0,
    );
    let inc = l.request("callHierarchy/incomingCalls", json!({"item": item[0]}));
    assert_eq!(inc[0]["from"]["name"], "api_start", "{inc}");
    assert_eq!(line(&inc[0]["from"]), 3, "{inc}");
    assert_eq!(inc[0]["fromRanges"][0]["start"]["line"], 5, "{inc}");
    let up = l.request(
        "callHierarchy/incomingCalls",
        json!({"item": inc[0]["from"]}),
    );
    assert_eq!(up[0]["from"]["name"], "main", "{up}");
    assert_eq!(line(&up[0]["from"]), 1, "{up}");
    let down = l.request(
        "callHierarchy/outgoingCalls",
        json!({"item": up[0]["from"]}),
    );
    assert_eq!(down[0]["to"]["name"], "api_start", "{down}");
    assert_eq!(line(&down[0]["to"]), 3, "{down}");
    l.shutdown();
}

#[test]
fn references_use_the_live_text_of_every_open_document() {
    let f = fixture();
    let mut l = f.server(json!({}));
    l.open("helper.c");
    l.open("main.c");
    // `helper` was not used in this file when it was indexed.
    insert_top(&mut l, "main.c", 2, "int again = helper(1);\n");
    let refs = |l: &mut Lsp, decl: bool| {
        let (line, character) = l.pos("helper.c", "int |helper", 0);
        let uri = l.uri("helper.c");
        let r = l.request(
            "textDocument/references",
            json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": character}, "context": {"includeDeclaration": decl}}),
        );
        let mut v = l.locations(&r);
        v.sort();
        v
    };
    let at = |f: &str, l: u32, c: u32| (f.to_string(), l, c);
    assert_eq!(
        refs(&mut l, true),
        [at("api.c", 3, 9), at("helper.c", 0, 4), at("main.c", 0, 12)]
    );
    // The declaration is recognized although it moved.
    insert_top(&mut l, "helper.c", 2, "\n");
    let uri = l.uri("helper.c");
    let r = l.request(
        "textDocument/references",
        json!({"textDocument": {"uri": uri}, "position": {"line": 1, "character": 5}, "context": {"includeDeclaration": false}}),
    );
    let mut v = l.locations(&r);
    v.sort();
    assert_eq!(v, [at("api.c", 3, 9), at("main.c", 0, 12)]);
    l.shutdown();
}

#[test]
fn a_reopened_document_does_not_show_the_old_hover() {
    let f = fixture();
    let mut l = f.server(json!({}));
    let uri = l.uri("api.c");
    let open = |l: &mut Lsp, text: &str| {
        l.notify(
            "textDocument/didOpen",
            json!({"textDocument": {"uri": uri, "languageId": "c", "version": 1, "text": text}}),
        );
    };
    l.open("main.c");
    open(&mut l, API);
    assert!(l
        .hover("main.c", "|api_start(1)", 0)
        .contains("int api_start(int ch)"));
    l.notify(
        "textDocument/didClose",
        json!({"textDocument": {"uri": uri}}),
    );
    open(&mut l, &API.replace("int ch)", "int id)"));
    assert!(l
        .hover("main.c", "|api_start(1)", 0)
        .contains("int api_start(int id)"));
    l.shutdown();
}

#[test]
fn byte_order_marks() {
    let text = "#define FIRST_MACRO 1 /* é */\nint after_mark = FIRST_MACRO;\n";
    let utf16 = |bom: u16, le: bool| -> Vec<u8> {
        std::iter::once(bom)
            .chain(text.encode_utf16())
            .flat_map(|u| if le { u.to_le_bytes() } else { u.to_be_bytes() })
            .collect()
    };
    let mut utf8 = b"\xEF\xBB\xBF".to_vec();
    utf8.extend_from_slice(text.as_bytes());
    for (name, bytes) in [
        ("utf8", utf8),
        ("utf16le", utf16(0xFEFF, true)),
        ("utf16be", utf16(0xFEFF, false)),
    ] {
        let f = Fixture::with(&[("m.c", "int k = FIRST_MACRO + after_mark;\n")]);
        f.write("marked.h", &bytes);
        let mut l = f.server(json!({}));
        l.open("m.c");
        let at = |l: u32, c: u32| ("marked.h".to_string(), l, c);
        assert_eq!(l.def("m.c", "|FIRST_MACRO", 0), vec![at(0, 8)], "{name}");
        assert_eq!(l.def("m.c", "|after_mark", 0), vec![at(1, 4)], "{name}");
        assert_eq!(
            l.hover_code("m.c", "|FIRST_MACRO", 0),
            "#define FIRST_MACRO 1 /* é */",
            "{name}"
        );
        let r = l.at_request("textDocument/references", "m.c", "|FIRST_MACRO", 0);
        let mut v = l.locations(&r);
        v.sort();
        assert_eq!(v[1..], [at(0, 8), at(1, 17)], "{name}");
        l.shutdown();
    }
}

/// A header of more than 2 MB: as long as it is what was indexed, its symbols
/// come from the index; the answers must be the same as from its text.
#[test]
fn big_open_headers() {
    let unit = |i: usize| {
        format!(
            "typedef struct st_u{i} {{ union {{ unsigned long LONG; struct {{ unsigned long EN{i}:1; }} BIT; }} CTRL; }} u{i}_t; /**< unit {i} */\n\
             #define U{i} (*(volatile u{i}_t *)0x{i:08X})\n"
        )
    };
    let big: String = (0..14_000).map(unit).collect();
    assert!(big.len() > 2 << 20 && big.len() < 8 << 20);
    let last = "static inline void use(void) { U13000.CTRL.BIT.EN13000 = 1; }\n";
    let f = Fixture::with(&[("big.h", &format!("{big}{last}")), ("other.h", "int o;\n")]);
    let mut l = f.server(json!({}));
    l.open("big.h");
    let uri = l.uri("big.h");
    let check = |l: &mut Lsp, moved: u32| {
        let line = 28_000 + moved;
        let mut ask = |method: &str, line: u32, col: usize| {
            l.request(
                method,
                json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": col},
                       "context": {"includeDeclaration": true}}),
            )
        };
        let start = |v: &Value| {
            assert_eq!(v.as_array().map(Vec::len), Some(1), "{v}");
            v[0]["range"]["start"]["line"].as_u64().unwrap() as u32
        };
        let at = |s: &str| last.find(s).unwrap();
        let d = ask("textDocument/definition", line, at("U13000"));
        assert_eq!(start(&d), 26_001 + moved);
        let d = ask("textDocument/definition", line, at("EN13000"));
        assert_eq!(start(&d), 26_000 + moved);
        let h = ask("textDocument/hover", line, at("U13000"));
        assert!(h.to_string().contains("#define U13000 "), "{h}");
        let r = ask("textDocument/references", line, at("EN13000"));
        let lines: Vec<_> = r
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["range"]["start"]["line"].as_u64())
            .collect();
        assert_eq!(lines, [Some(26_000 + moved as u64), Some(line as u64)]);
        let o = l.request(
            "textDocument/documentSymbol",
            json!({"textDocument": {"uri": uri}}),
        );
        assert!(o
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "u5_t" && s["selectionRange"]["start"]["line"] == 10 + moved));
    };
    check(&mut l, 0);
    insert_top(&mut l, "big.h", 2, "\n\n\n");
    check(&mut l, 3);
    l.notify(
        "textDocument/didClose",
        json!({"textDocument": {"uri": uri}}),
    );
    // Gone from the index while it is open: its own text is enough.
    l.open("big.h");
    check(&mut l, 0);
    std::fs::remove_file(f.root.join("big.h")).unwrap();
    l.notify(
        "workspace/didChangeWatchedFiles",
        json!({"changes": [{"uri": uri, "type": 3}]}),
    );
    let gone = |l: &mut Lsp| {
        let r = l.request("workspace/symbol", json!({"query": "u77_t"}));
        r.as_array().is_none_or(Vec::is_empty)
    };
    for _ in 0..200 {
        if gone(&mut l) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(gone(&mut l));
    check(&mut l, 0);
    l.shutdown();
}
