use super::super::*;
use crate::wasi::genlayer_sdk::tests::EmissionTestContext;
use genvm_common::internal_constants::wasm_limits;

const EMPTY_WASM: &[u8] = b"\0asm\x01\0\0\0";

/// Declares `() -> (i32, i32)`, valid only with multi-value enabled
const MULTI_VALUE_WASM: &[u8] = b"\0asm\x01\0\0\0\x01\x06\x01\x60\x00\x02\x7f\x7f";

const MODULE_PATH: &str = "test.wasm";

const LINE_FORK: &str = "genvm/executor/v0.4";

fn engine(configure: impl FnOnce(&mut wasmtime::Config)) -> wasmtime::Engine {
    let mut config = wasmtime::Config::new();
    configure(&mut config);
    wasmtime::Engine::new(&config).unwrap()
}

async fn fixture_with_engines(engines: DetNondet<wasmtime::Engine>) -> EmissionTestContext {
    let mut fixture = EmissionTestContext::new(u32::MAX, 100);
    await_nondet_vms(&fixture.context.data.supervisor)
        .await
        .unwrap();
    let supervisor = Arc::get_mut(&mut fixture.context.data.supervisor)
        .expect("stopped supervisor has no worker references");
    supervisor.engines = engines;
    fixture
}

async fn fixture(det_compiler: bool, nondet_compiler: bool) -> EmissionTestContext {
    fixture_with_engines(DetNondet {
        det: engine(|c| {
            c.enable_compiler(det_compiler);
        }),
        non_det: engine(|c| {
            c.enable_compiler(nondet_compiler);
        }),
    })
    .await
}

fn mode_name(is_det: bool) -> &'static str {
    if is_det {
        "det"
    } else {
        "nondet"
    }
}

fn module_metric(supervisor: &Supervisor, is_det: bool, name: &str) -> u64 {
    let report = serde_json::to_value(&supervisor.shared_data.metrics.supervisor).unwrap();
    report[mode_name(is_det)][name].as_u64().unwrap()
}

/// A runner listed in `all.json`, so its precompiled modules are trusted
fn registered_runner() -> (String, symbol_table::GlobalSymbol) {
    let hash = Bytes32Hash::from_bytes([7; 32]).to_gvm32();
    let registry = format!(
        r#"{{"py-test": {{"latest": "{hash}", "versions": {{"{hash}": {{"forks": "{LINE_FORK}"}}}}}}}}"#
    );
    let id = symbol_table::GlobalSymbol::from(format!("py-test:{hash}"));
    (registry, id)
}

fn precompile(supervisor: &Supervisor, runner: symbol_table::GlobalSymbol, is_det: bool) {
    let serialized = supervisor
        .engines
        .get(is_det)
        .precompile_module(EMPTY_WASM)
        .unwrap();
    write_precompiled(supervisor, runner, is_det, &serialized);
}

fn write_precompiled(
    supervisor: &Supervisor,
    runner: symbol_table::GlobalSymbol,
    is_det: bool,
    contents: &[u8],
) {
    let (id, hash) = runners::verify_runner(runner.as_str()).unwrap();
    let mut path = supervisor
        .wasm_mod_cache
        .cache_dir
        .clone()
        .unwrap()
        .join(crate::caching::PRECOMPILE_DIR_NAME);
    runners::append_runner_subpath(id, hash, &mut path);
    path.push(crate::caching::path_in_zip_to_hash(MODULE_PATH));
    path.set_extension(crate::caching::DET_NON_DET_PRECOMPILED_SUFFIX.get(is_det));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

async fn compile(
    supervisor: &Supervisor,
    wasm: &'static [u8],
    is_det: bool,
) -> wasmtime::Result<wasmtime::Module> {
    supervisor
        .compile_wasm(
            bytes::Bytes::from_static(wasm),
            MODULE_PATH,
            is_det,
            Backend::Cranelift,
        )
        .await
}

async fn get_backend_module(
    supervisor: &Supervisor,
    runner: symbol_table::GlobalSymbol,
    is_det: bool,
    backend: Backend,
) -> sync::DArc<wasmtime::Module> {
    supervisor
        .get_wasm_module(
            bytes::Bytes::from_static(EMPTY_WASM),
            runner,
            MODULE_PATH,
            is_det,
            backend,
        )
        .await
        .unwrap()
}

async fn get_module(
    supervisor: &Supervisor,
    runner: symbol_table::GlobalSymbol,
    is_det: bool,
) -> sync::DArc<wasmtime::Module> {
    get_backend_module(supervisor, runner, is_det, Backend::Cranelift).await
}

fn assert_validation_error(error: wasmtime::Error) {
    assert!(
        matches!(rt::errors::unwrap_vm_errors(error.into()).unwrap(),
        rt::vm::RunOk::VMError(code, _) if code == public_abi::VmError::invalid_contract().wasm().validating())
    );
}

async fn assert_compiler_failure_is_internal(det_compiler: bool, nondet_compiler: bool) {
    let fixture = fixture(det_compiler, nondet_compiler).await;
    let supervisor = &fixture.context.data.supervisor;
    let failing_mode = !det_compiler;
    Supervisor::validate_wasm(supervisor.engines.get(failing_mode), EMPTY_WASM).unwrap();
    let error = compile(supervisor, EMPTY_WASM, failing_mode)
        .await
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("compiler"), "{error:#}");
    assert!(rt::errors::unwrap_vm_errors(error.into()).is_err());
    assert!(
        compile(supervisor, EMPTY_WASM, !failing_mode).await.is_ok(),
        "the other mode must not need the broken compiler"
    );
}

