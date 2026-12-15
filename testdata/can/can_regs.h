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
