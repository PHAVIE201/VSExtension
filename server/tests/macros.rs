//! End-to-end: code behind macros the parser cannot digest. Self-written
//! files with the shape of vendor headers; names are made up.
mod common;
use common::*;
use serde_json::json;

const API_H: &str = "\
#ifndef UNIT_COMMON_API_H
#define UNIT_COMMON_API_H
#include \"unit_config.h\"

#define UNIT_HEADER    UNIT_CPP_HEADER
#define UNIT_FOOTER    UNIT_CPP_FOOTER

/** Common macro for headers (there is also a footer). */
UNIT_HEADER

/** Common error codes */
typedef enum e_unit_err
{
    UNIT_SUCCESS = 0,                ///< No error
    UNIT_ERR_ASSERTION = 1,
    UNIT_ERR_INVALID_POINTER = 2,
} unit_err_t;

typedef struct st_unit_regs
{
    UNIT_IOM uint32_t CTRL;
    UNIT_IM uint32_t STAT;
} unit_regs_t;

unit_err_t unit_open(unit_regs_t *p_regs);

UNIT_FOOTER
#endif
";

const APP_C: &str = "\
#include \"unit_common_api.h\"

UNIT_PLACE_IN_SECTION(\".noinit\") static uint8_t g_stack[64] UNIT_ALIGNED(8);

unit_err_t unit_open(unit_regs_t *p_regs)
{
    int count = 0;
    UNIT_CHECK(p_regs, count)
    UNIT_CHECK(count)
    if (0 != p_regs->CTRL)
    {
        return UNIT_ERR_ASSERTION;
    }
    g_stack[count] = 0;
    return UNIT_SUCCESS;
}
";

const CONFIG_H: &str = "\
#define UNIT_CPP_HEADER
#define UNIT_CPP_FOOTER
#define UNIT_IOM volatile
#define UNIT_IM volatile const
#define UNIT_ALIGNED(x) __attribute__((aligned(x)))
#define UNIT_PLACE_IN_SECTION(x) __attribute__((section(x)))
#define UNIT_CHECK(...)
";

fn files() -> Fixture {
    Fixture::with(&[
        ("inc/unit_common_api.h", API_H),
        ("inc/unit_config.h", CONFIG_H),
        ("src/app.c", APP_C),
    ])
}

#[test]
fn enum_constants_after_a_bare_macro() {
    // Default settings, and the workaround recommended for v0.2.0.
    for opts in [
        json!({}),
        json!({ "extraKeywords": ["UNIT_HEADER", "UNIT_FOOTER"] }),
    ] {
        let f = files();
        let mut l = f.server(opts);
        l.open("src/app.c");
        for (name, use_) in [
            ("|UNIT_SUCCESS = 0", "return |UNIT_SUCCESS;"),
            ("|UNIT_ERR_ASSERTION = 1", "return |UNIT_ERR_ASSERTION;"),
        ] {
            let want = l.at("inc/unit_common_api.h", name, 0);
            assert_eq!(l.def("src/app.c", use_, 0), vec![want]);
        }
        // The type behind the enum, and a field behind a qualifier macro.
        let want = l.at("inc/unit_common_api.h", "} |unit_err_t;", 0);
        assert_eq!(l.def("src/app.c", "|unit_err_t unit_open", 0), vec![want]);
        let want = l.at("inc/unit_common_api.h", "UNIT_IOM uint32_t |CTRL;", 0);
        assert_eq!(l.def("src/app.c", "p_regs->|CTRL", 0), vec![want]);
        // No junk symbol from the keyword.
        let r = l.request("workspace/symbol", json!({ "query": "typedef" }));
        assert_eq!(r, json!([]), "{r}");
        l.shutdown();
    }
}

#[test]
fn macros_the_parser_never_sees_can_be_navigated() {
    let f = files();
    let mut l = f.server(json!({}));
    l.open("inc/unit_common_api.h");
    l.open("src/app.c");
    for (file, use_, def) in [
        ("inc/unit_common_api.h", "*/\n|UNIT_HEADER", None),
        (
            "inc/unit_common_api.h",
            "|UNIT_IOM uint32_t",
            Some("#define |UNIT_IOM"),
        ),
        (
            "src/app.c",
            "|UNIT_PLACE_IN_SECTION(\"",
            Some("#define |UNIT_PLACE_IN_SECTION"),
        ),
        (
            "src/app.c",
            "|UNIT_ALIGNED(8)",
            Some("#define |UNIT_ALIGNED"),
        ),
        (
            "src/app.c",
            "|UNIT_CHECK(count)",
            Some("#define |UNIT_CHECK"),
        ),
    ] {
        let want = match def {
            Some(d) => l.at("inc/unit_config.h", d, 0),
            None => l.at("inc/unit_common_api.h", "#define |UNIT_HEADER", 0),
        };
        assert_eq!(l.def(file, use_, 0), vec![want], "{use_}");
        assert!(l.hover(file, use_, 0).contains("#define UNIT_"), "{use_}");
        let r = l.at_request("textDocument/references", file, use_, 0);
        assert!(r.as_array().is_some_and(|a| a.len() >= 2), "{use_}: {r}");
    }
    // Arguments of a call whose `;` is missing: still the local variable.
    let want = l.at("src/app.c", "int |count = 0;", 0);
    for use_ in [
        "UNIT_CHECK(p_regs, |count)",
        "UNIT_CHECK(|count)",
        "g_stack[|count]",
    ] {
        assert_eq!(l.def("src/app.c", use_, 0), vec![want.clone()], "{use_}");
    }
    let r = l.at_request(
        "textDocument/references",
        "src/app.c",
        "UNIT_CHECK(|count)",
        0,
    );
    assert_eq!(r.as_array().map(Vec::len), Some(4), "{r}");
    l.shutdown();
}
