//! Member chains on large device headers: every register block has fields
//! with the same names, so only the type of the whole expression tells which
//! one is meant.
mod common;
use common::*;
use serde_json::json;
use std::fmt::Write;

/// A `|` in a line of `m.c` marks the name to look up, the `//=TAG` comment
/// the line of the definition (`//@TAG` in any file). Nothing else may be
/// offered.
fn check(files: &[(&str, &str)], code: &str) {
    let mut wrong = String::new();
    let plain = code.replace('|', "");
    let mut all = files.to_vec();
    all.push(("m.c", &plain));
    let f = Fixture::with(&all);
    let mut l = f.server(json!({}));
    l.open("m.c");
    let mut seen = 0;
    for (n, line) in code.lines().enumerate() {
        let Some((text, tag)) = line.split_once("//=") else {
            continue;
        };
        let mark = format!("//@{}", tag.trim());
        let want = all
            .iter()
            .find_map(|(name, t)| {
                let i = t.lines().position(|l| l.trim_end().ends_with(&mark))?;
                Some((name.to_string(), i as u32))
            })
            .unwrap_or_else(|| panic!("no {mark}"));
        let col = text.find('|').expect("no cursor") as u32;
        let r = l.request(
            "textDocument/definition",
            json!({"textDocument": {"uri": l.uri("m.c")},
                   "position": {"line": n, "character": col}}),
        );
        let got: Vec<(String, u32)> = l.locations(&r).into_iter().map(|x| (x.0, x.1)).collect();
        if got != vec![want.clone()] {
            let _ = writeln!(wrong, "{}\n   want {want:?}\n   got  {got:?}", text.trim());
        }
        seen += 1;
    }
    l.shutdown();
    assert!(seen > 0);
    assert!(wrong.is_empty(), "\n{wrong}");
}

/// CMSIS style header: `R_X_Type` structs with anonymous unions, `_b` bit
/// fields, clusters and `((R_X_Type *) R_X_BASE)` macros.
fn cmsis(units: usize) -> String {
    let mut h = String::from("#define __IOM volatile\n#define __IM volatile const\n");
    for u in 0..units {
        let _ = write!(
            h,
            "
typedef struct
{{
    union
    {{
        __IOM uint32_t CTRL;      //@u{u}.CTRL
        struct
        {{
            __IOM uint32_t EN : 1; //@u{u}.CTRL_b.EN
            uint32_t : 3;
            __IOM uint32_t MODE : 4; //@u{u}.CTRL_b.MODE
        }} CTRL_b;                 //@u{u}.CTRL_b
    }};
    __IM uint32_t RESERVED[3];
    __IOM uint32_t DATA;          //@u{u}.DATA
}} R_UNIT{u}_CH_Type;

typedef struct
{{
    __IOM R_UNIT{u}_CH_Type CH[8]; //@u{u}.CH
    union
    {{
        struct
        {{
            union
            {{
                __IOM uint8_t STAT; //@u{u}.STAT
                struct
                {{
                    __IOM uint8_t EN : 1; //@u{u}.STAT_b.EN
                    __IOM uint8_t MODE : 2; //@u{u}.STAT_b.MODE
                }} STAT_b;
            }};
            __IOM uint8_t FLAG; //@u{u}.FLAG
        }};
        __IOM uint16_t WORD; //@u{u}.WORD
    }};
}} R_UNIT{u}_Type;
#define R_UNIT{u}_BASE (0x40000000UL + {u}UL * 0x100UL)
#define R_UNIT{u} ((R_UNIT{u}_Type *) R_UNIT{u}_BASE)
#define UNIT_ALIAS{u} R_UNIT{u}
#define R_UNIT{u}_AT(n) ((R_UNIT{u}_Type *) (R_UNIT{u}_BASE + (n) * 0x10UL))
"
        );
    }
    h
}

