//! Names that are only valid in a part of a file must win over (or leave the
//! way free to) names of the rest of the workspace.
mod common;
use common::*;
use serde_json::json;

/// F12 on `needle` in `rel` jumps to `target` (file, needle) and nowhere else.
#[track_caller]
fn goes_to(l: &mut Lsp, rel: &str, needle: &str, target: (&str, &str)) {
    let want = l.at(target.0, target.1, 0);
    assert_eq!(l.def(rel, needle, 0), vec![want], "{needle}");
}

/// Globals with the same names as the locals below.
const NOISE: &str = "int a; int b; int x; int y; int it; int err; int cb; int n; int item;\n";

#[test]
fn c_scopes() {
    let c = "\
int old_style(a, b)
  int a;
  char *b;
{
  return a + *b;
}
void with_case(int m)
{
  switch (m) {
  case 1:
    int x = 1;
    use(x);
    break;
  case 2:
  again:
    int y = 2;
    use(y + x);
  }
}
void callback(void (*cb)(int), int n[])
{
  cb(n[0]);
}
";
    let f = Fixture::with(&[("noise.c", NOISE), ("m.c", c)]);
    let mut l = f.server(json!({}));
    l.open("m.c");
    goes_to(&mut l, "m.c", "return |a + ", ("m.c", "int |a;"));
    goes_to(&mut l, "m.c", " + *|b;", ("m.c", "char *|b;"));
    goes_to(&mut l, "m.c", "use(|x)", ("m.c", "int |x = 1"));
    goes_to(&mut l, "m.c", "use(|y", ("m.c", "int |y = 2"));
    goes_to(&mut l, "m.c", "y + |x)", ("m.c", "int |x = 1"));
    goes_to(&mut l, "m.c", "  |cb(n", ("m.c", "(*|cb)(int)"));
    goes_to(&mut l, "m.c", "cb(|n[0]", ("m.c", "int |n[]"));
    // Their references stay inside the function, too.
    let r = l.at_request("textDocument/references", "m.c", "return |a + ", 0);
    assert_eq!(l.locations(&r).len(), 3, "{r}");
    l.shutdown();
}

#[test]
fn cpp_scopes() {
    let cpp = "\
void defaults(int a = 3, const char *b = 0) { use(a, b); }
void ranges(Vec &v) { for (auto &it : v) { use(it); } }
void conditions() {
  if (int x = next()) { use(x); }
  while (int n = next()) { use(n); }
  try { run(); } catch (const Error &err) { log(err); }
  auto f = [](int item) { return item + 1; };
}
";
    let f = Fixture::with(&[("noise.c", NOISE), ("m.cpp", cpp)]);
    let mut l = f.server(json!({}));
    l.open("m.cpp");
    goes_to(&mut l, "m.cpp", "use(|a, b)", ("m.cpp", "int |a = 3"));
    goes_to(&mut l, "m.cpp", "use(a, |b)", ("m.cpp", "*|b = 0"));
    goes_to(&mut l, "m.cpp", "use(|it)", ("m.cpp", "&|it :"));
    goes_to(&mut l, "m.cpp", "use(|x)", ("m.cpp", "int |x ="));
    goes_to(&mut l, "m.cpp", "use(|n)", ("m.cpp", "int |n ="));
    goes_to(&mut l, "m.cpp", "log(|err)", ("m.cpp", "&|err)"));
    goes_to(&mut l, "m.cpp", "return |item", ("m.cpp", "int |item)"));
    l.shutdown();
}

#[test]
fn inherited_members_in_cpp() {
    let f = Fixture::with(&[
        ("base.hpp", "class Base { public: int level; };\n"),
        (
            "m.cpp",
            "class Unit : public Base { public: int own; };\nint f(Unit *u) { return u->level; }\n",
        ),
    ]);
    let mut l = f.server(json!({}));
    l.open("m.cpp");
    goes_to(&mut l, "m.cpp", "u->|level", ("base.hpp", "int |level"));
    l.shutdown();
}

#[test]
fn local_declarations_of_globals_lead_to_the_definition() {
    let f = Fixture::with(&[
        ("g.c", "int g_state;\nvoid tick(void) { }\n"),
        (
            "m.c",
            "void run(void)\n{\n  extern int g_state;\n  void tick(void);\n  extern int nowhere;\n  g_state = 1;\n  tick();\n  nowhere = 2;\n}\n",
        ),
    ]);
    let mut l = f.server(json!({}));
    l.open("m.c");
    goes_to(&mut l, "m.c", "  |g_state = 1", ("g.c", "int |g_state"));
    goes_to(&mut l, "m.c", "  |tick();", ("g.c", "void |tick"));
    // Better than nothing.
    goes_to(&mut l, "m.c", "  |nowhere = 2", ("m.c", "int |nowhere"));
    // References are not limited to the function.
    let r = l.at_request("textDocument/references", "m.c", "  |g_state = 1", 0);
    assert_eq!(l.locations(&r).len(), 3, "{r}");
    l.shutdown();
}

