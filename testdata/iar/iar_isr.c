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
