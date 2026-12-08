use genvm::runners::InitAction;

fn starts_own_wasm(runner_json: &str) -> bool {
    serde_json::from_str::<InitAction>(runner_json)
        .unwrap()
        .starts_own_wasm()
}

#[test]
fn lone_start_wasm_starts_own_wasm() {
    assert!(starts_own_wasm(r#"{"StartWasm": "file"}"#));
}

#[test]
fn start_wasm_after_dependency_starts_own_wasm() {
    assert!(starts_own_wasm(
        r#"{"Seq": [{"Depends": "softfloat:test"}, {"StartWasm": "file"}]}"#
    ));
}

#[test]
fn conditional_start_wasm_starts_own_wasm() {
    assert!(starts_own_wasm(
        r#"{"When": {"cond": "det", "action": {"StartWasm": "file"}}}"#
    ));
}

#[test]
fn dependency_only_does_not_start_own_wasm() {
    assert!(!starts_own_wasm(
        r#"{"Seq": [{"MapFile": {"file": "a", "to": "/b"}}, {"Depends": "py-genlayer:test"}]}"#
    ));
}

#[test]
fn start_wasm_of_another_runner_does_not_start_own_wasm() {
    assert!(!starts_own_wasm(
        r#"{"With": {"runner": "cpython:test", "action": {"StartWasm": "cpython.wasm"}}}"#
    ));
}
