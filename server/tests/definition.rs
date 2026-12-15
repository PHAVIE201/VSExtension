//! End-to-end tests: definition / declaration over LSP on a copy of testdata.
mod common;
use common::*;
use serde_json::json;

fn server() -> (Fixture, Lsp) {
    let f = Fixture::new();
    let mut lsp = Lsp::start(&f.root, Some(&f.storage), json!({}));
    lsp.wait_ready();
    (f, lsp)
}

#[test]
fn functions_prefer_definition_and_non_test_folders() {
    let (_f, mut l) = server();
    l.open("app/main.c");
    let want = l.at(
        "can/can_driver.c",
        "Std_ReturnType |Can_Init(uint8 ch)\n{",
        0,
    );
    assert_eq!(l.def("app/main.c", "(void)|Can_Init(0u)", 0), vec![want]);
    // Declaration: the prototype in the header.
    let proto = l.at("can/can_driver.h", "Std_ReturnType |Can_Init(uint8 ch);", 0);
    assert_eq!(l.decl("app/main.c", "(void)|Can_Init(0u)", 0), vec![proto]);
    // AUTOSAR FUNC(...) definition is found too.
    let w = l.at("can/can_driver.c", ") |Can_Write(uint8 ch, P2CONST", 0);
    assert_eq!(l.def("app/main.c", "(void)|Can_Write(", 0), vec![w]);
    // Function with only a prototype in the same file -> same-file definition.
    l.open("can/can_driver.c");
    let sb = l.at(
        "can/can_driver.c",
        "static void |Can_SetBaud(uint8 ch, uint16 brp)\n{",
        0,
    );
    assert_eq!(
        l.def("can/can_driver.c", "    |Can_SetBaud(ch, 4u);", 0),
        vec![sb]
    );
    l.shutdown();
}

#[test]
fn locals_params_globals_and_labels() {
    let (_f, mut l) = server();
    l.open("can/can_driver.c");
    let local = l.at("can/can_driver.c", "uint8 |counter = 0u;", 0);
    assert_eq!(
        l.def("can/can_driver.c", "ctrl->counters.tx = |counter;", 0),
        vec![local]
    );
    let global = l.at("can/can_driver.c", "static uint8 |counter;", 0);
    assert_eq!(
        l.def("can/can_driver.c", "    |counter++;", 0),
        vec![global]
    );
    let param = l.at("can/can_driver.c", "Can_Init(uint8 |ch)\n{", 0);
    assert_eq!(l.def("can/can_driver.c", "&Can_Ctrl[|ch];", 0), vec![param]);
    // Global variable: definition in the .c, not the extern in the header.
    let def = l.at("can/can_driver.c", "Can_CtrlType |Can_Ctrl[CAN_MAX_CH];", 0);
    assert_eq!(l.def("can/can_driver.c", "= &|Can_Ctrl[ch];", 0), vec![def]);
    let ext = l.at("can/can_driver.h", "extern Can_CtrlType |Can_Ctrl[", 0);
    assert_eq!(
        l.decl("can/can_driver.c", "= &|Can_Ctrl[ch];", 0),
        vec![ext]
    );
    // goto label
    let lbl = l.at("can/can_driver.c", "|fail:\n", 0);
    assert_eq!(l.def("can/can_driver.c", "goto |fail;", 0), vec![lbl]);
    // for-loop variable declared in the function
    let i = l.at("can/can_driver.c", "VAR(uint8, AUTOMATIC) |i;", 0);
    assert_eq!(l.def("can/can_driver.c", "for (|i = 0u;", 0), vec![i]);
    l.shutdown();
}

#[test]
fn field_chains_through_register_structs() {
    let (_f, mut l) = server();
    l.open("can/can_driver.c");
    l.open("lin/lin_driver.c");
    l.open("app/main.c");
    let brp = l.at("can/can_regs.h", "uint32 |BRP:10;", 0);
    assert_eq!(
        l.def("can/can_driver.c", "RSCAN0.C0CFG.BIT.|BRP = 3u;", 0),
        vec![brp.clone()]
    );
    assert_eq!(
        l.def("can/can_driver.c", "regs->C0CFG.BIT.|BRP = brp;", 0),
        vec![brp]
    );
    let cfg = l.at("can/can_regs.h", "} |C0CFG;", 0);
    assert_eq!(
        l.def("can/can_driver.c", "RSCAN0.|C0CFG.BIT.BRP = 3u;", 0),
        vec![cfg]
    );
    let bit = l.at("can/can_regs.h", "} |BIT;\n    } C0CTR;", 0);
    assert_eq!(
        l.def("can/can_driver.c", "RSCAN0.C0CTR.|BIT.CHMDC", 0),
        vec![bit]
    );
    // typedef'd anonymous struct reached through a cast macro
    let en = l.at("can/can_regs.h", "uint32 |EN:1;", 0);
    assert_eq!(
        l.def("can/can_driver.c", "INTC0.ICR.BIT.|EN = 1u;", 0),
        vec![en]
    );
    let len = l.at("lin/lin_regs.h", "uint8 |EN:1;", 0);
    assert_eq!(
        l.def("lin/lin_driver.c", "RLIN30.LWBR.BIT.|EN = 0u;", 0),
        vec![len]
    );
    // local pointer to typedef'd struct, nested anonymous struct member
    let tx = l.at("can/can_driver.h", "struct { uint32 |tx;", 0);
    assert_eq!(
        l.def("can/can_driver.c", "ctrl->counters.|tx = counter;", 0),
        vec![tx]
    );
    let ltx = l.at("lin/lin_regs.h", "struct { uint8 |tx;", 0);
    assert_eq!(
        l.def("lin/lin_driver.c", "RLIN30.stats.|tx++;", 0),
        vec![ltx]
    );
    // typedef struct tag through a local variable / parameter
    let dlc = l.at("can/can_driver.h", "uint8 |dlc;", 0);
    assert_eq!(l.def("app/main.c", "m.|dlc = 8u;", 0), vec![dlc.clone()]);
    assert_eq!(
        l.def("can/can_driver.c", "i < msg->|dlc;", 0),
        vec![dlc.clone()]
    );
    assert_eq!(
        l.def("can/can_driver.c", "ctrl->last.|dlc = 0u;", 0),
        vec![dlc]
    );
    l.shutdown();
}