#[test]
fn cmsis_register_blocks() {
    let h = cmsis(300);
    check(
        &[("device.h", &h)],
        "\
#include \"device.h\"
typedef struct { R_UNIT5_Type *p_reg; struct { R_UNIT6_CH_Type *p_ch; } sub; } ctrl_t; //@ctrl
typedef struct { ctrl_t *p_ctrl; } instance_t;
static R_UNIT8_Type *const table[] = { R_UNIT8, 0 };
R_UNIT9_Type *get_unit(int n);
void f(ctrl_t *p_ctrl, instance_t const *const p_inst, void *raw)
{
    R_UNIT7->CH[2].|CTRL = 1;                          //=u7.CTRL
    R_UNIT7->CH[2].|CTRL_b.EN = 1;                     //=u7.CTRL_b
    R_UNIT7->CH[2].CTRL_b.|EN = 1;                     //=u7.CTRL_b.EN
    R_UNIT7->STAT_b.|EN = 1;                           //=u7.STAT_b.EN
    R_UNIT299->STAT_b.|MODE = 1;                       //=u299.STAT_b.MODE
    R_UNIT0->|WORD = 1;                                //=u0.WORD
    R_UNIT0->|FLAG = 1;                                //=u0.FLAG
    UNIT_ALIAS3->|STAT = 1;                            //=u3.STAT
    UNIT_ALIAS3->CH[1].CTRL_b.|MODE = 1;               //=u3.CTRL_b.MODE
    R_UNIT4_AT(2)->CH[1].|DATA = 1;                    //=u4.DATA
    p_ctrl->p_reg->CH[0].CTRL_b.|EN = 1;               //=u5.CTRL_b.EN
    p_ctrl->sub.p_ch[1].|DATA = 1;                     //=u6.DATA
    p_inst->p_ctrl->p_reg->STAT_b.|EN = 1;             //=u5.STAT_b.EN
    p_inst->p_ctrl->sub.p_ch->|CTRL = 1;               //=u6.CTRL
    (*p_inst->p_ctrl).p_reg->|STAT = 1;                //=u5.STAT
    ((R_UNIT10_Type *) raw)->CH[0].|CTRL = 1;          //=u10.CTRL
    ((R_UNIT10_Type volatile *const) raw)->|FLAG = 1;  //=u10.FLAG
    (&R_UNIT11->CH[3])->|DATA = 1;                     //=u11.DATA
    (*(R_UNIT12_Type *) 0x40001000UL).|WORD = 1;       //=u12.WORD
    table[1]->CH[0].|CTRL = 1;                         //=u8.CTRL
    get_unit(1)->|FLAG = 1;                            //=u9.FLAG
    (R_UNIT13 + 1)->|FLAG = 1;                         //=u13.FLAG
    (*(R_UNIT13->CH + 1)).|DATA = 1;                   //=u13.DATA
    (raw ? R_UNIT14 : 0)->|STAT = 1;                   //=u14.STAT
    R_UNIT15_Type *p = R_UNIT15, *q = p;
    p->|WORD = q->WORD;                                //=u15.WORD
    p->WORD = q->|WORD;                                //=u15.WORD
    R_UNIT16_CH_Type *ch = &R_UNIT16->CH[1];
    ch->CTRL_b.|MODE = 1;                              //=u16.CTRL_b.MODE
    (ch++)->|DATA = 1;                                 //=u16.DATA
    (p = R_UNIT15)->|FLAG = 1;                         //=u15.FLAG
    R_UNIT17                                           
        ->CH[1]
        .CTRL_b
        .|EN = 1;                                      //=u17.CTRL_b.EN
    const uint32_t m = sizeof(R_UNIT18->|FLAG);        //=u18.FLAG
}
",
    );
}

