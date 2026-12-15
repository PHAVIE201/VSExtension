#!/usr/bin/env python3
"""(Re)generate testdata/ — small, self-written C sources used by the tests.

All content here is original. Files with special encodings / line endings
are written as raw bytes so that they stay exactly as intended.
Usage: python3 scripts/make_testdata.py [output_dir]
"""
import os
import sys

OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(__file__), "..", "testdata")

FILES = {}

FILES["common/types.h"] = """\
#ifndef TYPES_H
#define TYPES_H
typedef unsigned char uint8;
typedef unsigned short uint16;
typedef unsigned long uint32;
typedef uint8 Std_ReturnType;
#define E_OK ((Std_ReturnType)0u)
#define E_NOT_OK ((Std_ReturnType)1u)
#define NULL_PTR ((void *)0)
#endif
"""

FILES["common/compiler.h"] = """\
#ifndef COMPILER_H
#define COMPILER_H
/* AUTOSAR style compiler abstraction (self-written minimal version) */
#define AUTOMATIC
#define FUNC(rettype, memclass) rettype
#define VAR(vartype, memclass) vartype
#define CONST(consttype, memclass) const consttype
#define P2VAR(ptrtype, memclass, ptrclass) ptrtype *
#define P2CONST(ptrtype, memclass, ptrclass) const ptrtype *
#define STATIC static
#endif
"""

FILES["can/can_regs.h"] = """\
#ifndef CAN_REGS_H
#define CAN_REGS_H
#include "types.h"
struct st_rscan
{
    union
    {
        uint32 UINT32;
        struct
        {
            uint16 L;
            uint16 H;
        } UINT16;
        struct
        {
            uint32 BRP:10;
            uint32 :6;
            uint32 SJW:7;
            uint32 TSEG1:7;
        } BIT;
    } C0CFG;
    union
    {
        uint32 UINT32;
        struct
        {
            uint32 CHMDC:2;
            uint32 CSLPR:1;
        } BIT;
    } C0CTR;
};
typedef struct
{
    union { uint32 UINT32; struct { uint32 EN:1; uint32 PRIO:4; } BIT; } ICR;
} st_intc_t;
#define RSCAN0 (*(volatile struct st_rscan *)0xFFD00000u)
#define INTC0 (*(volatile st_intc_t *)0xFFFF9000u)
#define RSCAN0C0CFG RSCAN0.C0CFG.UINT32
#endif
"""

FILES["can/can_driver.h"] = """\
#ifndef CAN_DRIVER_H
#define CAN_DRIVER_H
#include "types.h"
#include "can_regs.h"
#define CAN_MAX_CH 4u
#define CAN_CH_ENABLED(ch) ((ch) < CAN_MAX_CH)
typedef enum
{
    CAN_STATE_STOPPED = 0,
    CAN_STATE_STARTED,
    CAN_STATE_SLEEP
} Can_StateType;
typedef struct Can_Msg_tag
{
    uint32 id;
    uint8 dlc;
    uint8 data[8];
} Can_MsgType;
typedef struct
{
    Can_StateType state;
    Can_MsgType last;
    struct { uint32 tx; uint32 rx; } counters;
} Can_CtrlType;
extern Can_CtrlType Can_Ctrl[CAN_MAX_CH];
extern uint32 Can_ErrorCount;
Std_ReturnType Can_Init(uint8 ch);
Std_ReturnType Can_Write(uint8 ch, const Can_MsgType *msg);
void Can_MainFunction(void);
#endif
"""

FILES["can/can_driver.c"] = """\
#include "can_driver.h"
#include "compiler.h"

Can_CtrlType Can_Ctrl[CAN_MAX_CH];
uint32 Can_ErrorCount = 0u;
static uint8 counter;

static void Can_SetBaud(uint8 ch, uint16 brp);

Std_ReturnType Can_Init(uint8 ch)
{
    uint8 counter = 0u; /* shadows the global */
    Can_CtrlType *ctrl = &Can_Ctrl[ch];
    if (!CAN_CH_ENABLED(ch))
    {
        return E_NOT_OK;
    }
    ctrl->state = CAN_STATE_STARTED;
    ctrl->last.dlc = 0u;
    ctrl->counters.tx = counter;
    Can_SetBaud(ch, 4u);
    RSCAN0.C0CFG.BIT.BRP = 3u;
    RSCAN0.C0CTR.BIT.CHMDC = 0u;
    INTC0.ICR.BIT.EN = 1u;
    return E_OK;
}

static void Can_SetBaud(uint8 ch, uint16 brp)
{
    volatile struct st_rscan *regs = &RSCAN0;
    regs->C0CFG.BIT.BRP = brp;
    (void)ch;
    counter++;
}

FUNC(Std_ReturnType, CAN_CODE) Can_Write(uint8 ch, P2CONST(Can_MsgType, AUTOMATIC, CAN_APPL_DATA) msg)
{
    VAR(uint8, AUTOMATIC) i;
    for (i = 0u; i < msg->dlc; i++)
    {
        Can_Ctrl[ch].last.data[i] = msg->data[i];
    }
    Can_ErrorCount += (uint32)(msg->id == 0u);
    if (Can_ErrorCount > 10u)
    {
        goto fail;
    }
    return E_OK;
fail:
    return E_NOT_OK;
}

void Can_MainFunction(void)
{
    uint8 ch;
    for (ch = 0u; ch < CAN_MAX_CH; ch++)
    {
        (void)Can_Init(ch);
    }
}
"""

