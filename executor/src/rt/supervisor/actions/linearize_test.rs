use super::*;
use crate::rt::supervisor::{Backend, Supervisor};
use crate::wasi::genlayer_sdk::tests::EmissionTestContext;

const LINE_FORK: &str = "genvm/executor/v0.4";

fn hash(n: u8) -> Bytes32Hash {
    Bytes32Hash::from_bytes([n; 32])
}

/// `py-test:<hash 1>` and `softfloat-test:<hash 2>` are in `all.json`
fn fixture() -> EmissionTestContext {
    let entry = |name: &str, n: u8| {
        let hash = hash(n).to_gvm32();
        format!(
            r#""{name}": {{"latest": "{hash}", "versions": {{"{hash}": {{"forks": "{LINE_FORK}"}}}}}}"#
        )
    };
    EmissionTestContext::with_registry(
        &format!(
            "{{{}, {}}}",
            entry("py-test", 1),
            entry("softfloat-test", 2)
        ),
        LINE_FORK,
    )
}

fn registry(name: &str, n: u8) -> symbol_table::GlobalSymbol {
    runners::Id::Builtin {
        name: symbol_table::GlobalSymbol::from(name),
        hash: hash(n),
    }
    .canonical()
}

fn custom() -> symbol_table::GlobalSymbol {
    runners::Id::Custom { hash: hash(3) }.canonical()
}

fn chain() -> symbol_table::GlobalSymbol {
    runners::Id::Chain {
        address: calldata::Address::zero(),
        on: runners::ChainState::Decided,
        slot: crate::SlotID::ZERO,
    }
    .canonical()
}

fn wasm(runner: symbol_table::GlobalSymbol) -> WasmFile {
    let arch = runners::Archive {
        data: std::collections::BTreeMap::new(),
        total_size: 1,
        meta_size: 0,
    };
    let cell = Arc::new(tokio::sync::OnceCell::new_with(Some(
        runners::ArchiveCache::new(runner, arch),
    )));
    WasmFile {
        runner: runners::cache::pin_of(cell),
        path: Arc::from("module.wasm"),
    }
}

fn with_contexts<T>(item: T) -> WithContexts<T> {
    WithContexts {
        contexts: Contexts::default(),
        item,
    }
}

fn linear(
    links: &[symbol_table::GlobalSymbol],
    start: symbol_table::GlobalSymbol,
) -> LinearActions {
    let mut nodes = vec![with_contexts(LinearActionNode::AddEnv {
        name: "A".to_owned(),
        val: "1".to_owned(),
    })];
    nodes.extend(
        links
            .iter()
            .map(|&runner| with_contexts(LinearActionNode::LinkWasm(wasm(runner)))),
    );
    LinearActions {
        nodes,
        start: with_contexts(wasm(start)),
    }
}

fn backend(
    supervisor: &Supervisor,
    links: &[symbol_table::GlobalSymbol],
    start: symbol_table::GlobalSymbol,
) -> Backend {
    supervisor.backend_for(&linear(links, start))
}

#[tokio::test]
async fn registry_modules_only_run_on_cranelift() {
    let fixture = fixture();
    let supervisor = &fixture.context.data.supervisor;
    let python = registry("py-test", 1);
    let softfloat = registry("softfloat-test", 2);
    assert_eq!(backend(supervisor, &[], python), Backend::Cranelift);
    assert_eq!(
        backend(supervisor, &[softfloat], python),
        Backend::Cranelift
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn any_user_module_moves_the_whole_vm_to_winch() {
    let fixture = fixture();
    let supervisor = &fixture.context.data.supervisor;
    let python = registry("py-test", 1);
    let softfloat = registry("softfloat-test", 2);
    for (links, start) in [
        (vec![], custom()),
        (vec![], chain()),
        (vec![softfloat], custom()),
        (vec![custom()], python),
        (vec![softfloat, chain()], python),
    ] {
        assert_eq!(
            backend(supervisor, &links, start),
            Backend::Winch,
            "links {links:?}, start {start}"
        );
    }
    fixture.shutdown().await;
}

#[tokio::test]
async fn registry_name_with_an_unlisted_hash_is_user_wasm() {
    let fixture = fixture();
    let supervisor = &fixture.context.data.supervisor;
    assert_eq!(
        backend(supervisor, &[], registry("py-test", 9)),
        Backend::Winch
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn forced_winch_takes_registry_modules_too() {
    let mut fixture = fixture();
    crate::rt::supervisor::await_nondet_vms(&fixture.context.data.supervisor)
        .await
        .unwrap();
    let supervisor = Arc::get_mut(&mut fixture.context.data.supervisor)
        .expect("stopped supervisor has no worker references");
    supervisor.force_winch = true;
    assert_eq!(
        backend(supervisor, &[], registry("py-test", 1)),
        Backend::Winch
    );
}

#[tokio::test]
async fn host_without_winch_runs_everything_on_cranelift() {
    let mut fixture = fixture();
    crate::rt::supervisor::await_nondet_vms(&fixture.context.data.supervisor)
        .await
        .unwrap();
    let supervisor = Arc::get_mut(&mut fixture.context.data.supervisor)
        .expect("stopped supervisor has no worker references");
    supervisor.winch_engines = None;
    assert_eq!(backend(supervisor, &[], custom()), Backend::Cranelift);
}
