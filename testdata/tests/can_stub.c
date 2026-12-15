#include "can_driver.h"
/* Test double: must rank below the real driver. */
Std_ReturnType Can_Init(uint8 ch) { (void)ch; return E_OK; }