FILES["lin/lin_regs.h"] = """\
#ifndef LIN_REGS_H
#define LIN_REGS_H
#include "types.h"
struct st_rlin3
{
    union { uint8 UINT8; struct { uint8 BRP:4; uint8 EN:1; } BIT; } LWBR;
    struct { uint8 tx; uint8 rx; } stats;
};
#define RLIN30 (*(volatile struct st_rlin3 *)0xFFCE2000u)
#endif
"""

FILES["lin/lin_driver.c"] = """\
#include "lin_regs.h"
#include "types.h"
#pragma ghs section text=".lin_text"
static uint8 counter;
__interrupt void Lin_Isr(void)
{
    RLIN30.LWBR.BIT.EN = 0u;
    RLIN30.stats.tx++;
    counter++;
}
#pragma ghs section
__packed struct lin_frame { uint8 pid; uint8 data[8]; };
static void Can_SetBaud(void) { }
"""

FILES["tests/can_stub.c"] = """\
#include "can_driver.h"
/* Test double: must rank below the real driver. */
Std_ReturnType Can_Init(uint8 ch) { (void)ch; return E_OK; }
"""

FILES["app/config.h"] = "#define APP_CONFIG_VALUE 0\n"
FILES["dup/a/config.h"] = "#define APP_CONFIG_VALUE 1\n"
FILES["dup/b/config.h"] = "#define APP_CONFIG_VALUE 2\n"

FILES["app/main.c"] = """\
#include "can_driver.h"
#include "config.h"
int main(void)
{
    Can_MsgType m;
    m.dlc = 8u;
    (void)Can_Init(0u);
    (void)Can_Write(0u, &m);
    Can_MainFunction();
    return APP_CONFIG_VALUE;
}
"""

FILES["other/use_config.c"] = """\
#include "config.h"
int use_config(void) { return APP_CONFIG_VALUE; }
"""

FILES["iar/iar_isr.c"] = """\
#include "types.h"
__no_init uint8 iar_buffer[16] @ 0x20000000;
#pragma vector = 0x40
__interrupt __nested void Iar_TimerIsr(void)
{
    iar_buffer[0] = (uint8)__get_interrupt_state();
    __disable_interrupt();
}
__ramfunc void Iar_FlashWrite(uint32 addr) @ "RAMCODE"
{
    (void)addr;
}
"""

FILES["broken/broken.c"] = """\
#define BROKEN_MACRO_A 1
int broken_func( {{{
  ]]] ;;;
#define BROKEN_MACRO_B(x) ((x) + BROKEN_MACRO_A)
struct { int
#define BROKEN_MACRO_C 3
"""

FILES["cpp/widget.hpp"] = """\
#pragma once
namespace ui {
class Widget {
public:
    int width;
    void draw();
    int area() const { return width * width; }
};
}
"""

FILES["app/rel/rel_include.c"] = """\
#include "../../common/types.h"
#include "./../config.h"
uint32 rel_user(void) { return 0u; }
"""

FILES["cpp/widget.cpp"] = """\
#include "widget.hpp"
void ui::Widget::draw() { width = area(); }
"""

# --- v0.2.0: Unity-style test framework (self-written minimal macros) ---
FILES["unity/unity_fixture.h"] = """\
#ifndef UNITY_FIXTURE_H
#define UNITY_FIXTURE_H
/* Minimal self-written stand-in for a Unity-style test fixture header. */
#define TEST_GROUP(group) static const char *TEST_GROUP_##group = #group
#define TEST_SETUP(group) void TEST_##group##_SETUP(void)
#define TEST_TEAR_DOWN(group) void TEST_##group##_TEAR_DOWN(void)
#define TEST(group, name) void TEST_##group##_##name##_(void)
#define IGNORE_TEST(group, name) void IGNORE_TEST_##group##_##name##_(void)
#define TEST_GROUP_RUNNER(group) void TEST_##group##_GROUP_RUNNER(void)
#define RUN_TEST_CASE(group, name) TEST_##group##_##name##_run()
#define RUN_TEST_GROUP(group) TEST_##group##_GROUP_RUNNER()
#define TEST_ASSERT_EQUAL(e, a) ((void)((e) == (a)))
int UnityMain(int argc, const char *argv[], void (*runAllTests)(void));
#endif
"""

