//! Hover previews over LSP.
mod common;
use common::*;
use serde_json::json;

fn server(opts: serde_json::Value) -> (Fixture, Lsp) {
    let f = Fixture::new();
    let mut lsp = Lsp::start(&f.root, Some(&f.storage), opts);
    lsp.wait_ready();
    (f, lsp)
}

#[test]
fn hover_previews() {
    let (_f, mut l) = server(json!({}));
    let c = "hover/hover_demo.c";
    l.open(c);
    // Function with its doc comment, plus the location.
    let md = l.hover(c, "HV_CLAMP(|Hv_Checksum(NULL_PTR", 0);
    assert!(
        md.starts_with("```c\n/**\n * Compute the checksum of a buffer.\n * Returns 0 for an empty buffer.\n */\nuint16 Hv_Checksum(const uint8 *buf, uint16 len)\n```\n"),
        "{md}"
    );
    assert!(md.contains("`hover/hover_demo.c:7`"), "{md}");
    // Multi-line macro: the whole #define.
    assert_eq!(
        l.hover_code(c, "return |HV_CLAMP(", 0),
        "/* Clamp a value to [lo, hi]. */\n#define HV_CLAMP(v, lo, hi) \\\n    (((v) < (lo)) ? (lo) : \\\n     (((v) > (hi)) ? (hi) : (v)))"
    );
    // Enum constants: implicit values are computed.
    assert_eq!(l.hover_code(c, "st = |HV_STOP;", 0), "HV_STOP = 5");
    assert_eq!(l.hover_code(c, "st = |HV_IDLE;", 0), "HV_IDLE = 0");
    assert!(l
        .hover(c, "st = |HV_IDLE;", 0)
        .contains("enum Hv_StateType"));
    // Bitfield in a nested register struct.
    let md = l.hover(c, "HV0.CTL.BIT.|DIV = 3u;", 0);
    assert!(md.contains("```c\nuint32 DIV:8;\n```"), "{md}");
    assert!(md.contains("field of st_hv::CTL::BIT"), "{md}");
    // Typedef'd anonymous enum: from `typedef enum` to the name.
    let td = l.hover_code(c, "|Hv_StateType st", 0);
    assert!(td.starts_with("typedef enum\n{\n    HV_IDLE,"), "{td}");
    assert!(td.ends_with("} Hv_StateType;"), "{td}");
    // Local variable: its declaration.
    let md = l.hover(c, "sum = (uint16)(|sum + buf[i]);", 0);
    assert!(md.contains("uint16 sum = 0u;"), "{md}");
    // Nothing on keywords / unknown names.
    assert_eq!(l.hover(c, "|return sum;", 0), "");
    l.shutdown();
}

#[test]
fn hover_more_results_encodings_and_line_endings() {
    let (_f, mut l) = server(json!({}));
    l.open("other/use_config.c");
    let md = l.hover("other/use_config.c", "return |APP_CONFIG_VALUE;", 0);
    assert!(md.contains("#define APP_CONFIG_VALUE"), "{md}");
    assert!(md.contains("+2 more"), "{md}");
    // Shift-JIS comment above: shown with replacement characters.
    l.open("encoding/sjis.c");
    let code = l.hover_code("encoding/sjis.c", "return |sjis_var", 0);
    assert!(code.contains('\u{FFFD}'), "{code}");
    assert!(code.starts_with("/* \u{FFFD}"), "{code:?}");
    assert!(code.contains("\nint sjis_var = 1; /* "), "{code:?}");
    // CRLF file: no stray carriage returns.
    l.open("encoding/crlf.c");
    assert_eq!(
        l.hover_code("encoding/crlf.c", "return |crlf_func()", 0),
        "/* CRLF file */\nint crlf_func(void)"
    );
    // Closed file read from disk (and served again from the cache).
    l.notify(
        "textDocument/didClose",
        json!({"textDocument": {"uri": l.uri("encoding/crlf.c")}}),
    );
    l.open("app/main.c");
    for _ in 0..2 {
        assert_eq!(
            l.hover_code("app/main.c", "(void)|Can_Init(0u)", 0)
                .lines()
                .last()
                .unwrap_or(""),
            "Std_ReturnType Can_Init(uint8 ch)"
        );
    }
    l.shutdown();
}

#[test]
fn hover_can_be_disabled() {
    let f = Fixture::new();
    let mut l = Lsp::start(
        &f.root,
        Some(&f.storage),
        json!({"hover": {"enable": false}}),
    );
    l.wait_ready();
    l.open("hover/hover_demo.c");
    assert_eq!(l.hover("hover/hover_demo.c", "return |HV_CLAMP(", 0), "");
    l.shutdown();
}
