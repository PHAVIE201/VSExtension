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
#define HV_CLAMP(v, lo, hi) \
    (((v) < (lo)) ? (lo) : \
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
