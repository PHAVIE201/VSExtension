//! Macro-heavy C that no parser can read as written: bare macros at file
//! scope, attribute and qualifier macros, `#if` in odd places. Every snippet
//! is self-written; names are made up.

use std::sync::atomic::AtomicBool;

use c_nav_lite::extract::{extract_with, lang_for_path, ExtractOptions, Extracted, Lang, Parsers};
use c_nav_lite::lexer::KeywordSet;
use c_nav_lite::symbols::SymKind;
use c_nav_lite::text::lossy;

/// The symbols of `text` from the short form the index is made of and from
/// the whole text, as for an open document.
fn both(text: &[u8], lang: Lang, opts: &ExtractOptions) -> [Extracted; 2] {
    [false, true].map(|whole| {
        let never = AtomicBool::new(false);
        let mut buf = text.to_vec();
        extract_with(
            &mut buf,
            lang,
            &mut Parsers::new(),
            opts,
            &never,
            false,
            whole,
        )
    })
}

fn places(e: &Extracted) -> Vec<String> {
    let s = &e.symbols;
    let mut all: Vec<String> = s
        .syms
        .iter()
        .map(|x| {
            let of = [
                s.name(x),
                s.strings.resolve(x.container),
                s.strings.resolve(x.ty),
            ]
            .map(lossy);
            let range = (x.start, x.full_start, x.full_end);
            format!(
                "{of:?} {:?} {} {}:{} {range:?}",
                x.kind, x.def, x.line, x.col
            )
        })
        .collect();
    all.sort();
    all
}

#[derive(Debug, Clone, PartialEq)]
struct S {
    name: String,
    kind: SymKind,
    def: bool,
    container: String,
    ty: String,
}

struct Syms(Vec<S>);

impl Syms {
    fn with(src: &str, lang: Lang, extra: &[&str]) -> Syms {
        let v = Syms::small(src, lang, extra);
        // Files of more than 2 MB are parsed in parts, without directives.
        let big = format!("{src}{}", " ".repeat(2 << 20));
        assert_eq!(v.0, Syms::small(&big, lang, extra).0, "big: {src}");
        v
    }

    fn small(src: &str, lang: Lang, extra: &[&str]) -> Syms {
        let extra: Vec<String> = extra.iter().map(|s| s.to_string()).collect();
        let opts = ExtractOptions {
            keywords: KeywordSet::new(&extra, true),
            ..ExtractOptions::default()
        };
        let [e, whole] = both(src.as_bytes(), lang, &opts);
        assert_eq!(places(&e), places(&whole), "{src}");
        let s = &e.symbols;
        // Positions must point at the name in the original text.
        for x in &s.syms {
            let name = s.name(x);
            let at = x.start as usize;
            assert_eq!(&src.as_bytes()[at..at + name.len()], name);
        }
        Syms(
            s.syms
                .iter()
                .map(|x| S {
                    name: lossy(s.name(x)),
                    kind: x.kind,
                    def: x.def,
                    container: lossy(s.strings.resolve(x.container)),
                    ty: lossy(s.strings.resolve(x.ty)),
                })
                .collect(),
        )
    }

    fn c(src: &str) -> Syms {
        Syms::with(src, Lang::C, &[])
    }

    fn cpp(src: &str) -> Syms {
        Syms::with(src, Lang::Cpp, &[])
    }

    fn has(&self, name: &str, kind: SymKind, def: bool) -> bool {
        self.0
            .iter()
            .any(|x| x.name == name && x.kind == kind && x.def == def)
    }

    #[track_caller]
    fn expect(&self, name: &str, kind: SymKind, def: bool) -> &S {
        self.0
            .iter()
            .find(|x| x.name == name && x.kind == kind && x.def == def)
            .unwrap_or_else(|| panic!("{name} {kind:?} def={def} not in {:#?}", self.0))
    }

    #[track_caller]
    fn none(&self, name: &str) {
        let hit: Vec<&S> = self.0.iter().filter(|x| x.name == name).collect();
        assert!(hit.is_empty(), "junk symbol {name}: {hit:?}");
    }

    /// `(name, kind)` of everything but macros, calls and namespaces.
    fn list(&self) -> Vec<(&str, SymKind)> {
        self.0
            .iter()
            .filter(|x| {
                !matches!(
                    x.kind,
                    SymKind::Macro | SymKind::MacroFn | SymKind::Call | SymKind::Namespace
                )
            })
            .map(|x| (x.name.as_str(), x.kind))
            .collect()
    }
}

use SymKind::*;

// ---------------------------------------------------------------------------
// Bare macros at file scope
// ---------------------------------------------------------------------------

type Expected = &'static [(&'static str, SymKind, bool)];

