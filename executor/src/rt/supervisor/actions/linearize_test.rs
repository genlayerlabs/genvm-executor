use super::*;
use crate::wasi::genlayer_sdk::tests::EmissionTestContext;
use genvm_common::DebugMode;
use std::collections::HashSet;

const TOP: &str = "base";
const MAIN: &str = r#"{"StartWasm": "main.wasm"}"#;

fn runner(name: &str, byte: u8) -> runners::Id {
    runners::Id::Builtin {
        name: symbol_table::GlobalSymbol::new(name),
        hash: Bytes32Hash::from_bytes([byte; 32]),
    }
}

fn runner_str(name: &str, byte: u8) -> String {
    runner(name, byte).canonical().as_str().to_owned()
}

fn with_ctx(name: &str, byte: u8) -> String {
    format!("With {}", runner_str(name, byte))
}

fn depends_ctx(name: &str, byte: u8) -> String {
    format!("applying Depends {}", runner_str(name, byte))
}

fn runner_name(pin: &runners::cache::ArchivePin) -> String {
    let id = pin.runner_id();
    id.as_str().split(':').next().unwrap().to_owned()
}

fn render(item: String, contexts: &Contexts) -> (String, Vec<String>) {
    (item, contexts.iter().cloned().collect())
}

/// Every node as `(description, contexts)`, the start node last
fn render_all(linear: &LinearActions) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<_> = linear
        .nodes
        .iter()
        .map(|node| {
            let item = match &node.item {
                LinearActionNode::MapFile { runner, to, file } => {
                    format!("MapFile {file} -> {to} @{}", runner_name(runner))
                }
                LinearActionNode::AddEnv { name, val } => format!("AddEnv {name}={val}"),
                LinearActionNode::SetArgs(args) => format!("SetArgs {args:?}"),
                LinearActionNode::LinkWasm(wasm) => {
                    format!("LinkWasm {} @{}", wasm.path, runner_name(&wasm.runner))
                }
            };
            render(item, &node.contexts)
        })
        .collect();
    let start = &linear.start.item;
    out.push(render(
        format!("StartWasm {} @{}", start.path, runner_name(&start.runner)),
        &linear.start.contexts,
    ));
    out
}

fn malformed() -> String {
    crate::public_abi::VmError::invalid_contract()
        .runner()
        .malformed()
        .0
        .into_owned()
}

fn node(item: &str, contexts: &[String]) -> (String, Vec<String>) {
    (item.to_owned(), contexts.to_vec())
}

/// Linearizes `action` of the topmost runner `base` (hash 1) in a VM with
/// `runners` installed; `Err` is the `{:#}` message and the VM error code, if any
async fn linearize(
    deterministic: bool,
    debug_mode: DebugMode,
    runners: &[(&str, u8, &str)],
    action: &str,
) -> Result<Vec<(String, Vec<String>)>, (String, Option<String>)> {
    let mut all_runners = vec![(TOP, 1, MAIN)];
    all_runners.extend_from_slice(runners);
    let mut test = EmissionTestContext::with_runners(debug_mode, &all_runners);
    let top = runner(TOP, 1);
    test.context.data.conf.permissions.deterministic = deterministic;
    test.context.data.conf.execution.topmost_runner_id = top.clone();
    let supervisor = test.context.data.supervisor.clone();
    let limiter = test.context.data.limiter.clone();
    let (mut vm, guard) = test.spawn_vm().await;

    let action: runners::InitAction = serde_json::from_str(action).unwrap();
    let mut ctx = Ctx {
        env: runners::Env::new(limiter),
        visited: HashSet::from([top.canonical()]),
        topmost_runner_id: top.clone(),
        supervisor: &supervisor,
        vm: &mut vm.vm_base,
    };
    let arch = ctx.get_arch(top.into()).await.unwrap();
    let res = match ctx.linearize(&action, arch).await {
        Ok(linear) => Ok(render_all(&linear)),
        Err(e) => {
            let message = format!("{e:#}");
            let code = match e.downcast::<rt::errors::Error>() {
                Ok(rt::errors::Error {
                    kind: rt::errors::ErrorKind::Vm(code),
                    ..
                }) => Some(code.0.into_owned()),
                _ => None,
            };
            Err((message, code))
        }
    };

    // the supervisor's teardown asserts that no archive is pinned
    drop(vm);
    drop(guard);
    rt::supervisor::await_nondet_vms(&supervisor).await.unwrap();
    res
}

// ── With ────────────────────────────────────────────────────────────