#[test]
fn macro_parameters() {
    let f = Fixture::with(&[
        ("noise.c", NOISE),
        (
            "m.h",
            "#define ADD(a, b) ((a) + (b))\n#define LONG(x, \\\n             y) \\\n  do { use(x); \\\n       use(y); } while (0)\n#define PLAIN a\n",
        ),
        ("end.h", "#define WRAP(v) use(v) \\\n\n\nint v;\n"),
    ]);
    let mut l = f.server(json!({}));
    l.open("m.h");
    goes_to(&mut l, "m.h", "((|a) + ", ("m.h", "ADD(|a, b)"));
    goes_to(&mut l, "m.h", "+ (|b))", ("m.h", "ADD(a, |b)"));
    goes_to(&mut l, "m.h", "ADD(a, |b)", ("m.h", "ADD(a, |b)"));
    goes_to(&mut l, "m.h", "use(|x)", ("m.h", "LONG(|x, "));
    goes_to(&mut l, "m.h", "use(|y)", ("m.h", "             |y) "));
    goes_to(&mut l, "m.h", "PLAIN |a", ("noise.c", "int |a;"));
    let r = l.at_request("textDocument/references", "m.h", "((|a) + ", 0);
    assert_eq!(l.locations(&r).len(), 2, "{r}");
    let code = l.hover_code("m.h", "((|a) + ", 0);
    assert_eq!(code, "#define ADD(a, b) ((a) + (b))");
    // A `\` in front of an empty line: the directive ends there.
    l.open("end.h");
    let r = l.at_request("textDocument/references", "end.h", "use(|v)", 0);
    assert_eq!(l.locations(&r).len(), 2, "{r}");
    l.shutdown();
}

/// The scope of a parameter of a prototype or function pointer is its list.
#[test]
fn parameters_of_prototypes() {
    let f = Fixture::with(&[
        ("noise.c", "int key;\n"),
        (
            "p.h",
            "int f(int first, int key);\nint g(char *key, int n[key]);\n\
             typedef int (*cb_t)(void *key);\nstruct s { int (*open)(int len, long key); };\n",
        ),
        (
            "p.c",
            "int h(void (*cb)(short key), int z) { return z + key; }\nint k(int key) { return key; }\n",
        ),
        ("p.cpp", "struct C { int m(int key) const; int n(int v = key); };\n"),
    ]);
    let mut l = f.server(json!({}));
    for rel in ["p.h", "p.c", "p.cpp"] {
        l.open(rel);
    }
    for own in [
        "first, int |key",
        "char *|key",
        "void *|key",
        "len, long |key",
    ] {
        goes_to(&mut l, "p.h", own, ("p.h", own));
    }
    goes_to(&mut l, "p.h", "n[|key", ("p.h", "char *|key"));
    goes_to(&mut l, "p.c", "(short |key", ("p.c", "(short |key"));
    goes_to(&mut l, "p.c", "z + |key", ("noise.c", "int |key"));
    goes_to(&mut l, "p.c", "k(int |key", ("p.c", "k(int |key"));
    goes_to(&mut l, "p.c", "{ return |key", ("p.c", "k(int |key"));
    goes_to(&mut l, "p.cpp", "m(int |key", ("p.cpp", "m(int |key"));
    goes_to(&mut l, "p.cpp", "v = |key", ("noise.c", "int |key"));
    let r = l.at_request("textDocument/references", "p.h", "char *|key", 0);
    assert_eq!(l.locations(&r).len(), 2, "{r}");
    // The parameter of a function: all of the function.
    let r = l.at_request("textDocument/references", "p.c", "k(int |key", 0);
    assert_eq!(l.locations(&r).len(), 2, "{r}");
    l.shutdown();
}

#[test]
fn types_and_constants_declared_inside_functions() {
    let c = "\
void run(void)
{
  enum { LOCAL_ONE, LOCAL_TWO = 5 };
  typedef struct { int member_of_local; } local_t;
  static const struct { int port_no; int pin_no; } table[] = { { 1, 2 } };
  local_t v;
  v.member_of_local = LOCAL_TWO + table[0].pin_no;
}
struct other { int pin_no; int member_of_local; };
";
    let f = Fixture::with(&[("m.c", c)]);
    let mut l = f.server(json!({}));
    l.open("m.c");
    goes_to(&mut l, "m.c", "= |LOCAL_TWO +", ("m.c", "|LOCAL_TWO = 5"));
    goes_to(&mut l, "m.c", "  |local_t v;", ("m.c", "} |local_t;"));
    goes_to(
        &mut l,
        "m.c",
        "v.|member_of_local",
        ("m.c", "int |member_of_local; } local_t"),
    );
    goes_to(
        &mut l,
        "m.c",
        "[0].|pin_no",
        ("m.c", "int |pin_no; } table"),
    );
    l.shutdown();
}

#[test]
fn members_of_classes_and_of_register_macros_with_arguments() {
    let f = Fixture::with(&[
        (
            "d.hpp",
            "class Driver {\npublic:\n  int start(int ch);\n  int speed;\n};\nstruct Other { int start; int speed; };\n",
        ),
        ("d.cpp", "int Driver::start(int ch) { return ch; }\n"),
        ("m.cpp", "int run(Driver &d, Driver *p) { d.start(1); return p->start(2) + p->speed; }\n"),
        (
            "regs.h",
            "typedef struct { int CFG; } can_regs_t;\ntypedef struct { int CFG; } lin_regs_t;\n#define R_CAN(n) ((can_regs_t *)(0xF000 + (n) * 0x100))\n",
        ),
        ("r.c", "void init(int n) { R_CAN(n)->CFG = 1; }\n"),
    ]);
    let mut l = f.server(json!({}));
    l.open("m.cpp");
    goes_to(&mut l, "m.cpp", "d.|start(1)", ("d.cpp", "Driver::|start"));
    goes_to(&mut l, "m.cpp", "p->|start(2)", ("d.cpp", "Driver::|start"));
    goes_to(&mut l, "m.cpp", "p->|speed", ("d.hpp", "  int |speed;"));
    l.open("r.c");
    goes_to(
        &mut l,
        "r.c",
        "->|CFG",
        ("regs.h", "int |CFG; } can_regs_t"),
    );
    l.shutdown();
}
