//! Definition-like macros (Unity test framework) and the definition fallback.
mod common;
use common::*;
use serde_json::json;

fn server(opts: serde_json::Value) -> (Fixture, Lsp) {
    let f = Fixture::new();
    let mut lsp = Lsp::start(&f.root, Some(&f.storage), opts);
    lsp.wait_ready();
    (f, lsp)
}

#[test]
fn run_test_case_goes_to_test_and_back() {
    let (_f, mut l) = server(json!({}));
    l.open("unity/test_can_runner.c");
    let test = l.at("unity/test_can.c", "TEST(CanDriver, |InitSetsResetMode)", 0);
    assert_eq!(
        l.def(
            "unity/test_can_runner.c",
            "RUN_TEST_CASE(CanDriver, |InitSetsResetMode)",
            0
        ),
        vec![test.clone()]
    );
    let ignored = l.at(
        "unity/test_can.c",
        "IGNORE_TEST(CanDriver, |WriteNotReadyYet)",
        0,
    );
    assert_eq!(
        l.def(
            "unity/test_can_runner.c",
            "RUN_TEST_CASE(CanDriver, |WriteNotReadyYet)",
            0
        ),
        vec![ignored]
    );
    // From the test itself: F12 lands on the definition (VS Code then
    // offers the references), and the references include the runner.
    l.open("unity/test_can.c");
    assert_eq!(
        l.def("unity/test_can.c", "TEST(CanDriver, |InitSetsResetMode)", 0),
        vec![test.clone()]
    );
    let r = l.at_request(
        "textDocument/references",
        "unity/test_can.c",
        "TEST(CanDriver, |InitSetsResetMode)",
        0,
    );
    let refs = l.locations(&r);
    let run = l.at(
        "unity/test_can_runner.c",
        "RUN_TEST_CASE(CanDriver, |InitSetsResetMode)",
        0,
    );
    assert!(refs.contains(&run), "{refs:?}");
    assert!(refs.contains(&test), "{refs:?}");
    // The macro name itself still goes to its #define.
    let m = l.at("unity/unity_fixture.h", "#define |TEST(group, name)", 0);
    assert_eq!(
        l.def("unity/test_can.c", "|TEST(CanDriver, InitSetsResetMode)", 0),
        vec![m]
    );
    l.shutdown();
}

#[test]
fn run_test_group_goes_to_group_and_runner() {
    let (_f, mut l) = server(json!({}));
    l.open("unity/all_tests.c");
    let mut got = l.def("unity/all_tests.c", "RUN_TEST_GROUP(|CanDriver)", 0);
    got.sort();
    assert_eq!(
        got,
        vec![
            l.at("unity/test_can.c", "TEST_GROUP(|CanDriver);", 0),
            l.at(
                "unity/test_can_runner.c",
                "TEST_GROUP_RUNNER(|CanDriver)",
                0
            ),
        ]
    );
    // From the runner file, the runner in the same file wins.
    l.open("unity/test_can_runner.c");
    assert_eq!(
        l.def(
            "unity/test_can_runner.c",
            "RUN_TEST_CASE(|CanDriver, InitSetsResetMode)",
            0
        ),
        vec![l.at(
            "unity/test_can_runner.c",
            "TEST_GROUP_RUNNER(|CanDriver)",
            0
        )]
    );
    // Outline: one entry per test, named after it.
    l.open("unity/test_can.c");
    let syms = l.request(
        "textDocument/documentSymbol",
        json!({"textDocument": {"uri": l.uri("unity/test_can.c")}}),
    );
    let names: Vec<String> = syms
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            format!(
                "{} {}",
                s["name"].as_str().unwrap_or(""),
                s["detail"].as_str().unwrap_or("")
            )
        })
        .collect();
    for want in [
        "CanDriver TEST_GROUP",
        "CanDriver TEST_SETUP",
        "InitSetsResetMode TEST",
        "WriteNotReadyYet IGNORE_TEST",
    ] {
        assert!(
            names.iter().any(|n| n == want),
            "{want} not in {names:?} {syms}"
        );
    }
    l.shutdown();
}

#[test]
fn fallback_returns_top_level_occurrences() {
    let (_f, mut l) = server(json!({}));
    l.open("unity/all_tests.c");
    // `DECLARE_SIGNAL_HANDLER(OnBusOff);` is no known definition form.
    assert_eq!(
        l.def("unity/all_tests.c", "|OnBusOff();", 0),
        vec![l.at("unity/test_can.c", "DECLARE_SIGNAL_HANDLER(|OnBusOff);", 0)]
    );
    // Nor do names inside comments.
    assert!(l
        .def("unity/test_can.c", "/* Group under |test", 0)
        .is_empty());
    // Keywords never trigger it.
    assert!(l
        .def("unity/all_tests.c", "|static void RunAllTests", 0)
        .is_empty());
    l.shutdown();

    let (_f, mut l) = server(json!({"definitionFallback": false}));
    l.open("unity/all_tests.c");
    assert!(l.def("unity/all_tests.c", "|OnBusOff();", 0).is_empty());
    l.shutdown();
}

#[test]
fn definition_macro_settings_are_respected() {
    // Not listed, heuristic off, no fallback: nothing.
    let (_f, mut l) = server(json!({
        "definitionMacros": ["TEST_GROUP", "TEST_SETUP", "TEST_TEAR_DOWN", "TEST_GROUP_RUNNER"],
        "macroHeuristic": false,
        "definitionFallback": false
    }));
    l.open("unity/test_can_runner.c");
    assert!(l
        .def(
            "unity/test_can_runner.c",
            "RUN_TEST_CASE(CanDriver, |InitSetsResetMode)",
            0
        )
        .is_empty());
    l.open("unity/all_tests.c");
    let mut got = l.def("unity/all_tests.c", "RUN_TEST_GROUP(|CanDriver)", 0);
    got.sort();
    assert_eq!(
        got,
        vec![
            l.at("unity/test_can.c", "TEST_GROUP(|CanDriver);", 0),
            l.at(
                "unity/test_can_runner.c",
                "TEST_GROUP_RUNNER(|CanDriver)",
                0
            ),
        ]
    );
    l.shutdown();
    // Not listed, but the generic heuristic recognises `TEST(a, b) { }`.
    let (_f, mut l) = server(json!({"definitionMacros": [], "definitionFallback": false}));
    l.open("unity/test_can_runner.c");
    assert_eq!(
        l.def(
            "unity/test_can_runner.c",
            "RUN_TEST_CASE(CanDriver, |InitSetsResetMode)",
            0
        ),
        vec![l.at("unity/test_can.c", "TEST(CanDriver, |InitSetsResetMode)", 0)]
    );
    l.shutdown();
}