async fn assert_missing_precompiled_mode_is_compiled(precompiled_is_det: bool) {
    let (registry, runner) = registered_runner();
    let fixture = EmissionTestContext::with_registry(&registry, LINE_FORK);
    let supervisor = &fixture.context.data.supervisor;
    precompile(supervisor, runner, precompiled_is_det);

    for is_det in [true, false] {
        get_module(supervisor, runner, is_det).await;
        let precompiled = is_det == precompiled_is_det;
        assert_eq!(
            module_metric(supervisor, is_det, "precompile_hits"),
            u64::from(precompiled),
            "{} precompile hits",
            mode_name(is_det)
        );
        assert_eq!(
            module_metric(supervisor, is_det, "compiled_modules"),
            u64::from(!precompiled),
            "{} compiled modules",
            mode_name(is_det)
        );
    }
    fixture.shutdown().await;
}

#[tokio::test]
async fn deterministic_compiler_failure_is_internal() {
    assert_compiler_failure_is_internal(false, true).await;
}

#[tokio::test]
async fn nondeterministic_compiler_failure_is_internal() {
    assert_compiler_failure_is_internal(true, false).await;
}

#[tokio::test]
async fn invalid_wasm_remains_a_validation_vm_error() {
    let fixture = fixture(true, true).await;
    let supervisor = &fixture.context.data.supervisor;
    for is_det in [true, false] {
        assert_validation_error(compile(supervisor, b"invalid", is_det).await.err().unwrap());
        assert!(compile(supervisor, EMPTY_WASM, is_det).await.is_ok());
    }
}

#[tokio::test]
async fn each_mode_validates_against_its_own_engine_features() {
    let fixture = fixture_with_engines(DetNondet {
        det: engine(|c| {
            c.wasm_features(wasmparser::WasmFeatures::MULTI_VALUE, false);
        }),
        non_det: engine(|c| {
            c.wasm_features(wasmparser::WasmFeatures::MULTI_VALUE, true);
        }),
    })
    .await;
    let supervisor = &fixture.context.data.supervisor;

    assert_validation_error(
        compile(supervisor, MULTI_VALUE_WASM, true)
            .await
            .err()
            .unwrap(),
    );
    compile(supervisor, MULTI_VALUE_WASM, false).await.unwrap();
}

#[tokio::test]
async fn modules_are_compiled_lazily_and_cached_per_mode() {
    let fixture = EmissionTestContext::new(u32::MAX, 100);
    let supervisor = &fixture.context.data.supervisor;
    let runner = symbol_table::GlobalSymbol::from("test:runner");
    let compiled = |is_det| module_metric(supervisor, is_det, "compiled_modules");

    let det = get_module(supervisor, runner, true).await;
    assert!(wasmtime::Engine::same(
        det.engine(),
        &supervisor.engines.det
    ));
    assert_eq!((compiled(true), compiled(false)), (1, 0));

    get_module(supervisor, runner, true).await;
    assert_eq!((compiled(true), compiled(false)), (1, 0));

    let non_det = get_module(supervisor, runner, false).await;
    assert!(wasmtime::Engine::same(
        non_det.engine(),
        &supervisor.engines.non_det
    ));
    assert_eq!((compiled(true), compiled(false)), (1, 1));
    fixture.shutdown().await;
}

#[tokio::test]
async fn missing_nondet_precompiled_module_compiles_only_nondet() {
    assert_missing_precompiled_mode_is_compiled(true).await;
}

#[tokio::test]
async fn missing_det_precompiled_module_compiles_only_det() {
    assert_missing_precompiled_mode_is_compiled(false).await;
}

