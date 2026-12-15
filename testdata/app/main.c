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