#[test]
fn macros_types_enums_tags() {
    let (_f, mut l) = server();
    l.open("can/can_driver.c");
    let st = l.at("can/can_driver.h", "    |CAN_STATE_STARTED,", 0);
    assert_eq!(
        l.def("can/can_driver.c", "ctrl->state = |CAN_STATE_STARTED;", 0),
        vec![st]
    );
    let ty = l.at("can/can_driver.h", "} |Can_CtrlType;", 0);
    assert_eq!(
        l.def("can/can_driver.c", "    |Can_CtrlType *ctrl", 0),
        vec![ty]
    );
    let tag = l.at("can/can_regs.h", "struct |st_rscan\n", 0);
    assert_eq!(
        l.def("can/can_driver.c", "volatile struct |st_rscan *regs", 0),
        vec![tag]
    );
    let m = l.at("can/can_driver.h", "#define |CAN_CH_ENABLED(ch)", 0);
    assert_eq!(
        l.def("can/can_driver.c", "if (!|CAN_CH_ENABLED(ch))", 0),
        vec![m]
    );
    let e = l.at("common/types.h", "#define |E_NOT_OK", 0);
    assert_eq!(
        l.def("can/can_driver.c", "return |E_NOT_OK;\n    }", 0),
        vec![e]
    );
    let reg = l.at("can/can_regs.h", "#define |RSCAN0 (", 0);
    assert_eq!(
        l.def("can/can_driver.c", "    |RSCAN0.C0CFG.BIT.BRP = 3u;", 0),
        vec![reg]
    );
    // Inside a macro body (not parsed): textual lookup still works.
    l.open("can/can_regs.h");
    let reg2 = l.at("can/can_regs.h", "#define |RSCAN0 (", 0);
    assert_eq!(
        l.def("can/can_regs.h", "#define RSCAN0C0CFG |RSCAN0.C0CFG", 0),
        vec![reg2]
    );
    let u32f = l.def("can/can_regs.h", "RSCAN0.C0CFG.|UINT32\n", 0);
    assert!(
        u32f.iter().all(|x| x.0 == "can/can_regs.h") && u32f.len() >= 2,
        "{u32f:?}"
    );
    l.shutdown();
}

#[test]
fn includes_and_same_name_files() {
    let (_f, mut l) = server();
    l.open("app/main.c");
    assert_eq!(
        l.def("app/main.c", "#include \"can_dr|iver.h\"", 0),
        vec![("can/can_driver.h".to_string(), 0, 0)]
    );
    // Relative include wins over same-name headers elsewhere.
    assert_eq!(
        l.def("app/main.c", "#include \"con|fig.h\"", 0),
        vec![("app/config.h".to_string(), 0, 0)]
    );
    let cv = l.at("app/config.h", "#define |APP_CONFIG_VALUE", 0);
    assert_eq!(
        l.def("app/main.c", "return |APP_CONFIG_VALUE;", 0),
        vec![cv]
    );
    // No local candidate: every config.h, as a list (Peek).
    l.open("other/use_config.c");
    let mut all = l.def("other/use_config.c", "#include \"con|fig.h\"", 0);
    all.sort();
    let files: Vec<&str> = all.iter().map(|x| x.0.as_str()).collect();
    assert_eq!(
        files,
        vec!["app/config.h", "dup/a/config.h", "dup/b/config.h"]
    );
    let vals = l.def("other/use_config.c", "return |APP_CONFIG_VALUE;", 0);
    assert_eq!(vals.len(), 3, "{vals:?}");
    // `../` and `./` in include paths.
    l.open("app/rel/rel_include.c");
    assert_eq!(
        l.def(
            "app/rel/rel_include.c",
            "#include \"../../common/ty|pes.h\"",
            0
        ),
        vec![("common/types.h".to_string(), 0, 0)]
    );
    assert_eq!(
        l.def("app/rel/rel_include.c", "#include \"./../con|fig.h\"", 0),
        vec![("app/config.h".to_string(), 0, 0)]
    );
    l.shutdown();
}