const DECLS: &[(&str, &str, Expected)] = &[
    (
        "typedef enum",
        "/** Error codes */\ntypedef enum e_unit_err\n{\n    UNIT_OK = 0, ///< fine\n    UNIT_ERR_BUSY = 1,\n} unit_err_t;\n",
        &[
            ("e_unit_err", Enum, true),
            ("UNIT_OK", EnumConst, true),
            ("UNIT_ERR_BUSY", EnumConst, true),
            ("unit_err_t", Typedef, true),
        ],
    ),
    (
        "enum",
        "enum e_mode { MODE_A, MODE_B };\n",
        &[("e_mode", Enum, true), ("MODE_B", EnumConst, true)],
    ),
    (
        "anonymous enum",
        "enum { ANON_A, ANON_B };\n",
        &[("ANON_A", EnumConst, true), ("ANON_B", EnumConst, true)],
    ),
    (
        "struct",
        "struct st_box { int width; int height; };\n",
        &[("st_box", Struct, true), ("width", Field, true)],
    ),
    (
        "typedef struct",
        "typedef struct { int depth; } box_t;\n",
        &[("depth", Field, true), ("box_t", Typedef, true)],
    ),
    (
        "union",
        "union u_word { int whole; char part[4]; };\n",
        &[("u_word", Union, true), ("part", Field, true)],
    ),
    (
        "typedef",
        "typedef unsigned int word_t;\n",
        &[("word_t", Typedef, true)],
    ),
    (
        "typedef of a typedef",
        "typedef other_t mine_t;\n",
        &[("mine_t", Typedef, true)],
    ),
    (
        "function pointer typedef",
        "typedef void (*cb_t)(void * p_arg);\n",
        &[("cb_t", Typedef, true)],
    ),
    (
        "function",
        "int do_it(int a) { return a; }\n",
        &[("do_it", Function, true)],
    ),
    (
        "function with a typedef'd return type",
        "unit_t do_it(int a) { return a; }\n",
        &[("do_it", Function, true)],
    ),
    (
        "pointer function",
        "unit_t * do_it(int a) { return 0; }\n",
        &[("do_it", Function, true)],
    ),
    (
        "static inline function",
        "static inline unit_t do_it(void) { return 0; }\n",
        &[("do_it", Function, true)],
    ),
    (
        "prototype",
        "void do_it(int a);\n",
        &[("do_it", Function, false)],
    ),
    (
        "prototype with a typedef'd return type",
        "unit_t do_it(unit_t const * const p_a);\n",
        &[("do_it", Function, false)],
    ),
    (
        "extern variable",
        "extern const unit_t g_unit;\n",
        &[("g_unit", Variable, false)],
    ),
    (
        "variable",
        "unit_t g_unit = { 0 };\n",
        &[("g_unit", Variable, true)],
    ),
    (
        "array",
        "const unsigned char g_tab[4] = { 1, 2, 3, 4 };\n",
        &[("g_tab", Variable, true)],
    ),
    (
        "const first",
        "const unit_t g_unit = 0;\n",
        &[("g_unit", Variable, true)],
    ),
];

#[test]
fn bare_macro_before_any_declaration() {
    for prefix in [
        "UNIT_HEADER\n",
        "UNIT_HEADER\n\n",
        "UNIT_HEADER /* why */\n",
        "UNIT_HEADER // why\n",
        "UNIT_HEADER\r\n",
        "    UNIT_HEADER\n",
        "UNIT_HEADER\nUNIT_SECOND\n",
        "UNIT_BEGIN(4)\n",
        "UNIT_BEGIN()\n",
        "UNIT_BEGIN(\".text\", x)\n",
        "UNIT_BEGIN (4)\n",
        "UNIT_BEGIN(4) UNIT_HEADER\n",
        "UNIT_HEADER\n#include \"other.h\"\n",
        "UNIT_HEADER\n#define LATER 1\n",
        "int before;\nUNIT_HEADER\n",
        "void before(void) { }\nUNIT_HEADER\n",
        "struct before { int b; };\nUNIT_HEADER\n",
        "begin_decls\n",
    ] {
        for (what, decl, wanted) in DECLS {
            let src = format!("{prefix}{decl}int after;\n");
            // (Too many for the check with 2 MB each; see the next test.)
            let v = Syms::small(&src, Lang::C, &[]);
            for (name, kind, def) in *wanted {
                assert!(
                    v.has(name, *kind, *def),
                    "{what} after {prefix:?}: {name} {kind:?} missing in {:#?}",
                    v.0
                );
            }
            v.expect("after", Variable, true);
            for junk in [
                "typedef",
                "enum",
                "struct",
                "union",
                "const",
                "static",
                "extern",
                "inline",
                "UNIT_HEADER",
                "UNIT_SECOND",
                "UNIT_BEGIN",
                "begin_decls",
            ] {
                v.none(junk);
            }
        }
    }
}

