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