#[tokio::test]
async fn corrupt_precompiled_module_recompiles_only_its_mode() {
    let (registry, runner) = registered_runner();
    let fixture = EmissionTestContext::with_registry(&registry, LINE_FORK);
    let supervisor = &fixture.context.data.supervisor;
    write_precompiled(supervisor, runner, true, b"not a module");
    let compiled = |is_det| module_metric(supervisor, is_det, "compiled_modules");

    get_module(supervisor, runner, true).await;
    assert_eq!((compiled(true), compiled(false)), (1, 0));
    assert_eq!(module_metric(supervisor, true, "precompile_hits"), 0);
    fixture.shutdown().await;
}

#[tokio::test]
async fn winch_modules_skip_precompiled_and_are_cached_apart() {
    let (registry, runner) = registered_runner();
    let fixture = EmissionTestContext::with_registry(&registry, LINE_FORK);
    let supervisor = &fixture.context.data.supervisor;
    let winch_engines = supervisor.winch_engines.as_ref().unwrap();
    precompile(supervisor, runner, true);
    let hits = || module_metric(supervisor, true, "precompile_hits");
    let compiled = || module_metric(supervisor, true, "compiled_modules");

    let winch = get_backend_module(supervisor, runner, true, Backend::Winch).await;
    assert!(wasmtime::Engine::same(winch.engine(), &winch_engines.det));
    assert_eq!((hits(), compiled()), (0, 1));

    let cranelift = get_module(supervisor, runner, true).await;
    assert!(wasmtime::Engine::same(
        cranelift.engine(),
        &supervisor.engines.det
    ));
    assert_eq!((hits(), compiled()), (1, 1));

    let winch_again = get_backend_module(supervisor, runner, true, Backend::Winch).await;
    assert!(wasmtime::Engine::same(
        winch_again.engine(),
        &winch_engines.det
    ));
    assert_eq!((hits(), compiled()), (1, 1));
    fixture.shutdown().await;
}

// -- user wasm: shape caps and compile charge --

/// One `() -> ()` function whose code section payload is 4 bytes
const ONE_FUNCTION_WASM: &[u8] =
    b"\0asm\x01\0\0\0\x01\x04\x01\x60\x00\x00\x03\x02\x01\x00\x0a\x04\x01\x02\x00\x0b";

fn one_function_charge() -> u32 {
    memory_limiter_consts::WASM_COMPILE_BYTE * 4 + memory_limiter_consts::WASM_COMPILE_FUNCTION
}

/// One function with one i32 local more than `wasm_limits::FUNCTION_VARS`
fn over_vars_wasm() -> &'static [u8] {
    let mut body = vec![0x01];
    let mut locals = wasm_limits::FUNCTION_VARS + 1;
    loop {
        let byte = (locals & 0x7f) as u8;
        locals >>= 7;
        if locals == 0 {
            body.push(byte);
            break;
        }
        body.push(byte | 0x80);
    }
    body.extend([0x7f, 0x0b]);
    let mut wasm = b"\0asm\x01\0\0\0\x01\x04\x01\x60\x00\x00\x03\x02\x01\x00\x0a".to_vec();
    wasm.extend([u8::try_from(body.len() + 2).unwrap(), 0x01]);
    wasm.push(u8::try_from(body.len()).unwrap());
    wasm.extend(body);
    Vec::leak(wasm)
}

fn user_runner() -> symbol_table::GlobalSymbol {
    symbol_table::GlobalSymbol::from("custom:runner")
}

async fn load_with(
    supervisor: &Supervisor,
    wasm: &'static [u8],
    runner: symbol_table::GlobalSymbol,
    is_det: bool,
    limiter: &rt::memlimiter::Limiter,
) -> anyhow::Result<sync::DArc<wasmtime::Module>> {
    // A VM with user wasm runs on Winch, the caps and the charge are the same
    // on both backends
    supervisor
        .instantiable_module(
            bytes::Bytes::from_static(wasm),
            runner,
            MODULE_PATH,
            is_det,
            Backend::Winch,
            limiter,
        )
        .await
}

fn assert_vm_error(error: anyhow::Error, code: public_abi::VmError) {
    match rt::errors::unwrap_vm_errors(error.into()).unwrap() {
        rt::vm::RunOk::VMError(actual, _) => assert_eq!(actual, code),
        other => panic!("expected {code:?}, got {other:?}"),
    }
}

fn charged(limiter: &rt::memlimiter::Limiter) -> u32 {
    u32::MAX - limiter.get_remaining_memory()
}