FILES["unity/test_can.c"] = """\
#include "unity_fixture.h"
#include "can_driver.h"

/* Group under test: the CAN driver. */
TEST_GROUP(CanDriver);

static uint8 setup_count;

TEST_SETUP(CanDriver)
{
    setup_count++;
}

TEST_TEAR_DOWN(CanDriver)
{
    setup_count = 0u;
}

/** Init puts the channel in reset mode. */
TEST(CanDriver, InitSetsResetMode)
{
    TEST_ASSERT_EQUAL(E_OK, Can_Init(0u));
}

IGNORE_TEST(CanDriver, WriteNotReadyYet)
{
    (void)Can_Write(0u, NULL_PTR);
}

DECLARE_SIGNAL_HANDLER(OnBusOff);
"""

FILES["unity/test_can_runner.c"] = """\
#include "unity_fixture.h"

TEST_GROUP_RUNNER(CanDriver)
{
    RUN_TEST_CASE(CanDriver, InitSetsResetMode);
    RUN_TEST_CASE(CanDriver, WriteNotReadyYet);
}
"""

FILES["unity/all_tests.c"] = """\
#include "unity_fixture.h"

static void RunAllTests(void)
{
    RUN_TEST_GROUP(CanDriver);
    OnBusOff();
}

int main(int argc, const char *argv[])
{
    return UnityMain(argc, argv, RunAllTests);
}
"""

# --- v0.2.0: hover previews ---
FILES["hover/hover_demo.h"] = """\
#ifndef HOVER_DEMO_H
#define HOVER_DEMO_H
#include "types.h"

/**
 * Compute the checksum of a buffer.
 * Returns 0 for an empty buffer.
 */
uint16 Hv_Checksum(const uint8 *buf,
                   uint16 len);

/* Clamp a value to [lo, hi]. */
#define HV_CLAMP(v, lo, hi) \\
    (((v) < (lo)) ? (lo) : \\
     (((v) > (hi)) ? (hi) : (v)))

typedef enum
{
    HV_IDLE,            /* first */
    HV_RUN = 4,
    HV_STOP,
    HV_ERROR = 0x10u
} Hv_StateType;

struct st_hv
{
    union
    {
        uint32 UINT32;
        struct
        {
            uint32 MODE:3;  /* operating mode */
            uint32 :5;
            uint32 DIV:8;
        } BIT;
    } CTL;
};
#define HV0 (*(volatile struct st_hv *)0xFFF00000u)
#endif
"""

FILES["hover/hover_demo.c"] = """\
#include "hover_demo.h"

/**
 * Compute the checksum of a buffer.
 * Returns 0 for an empty buffer.
 */
uint16 Hv_Checksum(const uint8 *buf, uint16 len)
{
    uint16 sum = 0u;
    uint16 i;
    for (i = 0u; i < len; i++)
    {
        sum = (uint16)(sum + buf[i]);
    }
    return sum;
}

uint16 Hv_Use(void)
{
    Hv_StateType st = HV_STOP;
    HV0.CTL.BIT.DIV = 3u;
    st = HV_IDLE;
    return HV_CLAMP(Hv_Checksum(NULL_PTR, 0u), 0u, (uint16)st);
}
"""

# --- v0.2.0: call hierarchy ---
FILES["calls/calls.c"] = """\
#include "types.h"
typedef void (*Cb_t)(uint8 v);
static Cb_t cb_table[2];
struct ops { void (*run)(void); };

static uint32 fact(uint32 n)
{
    return (n <= 1u) ? 1u : n * fact(n - 1u);
}

static void leaf(void) { }

static void mid(void)
{
    leaf();
    leaf();
}

void Calls_Top(struct ops *o, Cb_t fp)
{
    mid();
    (void)fact(5u);
    fp(1u);
    cb_table[0](2u);
    o->run();
    (*fp)(3u);
    UNDEFINED_MACRO_CALL(4u);
}

void Calls_Other(void)
{
    mid();
}
"""

BINARY = {}
sjis = "日本語のコメント".encode("shift_jis")
BINARY["encoding/sjis.c"] = (
    b"/* " + sjis + b" */\nint sjis_var = 1; /* " + sjis + b" */ int sjis_after;\nint sjis_user(void) { return sjis_var + sjis_after; }\n"
)
BINARY["encoding/latin1.c"] = "/* Größe: café */ int latin1_var;\nint latin1_user(void) { return latin1_var; }\n".encode("latin-1")
BINARY["encoding/crlf.c"] = b"/* CRLF file */\r\nint crlf_func(void)\r\n{\r\n    return 1;\r\n}\r\nint crlf_user(void) { return crlf_func(); }\r\n"
BINARY["encoding/emoji.c"] = "/* 😀😀 */ int emoji_var; int emoji_user = emoji_var;\n".encode("utf-8")

for rel, content in FILES.items():
    BINARY[rel] = content.encode("utf-8")

for rel, data in sorted(BINARY.items()):
    path = os.path.join(OUT, rel)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(data)
print(f"wrote {len(BINARY)} files to {os.path.normpath(OUT)}")
