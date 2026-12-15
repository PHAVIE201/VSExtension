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
