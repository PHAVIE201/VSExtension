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
