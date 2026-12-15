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