#[test]
fn bare_macros_do_not_change_what_is_found() {
    // The same declarations with and without macros give the same symbols.
    let plain: String = DECLS.iter().map(|d| d.1).collect();
    let mut noisy = String::from("UNIT_HEADER\n");
    for (i, d) in DECLS.iter().enumerate() {
        noisy.push_str(d.1);
        noisy.push_str(if i % 2 == 0 {
            "UNIT_SEP\n"
        } else {
            "UNIT_SEP(1)\n"
        });
    }
    noisy.push_str("UNIT_FOOTER\n");
    let (a, b) = (Syms::c(&plain), Syms::c(&noisy));
    assert_eq!(a.list(), b.list());
    let hdr = format!("#ifndef H_\n#define H_\n#ifdef __cplusplus\nextern \"C\" {{\n#endif\n{noisy}#ifdef __cplusplus\n}}\n#endif\n#endif\n");
    assert_eq!(a.list(), Syms::c(&hdr).list());
    assert_eq!(a.list(), Syms::c(&hdr.replace('\n', "\r\n")).list());
}

#[test]
fn still_fine_with_the_v0_2_0_workaround() {
    let src = "#define UNIT_HEADER  UNIT_CPP\n#define UNIT_FOOTER\nUNIT_HEADER\n\n/** Codes */\ntypedef enum e_err { ERR_A = 0, ERR_B } err_t;\ntypedef struct st_api\n{\n    err_t (* open)(int ch);\n    err_t (* close)(int ch);\n} api_t;\nUNIT_FOOTER\n";
    for extra in [&[][..], &["UNIT_HEADER", "UNIT_FOOTER"][..]] {
        let v = Syms::with(src, Lang::C, extra);
        v.expect("ERR_A", EnumConst, true);
        v.expect("err_t", Typedef, true);
        v.expect("st_api", Struct, true);
        v.expect("open", Field, true);
        v.expect("close", Field, true);
        v.expect("api_t", Typedef, true);
        v.none("typedef");
        v.expect("UNIT_HEADER", Macro, true);
    }
}

