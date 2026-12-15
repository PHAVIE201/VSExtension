#include "types.h"
typedef void (*Cb_t)(uint8 v);
static Cb_t cb_table[2];
struct ops { void (*run)(void); };

static uint32 fact(uint32 n)
{
    return (n <= 1u) ? 1u : n * fact(n - 1u);
}

static void leaf(void) { }

static void mid(void)
{
    leaf();
    leaf();
}

void Calls_Top(struct ops *o, Cb_t fp)
{
    mid();
    (void)fact(5u);
    fp(1u);
    cb_table[0](2u);
    o->run();
    (*fp)(3u);
    UNDEFINED_MACRO_CALL(4u);
}

void Calls_Other(void)
{
    mid();
}