#[tokio::test]
async fn user_module_is_charged_on_every_instantiation() {
    let fixture = EmissionTestContext::new(u32::MAX, 100);
    let supervisor = &fixture.context.data.supervisor;
    for is_det in [true, false] {
        for instantiation in 1..=2 {
            let limiter = rt::memlimiter::Limiter::new();
            load_with(
                supervisor,
                ONE_FUNCTION_WASM,
                user_runner(),
                is_det,
                &limiter,
            )
            .await
            .unwrap();
            assert_eq!(
                charged(&limiter),
                one_function_charge(),
                "{} instantiation {instantiation}",
                mode_name(is_det)
            );
        }
        assert_eq!(module_metric(supervisor, is_det, "compiled_modules"), 1);
    }
    fixture.shutdown().await;
}

#[tokio::test]
async fn short_budget_is_out_of_memory_before_compiling() {
    let fixture = EmissionTestContext::new(u32::MAX, 100);
    let supervisor = &fixture.context.data.supervisor;
    let limiter = rt::memlimiter::Limiter::with_limit(one_function_charge() - 1);
    let error = load_with(supervisor, ONE_FUNCTION_WASM, user_runner(), true, &limiter)
        .await
        .err()
        .unwrap();
    assert_vm_error(error, public_abi::VmError::out_of().memory().val());
    assert_eq!(limiter.get_remaining_memory(), one_function_charge() - 1);
    assert_eq!(module_metric(supervisor, true, "compiled_modules"), 0);

    let limiter = rt::memlimiter::Limiter::with_limit(one_function_charge());
    load_with(supervisor, ONE_FUNCTION_WASM, user_runner(), true, &limiter)
        .await
        .unwrap();
    assert_eq!(limiter.get_remaining_memory(), 0);
    fixture.shutdown().await;
}

#[tokio::test]
async fn cached_user_module_still_pays_and_still_meets_the_caps() {
    let fixture = EmissionTestContext::new(u32::MAX, 100);
    let supervisor = &fixture.context.data.supervisor;
    let limiter = rt::memlimiter::Limiter::new();
    load_with(supervisor, ONE_FUNCTION_WASM, user_runner(), true, &limiter)
        .await
        .unwrap();

    let short = rt::memlimiter::Limiter::with_limit(one_function_charge() - 1);
    let error = load_with(supervisor, ONE_FUNCTION_WASM, user_runner(), true, &short)
        .await
        .err()
        .unwrap();
    assert_vm_error(error, public_abi::VmError::out_of().memory().val());
    assert_eq!(module_metric(supervisor, true, "compiled_modules"), 1);
    fixture.shutdown().await;
}

#[tokio::test]
async fn over_cap_user_module_is_rejected_uncharged() {
    let fixture = EmissionTestContext::new(u32::MAX, 100);
    let supervisor = &fixture.context.data.supervisor;
    let limiter = rt::memlimiter::Limiter::new();
    let error = load_with(supervisor, over_vars_wasm(), user_runner(), true, &limiter)
        .await
        .err()
        .unwrap();
    assert_vm_error(
        error,
        public_abi::VmError::invalid_contract().wasm().validating(),
    );
    assert_eq!(charged(&limiter), 0);
    assert_eq!(module_metric(supervisor, true, "compiled_modules"), 0);
    fixture.shutdown().await;
}

#[tokio::test]
async fn registry_module_is_neither_capped_nor_charged() {
    let (registry, runner) = registered_runner();
    let fixture = EmissionTestContext::with_registry(&registry, LINE_FORK);
    let supervisor = &fixture.context.data.supervisor;
    let limiter = rt::memlimiter::Limiter::new();
    load_with(supervisor, over_vars_wasm(), runner, true, &limiter)
        .await
        .unwrap();
    load_with(supervisor, ONE_FUNCTION_WASM, runner, false, &limiter)
        .await
        .unwrap();
    assert_eq!(charged(&limiter), 0);
    fixture.shutdown().await;
}

#[tokio::test]
async fn unregistered_builtin_and_chain_runners_are_user_wasm() {
    let fixture = EmissionTestContext::new(u32::MAX, 100);
    let supervisor = &fixture.context.data.supervisor;
    let chain = runners::Id::Chain {
        address: calldata::Address::zero(),
        on: runners::ChainState::Decided,
        slot: crate::SlotID::ZERO,
    }
    .canonical();
    for runner in [symbol_table::GlobalSymbol::from("test:runner"), chain] {
        let limiter = rt::memlimiter::Limiter::new();
        load_with(supervisor, ONE_FUNCTION_WASM, runner, true, &limiter)
            .await
            .unwrap();
        assert_eq!(charged(&limiter), one_function_charge(), "{runner}");
    }
    fixture.shutdown().await;
}