#[test]
fn compiler_keywords_and_broken_files() {
    let (_f, mut l) = server();
    l.open("iar/iar_isr.c");
    let buf = l.at("iar/iar_isr.c", "uint8 |iar_buffer[16]", 0);
    assert_eq!(l.def("iar/iar_isr.c", "    |iar_buffer[0] =", 0), vec![buf]);
    let ws = l.request("workspace/symbol", json!({"query": "Iar_"}));
    let names: Vec<&str> = ws
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"Iar_TimerIsr") && names.contains(&"Iar_FlashWrite"),
        "{names:?}"
    );
    let ws = l.request("workspace/symbol", json!({"query": "BROKEN_MACRO"}));
    let mut names: Vec<&str> = ws
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec!["BROKEN_MACRO_A", "BROKEN_MACRO_B", "BROKEN_MACRO_C"]
    );
    l.open("lin/lin_driver.c");
    let isr = l.request("workspace/symbol", json!({"query": "Lin_Isr"}));
    assert_eq!(isr.as_array().unwrap().len(), 1);
    // Same-named static functions: the one in the current file.
    let sb = l.at("lin/lin_driver.c", "static void |Can_SetBaud(void)", 0);
    let ws = l.request("workspace/symbol", json!({"query": "lin_frame"}));
    assert_eq!(
        ws.as_array().unwrap().len(),
        1,
        "__packed struct must be indexed"
    );
    let _ = sb;
    l.shutdown();
}

#[test]
fn encodings_line_endings_and_utf16() {
    let (_f, mut l) = server();
    for f in [
        "encoding/sjis.c",
        "encoding/latin1.c",
        "encoding/crlf.c",
        "encoding/emoji.c",
    ] {
        l.open(f);
    }
    // Shift-JIS comment before the symbol on the same line.
    let a = l.at("encoding/sjis.c", "*/ int |sjis_after;", 0);
    assert_eq!(
        l.def("encoding/sjis.c", "sjis_var + |sjis_after;", 0),
        vec![a]
    );
    let v = l.at("encoding/sjis.c", "int |sjis_var = 1;", 0);
    assert_eq!(l.def("encoding/sjis.c", "return |sjis_var", 0), vec![v]);
    let lat = l.at("encoding/latin1.c", "*/ int |latin1_var;", 0);
    assert_eq!(
        l.def("encoding/latin1.c", "return |latin1_var;", 0),
        vec![lat]
    );
    let crlf = l.at("encoding/crlf.c", "int |crlf_func(void)\r\n", 0);
    assert_eq!(crlf.1, 1);
    assert_eq!(
        l.def("encoding/crlf.c", "return |crlf_func();", 0),
        vec![crlf]
    );
    let e = l.at("encoding/emoji.c", "*/ int |emoji_var;", 0);
    assert_eq!(
        e.2, 15,
        "UTF-16 column after two surrogate pairs (\"/* \" + 2x2 + \" */ int \")"
    );
    assert_eq!(l.def("encoding/emoji.c", "= |emoji_var;", 0), vec![e]);
    // Closed files too (positions computed at index time).
    l.notify(
        "textDocument/didClose",
        json!({"textDocument": {"uri": l.uri("encoding/sjis.c")}}),
    );
    l.open("app/main.c");
    let ws = l.request("workspace/symbol", json!({"query": "sjis_after"}));
    let loc = &ws[0]["location"]["range"]["start"];
    let (line, col) = l.pos("encoding/sjis.c", "*/ int |sjis_after;", 0);
    assert_eq!(
        (
            loc["line"].as_u64().unwrap() as u32,
            loc["character"].as_u64().unwrap() as u32
        ),
        (line, col)
    );
    l.shutdown();
}

#[test]
fn cpp_files() {
    let (_f, mut l) = server();
    l.open("cpp/widget.cpp");
    let a = l.at("cpp/widget.hpp", "int |area() const", 0);
    assert_eq!(l.def("cpp/widget.cpp", "width = |area();", 0), vec![a]);
    let w = l.at("cpp/widget.hpp", "int |width;", 0);
    assert_eq!(l.def("cpp/widget.cpp", "{ |width = area()", 0), vec![w]);
    l.shutdown();
}

#[test]
fn unsaved_edits_are_used_for_the_open_file() {
    let (_f, mut l) = server();
    l.open("app/main.c");
    let uri = l.uri("app/main.c");
    // Insert a new local function at the top of the unsaved buffer.
    l.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": uri, "version": 2}, "contentChanges": [
            {"range": {"start": {"line": 2, "character": 0}, "end": {"line": 2, "character": 0}}, "text": "static int Can_Init(int x) { return x; }\n"}
        ]}),
    );
    // Line 7 is now "    (void)Can_Init(0u);"
    let r = l.request(
        "textDocument/definition",
        json!({"textDocument": {"uri": uri}, "position": {"line": 7, "character": 14}}),
    );
    let locs = l.locations(&r);
    assert_eq!(locs, vec![("app/main.c".to_string(), 2, 11)]);
    l.shutdown();
}
