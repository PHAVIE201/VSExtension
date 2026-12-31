//! Styles found in widely used embedded C code, where v0.2.0 found nothing or
//! jumped to another place.
mod common;
use common::check;

#[test]
fn typedefs_of_standard_names() {
    check(
        &[(
            "types.h",
            "\
typedef unsigned char uint8_t; //@u8
typedef unsigned long u32;
typedef u32 uintptr_t; //@ptr
typedef unsigned int size_t; //@size
",
        )],
        "\
|uint8_t a;           //=u8
|uintptr_t b;         //=ptr
void f(void) { |size_t n = sizeof(uint8_t); } //=size
",
    );
}

#[test]
fn locals_inside_macro_blocks() {
    check(
        &[("other.h", "extern int item, total, ra;\n")],
        "\
#define LIST_FOREACH(x) for (x = head; x; x = x->next)
#define OP_CASE(op) case op:
int count(int op)
{
    struct node *item; //@item
    int total = 0; //@total
    LIST_FOREACH(item) {
        if (|item->used) {        //=item
            |total++;             //=total
        }
    }
    switch (op) {
    OP_CASE(OP_ADD) {
        int ra = op; //@ra
        |total += ra;             //=total
        total += |ra;             //=ra
    }
    }
    return total;
}
",
    );
}

#[test]
fn macros_next_to_parameters_and_arguments() {
    check(
        &[(
            "opt.h",
            "\
#if THREADS
#define LOCK_PARAM , int locked //@LOCK_PARAM
#else
#define LOCK_PARAM_NONE
#endif
#define LOCKED , 1 //@LOCKED
extern struct conn *conn;
",
        )],
        "\
#include \"opt.h\"
static int
close_it(struct conn *conn  LOCK_PARAM) //@conn
{
    finish(|conn  LOCKED);          //=conn
    finish(conn  |LOCKED);          //=LOCKED
    return |conn->state;            //=conn
}
static int open_it(int a, struct conn *conn |LOCK_PARAM); //=LOCK_PARAM
",
    );
}

#[test]
fn qualifier_macros_after_the_star() {
    check(
        &[(
            "list.h",
            "\
#define LIST_VOLATILE
struct item {
    LIST_VOLATILE unsigned value; //@value
    struct item * LIST_VOLATILE next; //@next
    void * const RAM_VAR data, * OTHER_VAR more; //@data
    int (* LIST_VOLATILE notify)(int a); //@notify
};
extern u8 * RAM_VAR g_buffer; //@g_buffer
",
        )],
        "\
#include \"list.h\"
void f(struct item *p)
{
    p->|value = 1;         //=value
    p->|next = 0;          //=next
    p->next->|data = 0;    //=data
    p->next->|more = 0;    //=data
    p->|notify(1);         //=notify
    |g_buffer = 0;         //=g_buffer
}
",
    );
}

#[test]
fn functions_declared_by_a_macro() {
    check(
        &[
            (
                "port.h",
                "\
#define TASK_PROTO(name, arg) void name(void *arg)
#define TASK_FUNCTION(name, arg) void name(void *arg)
#define FAST_CODE __attribute__((section(\".fast\"))) //@FAST_CODE
struct params { void *pvArg; };
",
            ),
            (
                "worker.c",
                "\
static void helper(void) FAST_CODE;
static TASK_PROTO( worker, pvArg ) FAST_CODE;
static TASK_FUNCTION( worker, pvArg ) //@worker
{
    (void) pvArg;
}
",
            ),
        ],
        "\
static void init(int a) |FAST_CODE;            //=FAST_CODE
static TASK_PROTO( idle, pvArg ) |FAST_CODE;   //=FAST_CODE

static TASK_FUNCTION( idle, pvArg ) //@idle
{
    ( void ) |pvArg;                           //=idle
#if HOOKS
    use( |pvArg, &worker );                    //=idle
#endif
}
void start(void) { create( |worker, 0 ); create( idle, 0 ); }  //=worker
void again(void) { create( |idle, 0 ); }                       //=idle
",
    );
}

#[test]
fn tests_named_after_functions() {
    // Not a parameter, although the body has the name.
    check(
        &[("can.c", "void Can_Init(void) { } //@Can_Init\n")],
        "\
SUITE(Can_Init, works)
{
    |Can_Init();       //=Can_Init
}
",
    );
}

#[test]
fn knr_functions_that_return_pointers() {
    check(
        &[("other.c", "char *file, *mode;\n")],
        "\
const char * EXPORTED open_it(file, mode)
    stream_t file; //@file
    char *mode; //@mode
{
    if (|file == 0)             //=file
        return |mode;           //=mode
    return 0;
}
",
    );
}

#[test]
fn members_declared_by_macros() {
    check(
        &[(
            "pcb.h",
            "\
#define PCB_COMMON(type) \\
    type *next; /* list */ /*@next*/ \\
    enum pcb_state state; /*@state*/ \\
    u16 local_port //@port
#define IP_COMMON \\
    u8 ttl /* hops */ /*@ttl*/ \\
    MORE_COMMON
struct pcb {
    IP_COMMON;
    PCB_COMMON(struct pcb);
    int own;
};
struct zone { int state; int ttl; int own_too; };
",
        )],
        "\
#include \"pcb.h\"
void f(struct pcb *p)
{
    p->|state = 1;         //=state
    p->|ttl = 1;           //=ttl
    p->|local_port = 1;    //=port
    p->|own_too = 1;       //=NONE
}
",
    );
}

#[test]
fn macros_that_select_a_member_of_their_argument() {
    check(
        &[(
            "state.h",
            "\
struct global { int nilvalue; /**/ int count; }; //@global
struct state { struct global *l_g; int status; }; //@state
struct L { int l_g; int nilvalue; };
#define G(L) (L->l_g)
#define SELF(x) (x)
#define Freq fc.freq //@Freq
",
        )],
        "\
#include \"state.h\"
void f(struct state *S, struct { struct { int freq; } fc; } *t)
{
    G(S)->|nilvalue = 0;        //=global
    SELF(S)->|status = 0;       //=state
    SELF(S->l_g)->|count = 0;   //=global
    S->|Freq = 0;               //=Freq
}
",
    );
}

#[test]
fn every_alternative_of_a_type() {
    check(
        &[
            ("a4.h", "struct addr4 { int addr; }; //@a4\n"),
            ("a6.h", "struct addr6 { int addr[4]; }; //@a6\n"),
            (
                "ip.h",
                "\
#if V4
typedef struct addr4 addr_t;
#else
typedef struct addr6 addr_t;
#endif
",
            ),
        ],
        "\
#include \"a6.h\"
#include \"sub/ip.h\"
void f(addr_t *p) { p->|addr = 1; }   //=a6,a4
",
    );
}

#[test]
fn names_of_other_source_files_come_last() {
    check(
        &[
            (
                "a/one.c",
                "#define LIMIT 1\ntypedef int unit_t;\nenum { MODE_A };\n",
            ),
            ("b/one.h", "#define LIMIT 2 //@LIMIT\n"),
            ("b/two.h", "typedef char unit_t; //@unit_t\n"),
            ("b/three.h", "enum { MODE_A }; //@MODE_A\n"),
        ],
        "\
int a = |LIMIT;          //=LIMIT
|unit_t b;               //=unit_t
int c = |MODE_A;         //=MODE_A
",
    );
}
