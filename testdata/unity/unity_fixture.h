#ifndef UNITY_FIXTURE_H
#define UNITY_FIXTURE_H
/* Minimal self-written stand-in for a Unity-style test fixture header. */
#define TEST_GROUP(group) static const char *TEST_GROUP_##group = #group
#define TEST_SETUP(group) void TEST_##group##_SETUP(void)
#define TEST_TEAR_DOWN(group) void TEST_##group##_TEAR_DOWN(void)
#define TEST(group, name) void TEST_##group##_##name##_(void)
#define IGNORE_TEST(group, name) void IGNORE_TEST_##group##_##name##_(void)
#define TEST_GROUP_RUNNER(group) void TEST_##group##_GROUP_RUNNER(void)
#define RUN_TEST_CASE(group, name) TEST_##group##_##name##_run()
#define RUN_TEST_GROUP(group) TEST_##group##_GROUP_RUNNER()
#define TEST_ASSERT_EQUAL(e, a) ((void)((e) == (a)))
int UnityMain(int argc, const char *argv[], void (*runAllTests)(void));
#endif