/// Renesas RH850/RL78 `iodefine.h` style: tagged structs, named unions with
/// `BIT`, `#pragma ioreg`, `(*(volatile struct st_x *)0x...)` macros.
fn iodefine(units: usize) -> String {
    let mut h = String::from("typedef unsigned long uint32;\ntypedef unsigned char uint8;\n");
    for u in 0..units {
        let _ = write!(
            h,
            "
struct __tag{u}
{{                                                         /* Bit Access       */
    volatile uint32 EN:1;                                  //@b{u}.EN
    uint32 :7;                                             /* Reserved Bits    */
    volatile uint32 DIV:8;                                 //@b{u}.DIV
}};
union __utag{u}
{{
    uint32 UINT32;                                         //@t{u}.UINT32
    uint8 UINT8[4];                                        //@t{u}.UINT8
    struct __tag{u} BIT;                                   //@t{u}.BIT
}};
struct st_can{u}
{{
    union {{
        uint32 LONG;                                       //@c{u}.CTL.LONG
        struct {{
            uint32 EN:1;                                   //@c{u}.CTL.BIT.EN
            uint32 DIV:8;                                  //@c{u}.CTL.BIT.DIV
        }} BIT;                                            //@c{u}.CTL.BIT
    }} CTL;                                                //@c{u}.CTL
    volatile union __utag{u} STS;                          //@c{u}.STS
    struct {{
        union {{
            uint32 LONG;                                   //@c{u}.MB.ID.LONG
            struct {{
                uint32 EN:29;                              //@c{u}.MB.ID.BIT.EN
            }} BIT;
        }} ID;                                             //@c{u}.MB.ID
        uint8 DATA[8];                                     //@c{u}.MB.DATA
    }} MB[64];                                             //@c{u}.MB
    const union {{ uint32 LONG; }} GAFL[2], *GAFLP;        //@c{u}.GAFL
}};
#define CAN{u} (*(volatile struct st_can{u} *)0xFFD0{u:04})
#define CANPTR{u} ((volatile struct st_can{u} __evenaccess *)0xFFD0{u:04})
#define CANS{u} ((volatile struct st_can{u} *)0xFFD0{u:04})
#define CAN{u}EN CAN{u}.CTL.BIT.EN
extern volatile struct st_can{u} RCAN{u};
#define CTLREG{u} (CAN{u}.CTL)
#define MBOX{u}(n) (CAN{u}.MB[(n)])
"
        );
    }
    h
}

#[test]
fn iodefine_register_blocks() {
    let h = iodefine(200);
    check(
        &[("iodefine.h", &h)],
        "\
#include \"iodefine.h\"
#pragma ioreg
struct st_can20 volatile Chan @ 0xFFD00020;
static struct { struct st_can21 *can[2]; union { struct st_can22 a; struct st_can23 b; }; } Cfg; //@cfg
void f(void)
{
    CAN5.CTL.|LONG = 0;                 //=c5.CTL.LONG
    CAN5.CTL.BIT.|EN = 0;               //=c5.CTL.BIT.EN
    CAN5.CTL.|BIT.EN = 0;               //=c5.CTL.BIT
    CAN5.STS.BIT.|EN = 0;               //=b5.EN
    CAN5.STS.|UINT8[1] = 0;             //=t5.UINT8
    CAN5.MB[3].ID.BIT.|EN = 0;          //=c5.MB.ID.BIT.EN
    CAN5.MB[3].ID.|LONG = 0;            //=c5.MB.ID.LONG
    CAN5.|MB[3].DATA[0] = 0;            //=c5.MB
    CAN5.MB->|DATA[0] = 0;              //=c5.MB.DATA
    CAN199.CTL.BIT.|DIV = 0;            //=c199.CTL.BIT.DIV
    CANS7[1].CTL.BIT.|DIV = 0;          //=c7.CTL.BIT.DIV
    CANPTR6->CTL.BIT.|DIV = 0;          //=c6.CTL.BIT.DIV
    RCAN8.STS.|UINT32 = 0;              //=t8.UINT32
    CTLREG9.BIT.|EN = 0;                //=c9.CTL.BIT.EN
    CTLREG9.|LONG = 0;                  //=c9.CTL.LONG
    MBOX10(3).ID.|LONG = 0;             //=c10.MB.ID.LONG
    MBOX10(3).|DATA[1] = 0;             //=c10.MB.DATA
    Chan.CTL.BIT.|EN = 0;               //=c20.CTL.BIT.EN
    Cfg.can[1]->CTL.|LONG = 0;          //=c21.CTL.LONG
    Cfg.a.STS.|BIT.EN = 0;              //=t22.BIT
    Cfg.b.STS.BIT.|EN = 0;              //=b23.EN
    volatile struct st_can11 *const c = &CAN11;
    c->CTL.BIT.|EN = 0;                 //=c11.CTL.BIT.EN
    c[1].MB[2].ID.BIT.|EN = 0;          //=c11.MB.ID.BIT.EN
    union __utag12 copy;
    copy.UINT32 = CAN12.STS.UINT32;
    copy.BIT.|DIV = 1;                  //=b12.DIV
    CAN13.GAFL[1].|LONG = 1;            //=c13.GAFL
    CAN13.GAFLP->|LONG = 1;             //=c13.GAFL
}
",
    );
}
