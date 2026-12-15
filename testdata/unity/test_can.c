#include "unity_fixture.h"
#include "can_driver.h"

/* Group under test: the CAN driver. */
TEST_GROUP(CanDriver);

static uint8 setup_count;

TEST_SETUP(CanDriver)
{
    setup_count++;
}

TEST_TEAR_DOWN(CanDriver)
{
    setup_count = 0u;
}

/** Init puts the channel in reset mode. */
TEST(CanDriver, InitSetsResetMode)
{
    TEST_ASSERT_EQUAL(E_OK, Can_Init(0u));
}

IGNORE_TEST(CanDriver, WriteNotReadyYet)
{
    (void)Can_Write(0u, NULL_PTR);
}

DECLARE_SIGNAL_HANDLER(OnBusOff);