#[test]
fn trailing_bare_macro() {
    for tail in [
        "UNIT_FOOTER",
        "UNIT_FOOTER\n",
        "UNIT_END(x)\n",
        "UNIT_FOOTER\n#endif\n",
    ] {
        let v = Syms::c(&format!("int first;\nvoid f(void) {{ }}\n{tail}"));
        assert_eq!(
            v.list(),
            vec![("first", Variable), ("f", Function)],
            "{tail:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Valid code that must not be touched
// ---------------------------------------------------------------------------

#[test]
fn gnu_style_return_types() {
    let v = Syms::c(
        "unit_t\nfirst (int a)\n{\n  return a;\n}\n\nUNIT_T\nsecond (void)\n{\n}\n\nstatic unit_t *\nthird (void)\n{\n  return 0;\n}\nunsigned\nfourth (void);\nunit_t\nfifth (void);\nstruct box\nsixth (void)\n{\n}\n",
    );
    for f in ["first", "second", "third", "sixth"] {
        v.expect(f, Function, true);
    }
    v.expect("fourth", Function, false);
    v.expect("fifth", Function, false);
    assert_eq!(v.expect("first", Function, true).ty, "unit_t");
    assert_eq!(v.expect("second", Function, true).ty, "UNIT_T");
    assert_eq!(v.expect("third", Function, true).ty, "unit_t");
    assert_eq!(v.expect("fifth", Function, false).ty, "unit_t");
    assert_eq!(v.expect("sixth", Function, true).ty, "box");
}

#[test]
fn knr_functions() {
    let v = Syms::c(
        "int add(a, b)\nint a;\nint b;\n{\n  return a + b;\n}\nunit_t\nsub(a, b)\n     unit_t a;\n     register struct box *b; /* why */\n{\n  return a;\n}\nint after;\n",
    );
    v.expect("add", Function, true);
    v.expect("sub", Function, true);
    v.expect("after", Variable, true);
}

#[test]
fn definition_macros_keep_working() {
    let src = "TEST_GROUP(Drv);\nTEST(Drv, Starts)\n{\n  go(1);\n}\nISR(TIMER_vect)\n{\n  tick();\n}\nUNIT_HEADER\nTEST(Drv, Stops)\n{\n  stop();\n}\nint after;\n";
    let v = Syms::c(src);
    v.expect("Drv", MacroDecl, true);
    v.expect("Starts", MacroDecl, true);
    v.expect("Stops", MacroDecl, true);
    v.expect("TIMER_vect", MacroDecl, true);
    v.expect("go", Call, false);
    v.expect("stop", Call, false);
    v.expect("after", Variable, true);
    v.none("TEST");
    v.none("ISR");
}

#[test]
fn multi_line_declarations() {
    let v = Syms::c(
        "static const\nunit_t\ng_table\n[4]\n= { 1, 2 };\nextern\nunit_t\ng_ext;\nunit_t\ng_plain;\nvoid\nlong_one(int a,\n         unit_t b,\n         void (*cb)(int));\nunsigned long\nint\nodd;\nunit_t g_a,\n       g_b = 3,\n       * gp_c;\n",
    );
    v.expect("g_table", Variable, true);
    v.expect("g_ext", Variable, false);
    v.expect("g_plain", Variable, true);
    v.expect("long_one", Function, false);
    v.expect("odd", Variable, true);
    for n in ["g_a", "g_b", "gp_c"] {
        assert_eq!(v.expect(n, Variable, true).ty, "unit_t");
    }
}

#[test]
fn macro_that_yields_the_type() {
    let v = Syms::c("RETURNS(unit_t) make(int a)\n{\n  return 0;\n}\nARRAY_OF(int) g_list;\nRETURNS(unit_t) proto(int a);\n");
    v.expect("make", Function, true);
    v.expect("g_list", Variable, true);
    v.expect("proto", Function, false);
}

// ---------------------------------------------------------------------------
// Attribute and qualifier macros
// ---------------------------------------------------------------------------

#[test]
fn qualifier_macros_before_a_type() {
    let v = Syms::c(
        "typedef struct {\n  __RW uint32_t CTRL;\n  __RW uint32_t MODE : 3;\n  uint32_t : 5;\n  __RW uint32_t : 5;\n  __RO unit_t STAT[4];\n  REG_RW unsigned char DATA;\n  __RW union { __RW uint16_t WORD; __RW struct { __RW uint16_t LOW : 1; } WORD_b; };\n} unit_regs_t;\n__RW uint32_t g_reg;\nMY_API unit_t get(void);\nMY_API void set(int a) { }\nvoid MY_CALL set2(int a) { }\nstatic MY_INLINE unit_t * ptr(void) { return 0; }\n",
    );
    for f in ["CTRL", "MODE", "STAT", "DATA", "WORD", "WORD_b"] {
        assert_eq!(v.expect(f, Field, true).container, "unit_regs_t", "{f}");
    }
    assert_eq!(
        v.expect("LOW", Field, true).container,
        "unit_regs_t::WORD_b"
    );
    assert_eq!(v.expect("STAT", Field, true).ty, "unit_t");
    v.expect("g_reg", Variable, true);
    assert_eq!(v.expect("get", Function, false).ty, "unit_t");
    v.expect("set", Function, true);
    v.expect("set2", Function, true);
    assert_eq!(v.expect("ptr", Function, true).ty, "unit_t");
    for junk in [
        "uint32_t", "uint16_t", "unsigned", "char", "MY_API", "MY_CALL", "__RW",
    ] {
        v.none(junk);
    }
}

#[test]
fn attribute_macros_in_aggregates() {
    let v = Syms::c(
        "typedef struct UNIT_PACKED st_tag { int a; } tag_t;\ntypedef enum UNIT_PACKED e_tag { E_ONE } etag_t;\ntypedef struct UNIT_ALIGN(4) st_al { int b; } al_t;\ntypedef struct UNIT_PACKED { int c; } anon_t;\ntypedef struct st_x { int d UNIT_ALIGN(8); int e UNIT_PACKED; unit_t f[2] UNIT_ALIGN(4); } UNIT_PACKED x_t;\ntypedef struct st_y { int g; } y_t UNIT_PACKED;\ntypedef UNIT_PACKED struct st_z { int h; } z_t;\nstruct st_w { int i; } UNIT_ATTR(packed) g_w;\nint after;\n",
    );
    for (n, k) in [
        ("st_tag", Struct),
        ("e_tag", Enum),
        ("st_al", Struct),
        ("st_x", Struct),
        ("st_y", Struct),
        ("st_z", Struct),
        ("st_w", Struct),
        ("tag_t", Typedef),
        ("etag_t", Typedef),
        ("al_t", Typedef),
        ("anon_t", Typedef),
        ("x_t", Typedef),
        ("y_t", Typedef),
        ("z_t", Typedef),
        ("E_ONE", EnumConst),
        ("g_w", Variable),
        ("after", Variable),
    ] {
        v.expect(n, k, true);
    }
    for (f, c) in [
        ("a", "st_tag"),
        ("b", "st_al"),
        ("c", "anon_t"),
        ("d", "st_x"),
        ("e", "st_x"),
        ("f", "st_x"),
        ("g", "st_y"),
        ("h", "st_z"),
        ("i", "st_w"),
    ] {
        assert_eq!(v.expect(f, Field, true).container, c, "{f}");
    }
    for junk in ["UNIT_PACKED", "UNIT_ALIGN", "UNIT_ATTR"] {
        v.none(junk);
    }
}

#[test]
fn macros_that_wrap_members() {
    let v = Syms::c(
        "typedef struct ctx\n{\n  int MY_PRIVATE(state);\n  unit_t MY_PRIVATE(buf)[16];\n  unit_t * MY_PRIVATE(p_next);\n  PACK_FIELD(u8_t len);\n  int last;\n} ctx_t;\n",
    );
    for f in ["state", "buf", "p_next", "len", "last"] {
        assert_eq!(v.expect(f, Field, true).container, "ctx", "{f}");
    }
    v.none("MY_PRIVATE");
    v.none("PACK_FIELD");
}

#[test]
fn directives_after_line_comments() {
    let v = Syms::c(
        "typedef struct st_a\n{\n  int size; ///< size\n#ifdef LOCKS\n  sem_t lock; // continued \\\n#endif\n  mux_t mux;\n#endif\n} a_t;\ntypedef enum {\n#if BIG\n  ONE = 1, // one\n  TWO = 2  // two\n#else // small\n  ONE = 3,\n  TWO = 4\n#endif\n} num_t;\nint after;\n",
    );
    v.expect("st_a", Struct, true);
    for f in ["size", "lock", "mux"] {
        assert_eq!(v.expect(f, Field, true).container, "st_a", "{f}");
    }
    assert_eq!(v.expect("a_t", Typedef, true).ty, "st_a");
    let n = |s: &str| {
        v.0.iter()
            .filter(|x| x.name == s && x.kind == EnumConst)
            .count()
    };
    assert_eq!((n("ONE"), n("TWO")), (2, 2));
    v.expect("num_t", Typedef, true);
    v.expect("after", Variable, true);
}

#[test]
fn macros_that_stand_for_struct_or_union() {
    let v = Syms::c(
        "UNIT_HEADER\ntypedef __PACKED_STRUCT st_p { int a; } p_t;\nUNIT_SEP\n__PACKED_UNION u_p { int b; char c; };\ntypedef struct { __PACKED_STRUCT { int d; } inner; int e; } outer_t;\nint after;\n",
    );
    v.expect("st_p", Struct, true);
    v.expect("p_t", Typedef, true);
    v.expect("u_p", Union, true);
    assert_eq!(v.expect("d", Field, true).container, "outer_t::inner");
    assert_eq!(v.expect("e", Field, true).container, "outer_t");
    v.expect("after", Variable, true);
    v.none("__PACKED_STRUCT");
}

#[test]
fn trailing_attribute_macros() {
    let v = Syms::c(
        "void Default_Isr(void) UNIT_WEAK;\nstatic unit_t swap(int a,\n                   int b) PLACE_IN_RAM;\nvoid boot(void) PLACE_AT(\".boot\");\nuint8_t g_stack[64] UNIT_ALIGN(8);\nKEEP_ME uint8_t g_heap[64] UNIT_ALIGN(8) = { 0 };\nKEEP_ME const fn_t g_vec[2] PLACE_AT(\n    \".vec\") =\n{\n  0, 0\n};\nstatic uint32_t g_x PLACE_AT(\".noinit\");\nKEEP_ME const fn_t __VECTORS[2] PLACE_AT(\".v\") = { 0 };\nstatic KEEP_ME const ver_t g_ver PLACE_AT (\".ver\") = { .a = 1 };\nvoid naked(void) UNIT_NAKED\n{\n}\nint after;\n",
    );
    for f in ["Default_Isr", "swap", "boot"] {
        v.expect(f, Function, false);
    }
    v.expect("naked", Function, true);
    for g in [
        "g_stack",
        "g_heap",
        "g_vec",
        "__VECTORS",
        "g_x",
        "g_ver",
        "after",
    ] {
        v.expect(g, Variable, true);
    }
    assert_eq!(v.expect("g_vec", Variable, true).ty, "fn_t");
    assert_eq!(v.expect("g_ver", Variable, true).ty, "ver_t");
    for junk in [
        "PLACE_AT",
        "UNIT_ALIGN",
        "KEEP_ME",
        "UNIT_WEAK",
        "PLACE_IN_RAM",
        "UNIT_NAKED",
    ] {
        v.none(junk);
    }
}

#[test]
fn attribute_macros_in_enums() {
    let v = Syms::c("enum e {\n  ONE OLD_NAME = 1,\n  TWO OLD_MSG(\"x\"),\n  EXTRA_LIST\n  THREE,\n  FOUR\n};\n");
    let consts: Vec<&str> =
        v.0.iter()
            .filter(|x| x.kind == EnumConst)
            .map(|x| x.name.as_str())
            .collect();
    assert_eq!(consts, vec!["ONE", "TWO", "THREE", "FOUR"]);
}

// ---------------------------------------------------------------------------
// Conditionals in the middle of things
// ---------------------------------------------------------------------------

#[test]
fn alternative_function_headers() {
    let v = Syms::c(
        "static void\n#if NAMED\nlater(int a, const char * p_name)\n#else\nlater(int a)\n#endif\n{\n  go(a);\n}\n#if defined(X)\nvoid * grow (int n)\n#else\nptr_t _grow (int n)\n#endif\n{\n  return use(n);\n}\nint after;\n",
    );
    v.expect("later", Function, true);
    v.expect("grow", Function, true);
    v.expect("_grow", Function, true);
    v.expect("go", Call, false);
    v.expect("use", Call, false);
    v.expect("after", Variable, true);
}

#[test]
fn unbalanced_braces_in_branches() {
    let v = Syms::c(
        "void f(int a)\n{\n#if FAST\n  if (a > 1)\n  {\n#else\n  if (a > 2)\n  {\n#endif\n    go(a);\n  }\n}\nvoid g(void)\n{\n#if LOCK\n  if (take())\n  {\n#endif\n    run();\n#if LOCK\n  }\n#endif\n}\nvoid h(int a)\n{\n  if (a)\n#if X\n    one();\n#else\n    two();\n#endif\n  if (a) { }\n#if X\n  else if (b) { }\n#endif\n}\nint after;\n",
    );
    for f in ["f", "g", "h"] {
        v.expect(f, Function, true);
    }
    v.expect("go", Call, false);
    v.expect("run", Call, false);
    v.expect("one", Call, false);
    v.expect("after", Variable, true);
    let fns = v.0.iter().filter(|x| x.kind == Function).count();
    assert_eq!(fns, 3, "{:#?}", v.0);
}

#[test]
fn conditionals_inside_expressions() {
    let v = Syms::c(
        "void f(void)\n{\n  __asm volatile (\n    \"nop\\n\"\n#if A\n    \"one\\n\"\n#else\n    \"two\\n\"\n#endif\n    : : );\n  call(1,\n#if A\n       2\n#else\n       3\n#endif\n  );\n}\nconst cfg_t g_cfg = {\n  .a = 1,\n#if A\n  .b = 2,\n#else\n  .b = 3,\n#endif\n#pragma pack(1)\n  .c = 4\n};\nint after;\n",
    );
    v.expect("f", Function, true);
    v.expect("call", Call, false);
    v.expect("g_cfg", Variable, true);
    v.expect("after", Variable, true);
}

#[test]
fn macros_defined_in_odd_places_are_kept() {
    let v = Syms::c(
        "const int g_tab[] = {\n#define FIRST 0\n  1,\n#if A\n#define SECOND 1\n  2,\n#endif\n};\nint f(int a,\n#if A\n#define THIRD 2\n int b)\n#else\n#define FOURTH(x) 3\n int c)\n#endif\n{\n}\nenum e {\n#define FIFTH ONE\n  ONE\n};\n",
    );
    for m in ["FIRST", "SECOND", "THIRD", "FIFTH"] {
        v.expect(m, Macro, true);
    }
    v.expect("FOURTH", MacroFn, true);
    v.expect("f", Function, true);
    v.expect("ONE", EnumConst, true);
}

#[test]
fn bare_macros_inside_functions() {
    let v = Syms::c(
        "void tx_isr(void)\n{\n  /* Save */\n  CONTEXT_SAVE\n  /* Clear */\n  clear_irq(3);\n  CONTEXT_SAVE\n\n  irq_t irq = get();\n\n  CONTEXT_RESTORE\n}\nvoid rx_isr(void)\n{\n  CONTEXT_SAVE\n  if (x) { go(); }\n  CONTEXT_RESTORE\n}\n",
    );
    v.expect("tx_isr", Function, true);
    v.expect("rx_isr", Function, true);
    for c in ["clear_irq", "get", "go"] {
        v.expect(c, Call, false);
    }
    v.none("CONTEXT_SAVE");
}

#[test]
fn statement_macros_without_semicolon() {
    let v = Syms::c(
        "void f(int a)\n{\n#if CHECKS\n  ASSERT_OK(a)\n#endif /* CHECKS */\n\n  lock_all();\n  CHECK(one(a))\n\n  if (a)\n  {\n    CHECK(two(a)) /* why */\n    CHECK(three(a))\n    OTHER(\"text\")\n  }\n  CHECK(four(a))\n  a = 1;\n  FOR_EACH(a, b)\n  {\n    five(a);\n  }\n#if X\n  CHECK(six(a))\n#else\n  CHECK(seven(a))\n#endif\n  eight();\n  LAST(nine(ab))\n}\nint after;\n",
    );
    let calls: Vec<&str> =
        v.0.iter()
            .filter(|x| x.kind == Call && x.name != "CHECK")
            .map(|x| x.name.as_str())
            .collect();
    assert_eq!(
        calls,
        [
            "ASSERT_OK",
            "lock_all",
            "one",
            "two",
            "three",
            "OTHER",
            "four",
            "FOR_EACH",
            "five",
            "six",
            "seven",
            "eight",
            "LAST",
            "nine"
        ]
    );
    v.expect("f", Function, true);
    v.expect("after", Variable, true);
    let fns = v.0.iter().filter(|x| x.kind == Function).count();
    assert_eq!(fns, 1);
}

#[test]
fn alternatives_in_initializers() {
    let v = Syms::c(
        "const unit_t g_tab[2][2] =\n{\n#if A\n  {\n #if B\n    {(u32) 0, 1},\n    {(u32) 1, 1}  /* B */\n #else\n    {(u32) 0, 2},\n    {(u32) 1, 2},\n #endif\n  }\n#endif\n};\nint after;\n",
    );
    assert_eq!(v.list(), vec![("g_tab", Variable), ("after", Variable)]);
}

#[test]
fn cpp_is_left_alone() {
    if !cfg!(feature = "cpp") {
        return;
    }
    let v = Syms::cpp(
        "UNIT_HEADER\nnamespace n {\nUNIT_BEGIN(1)\nclass UNIT_API Foo : public Base<int>\n{\npublic:\n  Foo();\n  explicit Foo(int a) : m_a(a) { }\n  ~Foo();\n  virtual void run() const override;\n  template <typename T> T get(T t) { return t; }\n  std::vector<int> list() const;\nprivate:\n  int m_a = 0;\n  std::string m_s;\n};\nenum class Color : unsigned char { Red, Green };\ntemplate <class T> struct Box { T v; };\nFoo::Foo() : m_a(1) { }\nbool operator==(const Foo & a, const Foo & b) { return true; }\nstd::string name(const Foo & f) { return \"\"; }\n}\nTEST(Suite, Case)\n{\n  EXPECT_EQ(1, 2);\n}\n",
    );
    v.expect("Foo", Class, true);
    v.expect("run", Function, false);
    v.expect("get", Function, true);
    v.expect("list", Function, false);
    v.expect("m_a", Field, true);
    v.expect("m_s", Field, true);
    v.expect("Color", Enum, true);
    v.expect("Green", EnumConst, true);
    v.expect("Box", Struct, true);
    v.expect("name", Function, true);
    v.expect("Case", MacroDecl, true);
    v.none("UNIT_API");
    v.none("namespace");
}

#[test]
fn prototype_macros_and_parenthesized_names() {
    let s = Syms::c(
        "extern int unit_open OF((const char *path, int mode));\n\
         typedef int (UNIT_CALL *open_cb) OF((void *ctx, int mode));\n\
         typedef state_t (UNIT_CALL *close_cb) OF((handle_t h, const char* path));\n\
         state_t (UNIT_CALL *g_close)(handle_t h);\n\
         long UNIT_NAME(count_zeros) (word_type);\n\
         UNIT_API int (unit_error) (state_t *s);\n\
         int (*handler)(int);\n\
         int (*table[3])(int);\n\
         int *(get_table)(void);\n\
         int (*(pick)(int a))(char);\n\
         int (*slots)[3];\n\
         int (unit_abs)(int v) { return v; }\n",
    );
    for f in [
        "unit_open",
        "count_zeros",
        "unit_error",
        "get_table",
        "pick",
        "unit_abs",
    ] {
        s.expect(f, Function, f == "unit_abs");
    }
    s.expect("open_cb", Typedef, true);
    s.expect("close_cb", Typedef, true);
    for v in ["handler", "table", "slots", "g_close"] {
        s.expect(v, Variable, true);
    }
    for junk in ["OF", "path", "mode", "word_type", "UNIT_NAME", "UNIT_CALL"] {
        s.none(junk);
    }
}

/// Without knowing the types, these can also be read as a multiplication or
/// as a call.
#[test]
fn parenthesized_names_are_functions() {
    let s = Syms::c(
        "API void (a_close) (unit_t *u);\nunit_t *(a_make)(unit_t *u);\nAPI unit_t *(a_open) (unit_t *u);\nAPI fn_t (a_hook) (unit_t *u, fn_t f);\nAPI A_INT (a_int) (unit_t *u);\nstatic int (a_max)(int a, int b) { return a_make(0) ? a : b; }\nfn_t (a_def)(void)\n{\n}\nint (*a_ptr)(int a);\nint (a_plain);\n",
    );
    let mut got: Vec<_> =
        s.0.iter()
            .filter(|x| x.kind != SymKind::Call)
            .map(|x| (x.name.as_str(), x.kind, x.def))
            .collect();
    got.sort_by_key(|x| x.0);
    use SymKind::*;
    assert_eq!(
        got,
        [
            ("a_close", Function, false),
            ("a_def", Function, true),
            ("a_hook", Function, false),
            ("a_int", Function, false),
            ("a_make", Function, false),
            ("a_max", Function, true),
            ("a_open", Function, false),
            ("a_plain", Variable, true),
            ("a_ptr", Variable, true),
        ]
    );
}

#[test]
fn cpp_headers_named_h() {
    let src = "#pragma once\n#include <string>\nclass Shell : public Base {\npublic:\n  explicit Shell(int n);\n  virtual ~Shell();\n  virtual void run(const std::string &a) override;\n  int count() const { return count_; }\nprivate:\n  int count_;\n};\n";
    let s = Syms::with(src, Lang::Header, &[]);
    for (name, kind) in [
        ("Shell", SymKind::Class),
        ("run", SymKind::Function),
        ("count", SymKind::Function),
        ("count_", SymKind::Field),
    ] {
        assert!(
            s.0.iter().any(|x| x.name == name && x.kind == kind),
            "{name}: {:?}",
            s.0
        );
    }
    assert!(!s
        .0
        .iter()
        .any(|x| x.name == "public" || x.name == "virtual"));
}

#[test]
fn attribute_macros_with_lists_after_a_prototype() {
    let s = Syms::c(
        "bool unit_copy(char const *src, char const *dst)\n  UNIT_NONNULL ((1, 2));\n\
         int unit_two(const char *a) UNIT_NONNULL ((1)) UNIT_PURE;\n\
         int unit_three (FILE *fp, int n)\n  UNIT_NONNULL ((1));\n\
         int unit_four (FILE *fp) UNIT_NONNULL ((1));\n\
         extern void unit_five (FILE *fp, ...)\n  UNIT_FORMAT ((__printf__, 2, 3)) UNIT_NONNULL ((1, 2));\n\
         typedef struct { int a; } UNIT_BLOCK_ATTRIBUTES;\n",
    );
    s.expect("unit_copy", Function, false);
    for f in ["unit_two", "unit_three", "unit_four", "unit_five"] {
        s.expect(f, Function, false);
    }
    s.expect("UNIT_BLOCK_ATTRIBUTES", Typedef, true);
    s.none("UNIT_NONNULL");
}

#[test]
fn every_header_of_a_shared_body_is_found() {
    for cpp in [false, true] {
        let src = "int before(void) { return 0; }\n\
                   #ifdef A\nUNIT_API int main_a(int argc, char **argv) {\n\
                   #else\nUNIT_API int main_b(int argc, char **argv) {\n#endif\n\
                   \x20 run();\n  return 0;\n}\nint after(void) { return 1; }\n";
        let s = if cpp { Syms::cpp(src) } else { Syms::c(src) };
        for f in ["before", "main_a", "main_b", "after"] {
            s.expect(f, Function, true);
        }
    }
}

#[test]
fn labels_before_directives() {
    let s = Syms::c(
        "int before(void)\n{\n#if RESTART\n    if (state() == 1) { goto next; }\nnext:\n#endif\n\
         \x20   first();\n#ifdef B\n    second();\nlast: /* x */\n#endif\n    third();\n    return 0;\n}\n\
         int after(void) { return fourth(); }\n",
    );
    for f in ["before", "after"] {
        s.expect(f, Function, true);
    }
    for (call, by) in [
        ("state", "before"),
        ("first", "before"),
        ("second", "before"),
        ("third", "before"),
        ("fourth", "after"),
    ] {
        assert_eq!(s.expect(call, Call, false).container, by);
    }
}

#[test]
fn assembler_functions() {
    let s = Syms::c(
        "#pragma inline_asm yield_isr, (wait(size=4))\n\
         static void yield_isr(void)\n{\n    MOV.L #_current, R15 ; it's a comment\n    \
         BSR.A _switch\n    MVTIPL #15\n    ; f(x) = 1\n    }\n\
         static void wait(void) { NOP\n }\n\
         void start(void) { yield_isr(); }\n\
         __ASM uint32_t get_sp(void)\n{\n    MRS r0, msp\n    BX lr\n}\n\
         uint32_t rev(uint32_t v)\n{\n    register uint32_t r __ASM(\"r0\");\n    \
         __ASM volatile (\"rev %0, %1\" : \"=r\" (r) : \"r\" (get(v)));\n    return r;\n}\n",
    );
    for f in ["yield_isr", "wait", "start", "get_sp", "rev"] {
        s.expect(f, Function, true);
    }
    let calls: Vec<_> = s.0.iter().filter(|x| x.kind == Call).collect();
    let calls: Vec<_> = calls.iter().map(|x| (&*x.name, &*x.container)).collect();
    assert_eq!(calls, [("yield_isr", "start"), ("get", "rev")]);
    for junk in ["MOV", "R15", "_switch", "NOP", "BX", "lr", "msp", "__ASM"] {
        s.none(junk);
    }
}

/// The index is made from a short form of the text (`compact`), open documents
/// from the whole text.
#[test]
fn short_form_of_real_files() {
    let mut dirs = vec![std::path::PathBuf::from("../testdata")];
    let mut files = 0;
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(d).unwrap() {
            let path = e.unwrap().path();
            if path.is_dir() {
                // (Broken code may give other symbols.)
                if !path.ends_with("broken") {
                    dirs.push(path);
                }
                continue;
            }
            let text = std::fs::read(&path).unwrap();
            let lang = lang_for_path(&path.to_string_lossy());
            let [short, whole] = both(&text, lang, &ExtractOptions::default());
            assert_eq!(places(&short), places(&whole), "{path:?}");
            files += 1;
        }
    }
    assert!(files > 20, "{files}");
}
