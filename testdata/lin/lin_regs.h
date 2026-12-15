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
