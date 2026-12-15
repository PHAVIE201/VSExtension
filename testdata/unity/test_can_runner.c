#include "unity_fixture.h"

TEST_GROUP_RUNNER(CanDriver)
{
    RUN_TEST_CASE(CanDriver, InitSetsResetMode);
    RUN_TEST_CASE(CanDriver, WriteNotReadyYet);
}