#[tokio::test]
async fn with_restores_outer_runner_and_contexts_after_its_action() {
    let action = format!(
        r#"{{"Seq": [
            {{"With": {{"runner": "{a}", "action": {{"Seq": [
                {{"With": {{"runner": "{b}", "action": {{"MapFile": {{"to": "/b", "file": "b"}}}}}}}},
                {{"LinkWasm": "a.wasm"}}
            ]}}}}}},
            {{"MapFile": {{"to": "/top", "file": "top"}}}},
            {MAIN}
        ]}}"#,
        a = runner_str("a", 2),
        b = runner_str("b", 3),
    );
    let got = linearize(
        true,
        DebugMode::SafeUnbounded,
        &[("a", 2, MAIN), ("b", 3, MAIN)],
        &action,
    )
    .await
    .unwrap();

    let (with_a, with_b) = (with_ctx("a", 2), with_ctx("b", 3));
    assert_eq!(
        got,
        vec![
            node("MapFile b -> /b @b", &[with_a.clone(), with_b]),
            node("LinkWasm a.wasm @a", &[with_a]),
            node("MapFile top -> /top @base", &[]),
            node("StartWasm main.wasm @base", &[]),
        ]
    );
}

// ── When ────────────────────────────────────────────────────────────

const WHEN_BOTH_MODES: &str = r#"{"Seq": [
    {"When": {"cond": "det", "action": {"AddEnv": {"name": "MODE", "val": "det"}}}},
    {"When": {"cond": "!det", "action": {"AddEnv": {"name": "MODE", "val": "nondet"}}}},
    {"StartWasm": "main.wasm"}
]}"#;

#[tokio::test]
async fn when_keeps_only_the_det_branch_in_a_det_vm() {
    let got = linearize(true, DebugMode::Disabled, &[], WHEN_BOTH_MODES)
        .await
        .unwrap();
    assert_eq!(
        got,
        vec![
            node("AddEnv MODE=det", &[]),
            node("StartWasm main.wasm @base", &[]),
        ]
    );
}

#[tokio::test]
async fn when_keeps_only_the_nondet_branch_in_a_nondet_vm() {
    let got = linearize(false, DebugMode::Disabled, &[], WHEN_BOTH_MODES)
        .await
        .unwrap();
    assert_eq!(
        got,
        vec![
            node("AddEnv MODE=nondet", &[]),
            node("StartWasm main.wasm @base", &[]),
        ]
    );
}

// ── Depends ─────────────────────────────────────────────────────────

#[tokio::test]
async fn depends_on_the_same_runner_twice_is_linearized_once() {
    let action = format!(
        r#"{{"Seq": [
            {{"Depends": "{dep}"}},
            {{"Depends": "{dep}"}},
            {{"Depends": "{top}"}},
            {MAIN}
        ]}}"#,
        dep = runner_str("dep", 2),
        top = runner_str(TOP, 1),
    );
    let got = linearize(
        true,
        DebugMode::SafeUnbounded,
        &[("dep", 2, r#"{"LinkWasm": "dep.wasm"}"#)],
        &action,
    )
    .await
    .unwrap();

    assert_eq!(
        got,
        vec![
            node("LinkWasm dep.wasm @dep", &[depends_ctx("dep", 2)]),
            node("StartWasm main.wasm @base", &[]),
        ]
    );
}

// ── Failures ────────────────────────────────────────────────────────

/// `base` uses `With a { Depends dep }`, and `dep` depends on an unlisted runner
async fn linearize_missing(debug_mode: DebugMode) -> (String, Option<String>) {
    let dep_json = format!(r#"{{"Depends": "{}"}}"#, runner_str("missing", 9));
    let action = format!(
        r#"{{"Seq": [
            {{"With": {{"runner": "{a}", "action": {{"Depends": "{dep}"}}}}}},
            {MAIN}
        ]}}"#,
        a = runner_str("a", 2),
        dep = runner_str("dep", 3),
    );
    linearize(
        true,
        debug_mode,
        &[("a", 2, MAIN), ("dep", 3, &dep_json)],
        &action,
    )
    .await
    .unwrap_err()
}

#[tokio::test]
async fn missing_runner_error_carries_the_with_and_depends_trail() {
    let (message, code) = linearize_missing(DebugMode::SafeUnbounded).await;

    let trail = format!("{}: {}: ", with_ctx("a", 2), depends_ctx("dep", 3));
    assert!(
        message.starts_with(&trail),
        "error should start with {trail:?}: {message}"
    );
    assert!(
        message.contains("is not installed"),
        "unexpected error: {message}"
    );
    assert_eq!(code, Some(malformed()), "{message}");
}

#[tokio::test]
async fn missing_runner_error_has_no_trail_without_debug_mode() {
    let (message, _) = linearize_missing(DebugMode::Disabled).await;
    assert!(
        !message.contains("With ") && !message.contains("applying Depends"),
        "contexts must not be captured with debug mode disabled: {message}"
    );
}

#[tokio::test]
async fn init_actions_without_start_wasm_are_malformed() {
    let (message, code) = linearize(
        true,
        DebugMode::Disabled,
        &[],
        r#"{"Seq": [{"LinkWasm": "lib.wasm"}, {"AddEnv": {"name": "A", "val": "1"}}]}"#,
    )
    .await
    .unwrap_err();

    assert!(
        message.contains("have no start instruction"),
        "unexpected error: {message}"
    );
    assert_eq!(code, Some(malformed()), "{message}");
}
