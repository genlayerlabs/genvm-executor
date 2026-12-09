use super::super::*;
use crate::wasi::genlayer_sdk::tests::EmissionTestContext;
use genvm_common::internal_constants::wasm_limits;

const EMPTY_WASM: &[u8] = b"\0asm\x01\0\0\0";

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
    precompile_for(supervisor, runner, is_det, Backend::Cranelift);
}

fn precompile_for(
    supervisor: &Supervisor,
    runner: symbol_table::GlobalSymbol,
    is_det: bool,
    backend: Backend,
) {
    let serialized = supervisor
        .engines_for(backend)
        .get(is_det)
        .precompile_module(EMPTY_WASM)
        .unwrap();
    write_precompiled_for(supervisor, runner, is_det, backend, &serialized);
}

fn write_precompiled(
    supervisor: &Supervisor,
    runner: symbol_table::GlobalSymbol,
    is_det: bool,
    contents: &[u8],
) {
    write_precompiled_for(supervisor, runner, is_det, Backend::Cranelift, contents);
}

fn write_precompiled_for(
    supervisor: &Supervisor,
    runner: symbol_table::GlobalSymbol,
    is_det: bool,
    backend: Backend,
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
    path.set_extension(crate::caching::precompiled_suffix(backend, is_det));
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
    Supervisor::validate_wasm(EMPTY_WASM).unwrap();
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

#[test]
fn every_engine_has_the_pinned_features() {
    let no_cache = |c: &mut wasmtime::Config| {
        c.cache(None);
        Ok(())
    };
    let cranelift = create_engines(no_cache).unwrap();
    let winch = create_winch_engines(no_cache).unwrap();
    for (name, engine) in [
        ("cranelift det", &cranelift.det),
        ("cranelift non-det", &cranelift.non_det),
        ("winch det", &winch.det),
        ("winch non-det", &winch.non_det),
    ] {
        assert_eq!(engine.wasm_features(), WASM_FEATURES, "{name}");
    }
}

/// `(call_ref $t (ref.func $f))`: typed function references are not accepted
const CALL_REF_WAT: &str = r#"(module
  (type $t (func (result i32)))
  (func $f (type $t) (i32.const 7))
  (elem declare func $f)
  (func (export "run") (result i32)
    (call_ref $t (ref.func $f))))"#;

#[tokio::test]
async fn out_of_spec_proposal_is_a_validation_error_on_both_backends() {
    let fixture = EmissionTestContext::new(u32::MAX, 100);
    let supervisor = &fixture.context.data.supervisor;
    let wasm = bytes::Bytes::from(wat::parse_str(CALL_REF_WAT).unwrap());
    for backend in [Backend::Cranelift, Backend::Winch] {
        for is_det in [true, false] {
            let error = supervisor
                .compile_wasm(wasm.clone(), MODULE_PATH, is_det, backend)
                .await
                .err()
                .unwrap_or_else(|| panic!("{backend:?} det={is_det} accepted call_ref"));
            assert_validation_error(error);
        }
    }
    fixture.shutdown().await;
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
async fn winch_ignores_cranelift_artifacts_and_is_cached_apart() {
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

#[tokio::test]
async fn winch_loads_its_own_precompiled_artifact_per_mode() {
    let (registry, runner) = registered_runner();
    let fixture = EmissionTestContext::with_registry(&registry, LINE_FORK);
    let supervisor = &fixture.context.data.supervisor;
    let winch_engines = supervisor.winch_engines.as_ref().unwrap();
    precompile_for(supervisor, runner, true, Backend::Winch);

    let det = get_backend_module(supervisor, runner, true, Backend::Winch).await;
    assert!(wasmtime::Engine::same(det.engine(), &winch_engines.det));
    get_backend_module(supervisor, runner, false, Backend::Winch).await;
    for (is_det, precompiled) in [(true, 1), (false, 0)] {
        assert_eq!(
            module_metric(supervisor, is_det, "precompile_hits"),
            precompiled,
            "{}",
            mode_name(is_det)
        );
        assert_eq!(
            module_metric(supervisor, is_det, "compiled_modules"),
            1 - precompiled,
            "{}",
            mode_name(is_det)
        );
    }

    // Cranelift does not take the Winch artifact either
    get_module(supervisor, runner, true).await;
    assert_eq!(module_metric(supervisor, true, "compiled_modules"), 1);
    fixture.shutdown().await;
}

#[tokio::test]
async fn winch_artifact_of_an_unlisted_runner_is_never_loaded() {
    let fixture = EmissionTestContext::new(u32::MAX, 100);
    let supervisor = &fixture.context.data.supervisor;
    let custom = runners::Id::Custom {
        hash: Bytes32Hash::from_bytes([7; 32]),
    }
    .canonical();
    precompile_for(supervisor, custom, true, Backend::Winch);

    get_backend_module(supervisor, custom, true, Backend::Winch).await;
    assert_eq!(module_metric(supervisor, true, "precompile_hits"), 0);
    assert_eq!(module_metric(supervisor, true, "compiled_modules"), 1);
    fixture.shutdown().await;
}

#[tokio::test]
async fn corrupt_winch_artifact_recompiles() {
    let (registry, runner) = registered_runner();
    let fixture = EmissionTestContext::with_registry(&registry, LINE_FORK);
    let supervisor = &fixture.context.data.supervisor;
    write_precompiled_for(supervisor, runner, true, Backend::Winch, b"not a module");

    get_backend_module(supervisor, runner, true, Backend::Winch).await;
    assert_eq!(module_metric(supervisor, true, "precompile_hits"), 0);
    assert_eq!(module_metric(supervisor, true, "compiled_modules"), 1);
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

// -- backend choice --

fn runner_hash(n: u8) -> Bytes32Hash {
    Bytes32Hash::from_bytes([n; 32])
}

/// `py-test:<hash 1>` and `softfloat-test:<hash 2>` are in `all.json`
fn two_registry_runners() -> EmissionTestContext {
    let entry = |name: &str, n: u8| {
        let hash = runner_hash(n).to_gvm32();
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

fn registry_id(name: &str, n: u8) -> symbol_table::GlobalSymbol {
    runners::Id::Builtin {
        name: symbol_table::GlobalSymbol::from(name),
        hash: runner_hash(n),
    }
    .canonical()
}

fn custom_id() -> symbol_table::GlobalSymbol {
    runners::Id::Custom {
        hash: runner_hash(3),
    }
    .canonical()
}

fn chain_id() -> symbol_table::GlobalSymbol {
    runners::Id::Chain {
        address: calldata::Address::zero(),
        on: runners::ChainState::Decided,
        slot: crate::SlotID::ZERO,
    }
    .canonical()
}

fn backend(supervisor: &Supervisor, modules: &[symbol_table::GlobalSymbol]) -> Backend {
    supervisor.backend_for(modules.iter().copied())
}

/// The fixture's supervisor, stopped so that its fields can be changed
async fn stopped(fixture: &mut EmissionTestContext) -> &mut Supervisor {
    await_nondet_vms(&fixture.context.data.supervisor)
        .await
        .unwrap();
    Arc::get_mut(&mut fixture.context.data.supervisor)
        .expect("stopped supervisor has no worker references")
}

#[tokio::test]
async fn registry_modules_only_run_on_cranelift() {
    let fixture = two_registry_runners();
    let supervisor = &fixture.context.data.supervisor;
    let python = registry_id("py-test", 1);
    let softfloat = registry_id("softfloat-test", 2);
    assert_eq!(backend(supervisor, &[python]), Backend::Cranelift);
    assert_eq!(
        backend(supervisor, &[softfloat, python]),
        Backend::Cranelift
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn any_user_module_moves_the_whole_vm_to_winch() {
    let fixture = two_registry_runners();
    let supervisor = &fixture.context.data.supervisor;
    let python = registry_id("py-test", 1);
    let softfloat = registry_id("softfloat-test", 2);
    for modules in [
        vec![custom_id()],
        vec![chain_id()],
        vec![softfloat, custom_id()],
        vec![custom_id(), python],
        vec![softfloat, chain_id(), python],
    ] {
        assert_eq!(backend(supervisor, &modules), Backend::Winch, "{modules:?}");
    }
    fixture.shutdown().await;
}

#[tokio::test]
async fn registry_name_with_an_unlisted_hash_is_user_wasm() {
    let fixture = two_registry_runners();
    let supervisor = &fixture.context.data.supervisor;
    assert_eq!(
        backend(supervisor, &[registry_id("py-test", 9)]),
        Backend::Winch
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn forced_winch_takes_registry_modules_too() {
    let mut fixture = two_registry_runners();
    let supervisor = stopped(&mut fixture).await;
    supervisor.force_backend = Some(Backend::Winch);
    assert_eq!(
        backend(supervisor, &[registry_id("py-test", 1)]),
        Backend::Winch
    );
}

#[tokio::test]
async fn forced_cranelift_takes_user_modules_too() {
    let mut fixture = two_registry_runners();
    let supervisor = stopped(&mut fixture).await;
    supervisor.force_backend = Some(Backend::Cranelift);
    assert_eq!(
        backend(supervisor, &[custom_id(), registry_id("py-test", 1)]),
        Backend::Cranelift
    );
}

#[tokio::test]
async fn forced_cranelift_needs_no_winch() {
    let mut fixture = two_registry_runners();
    let supervisor = stopped(&mut fixture).await;
    supervisor.winch_engines = None;
    supervisor.force_backend = Some(Backend::Cranelift);
    assert_eq!(backend(supervisor, &[custom_id()]), Backend::Cranelift);
}

#[tokio::test]
async fn host_without_winch_runs_everything_on_cranelift() {
    let mut fixture = two_registry_runners();
    let supervisor = stopped(&mut fixture).await;
    supervisor.winch_engines = None;
    assert_eq!(backend(supervisor, &[custom_id()]), Backend::Cranelift);
}

// -- Winch engines per host --

fn failing_winch_engines() -> anyhow::Result<DetNondet<wasmtime::Engine>> {
    anyhow::bail!("broken Winch config")
}

#[test]
fn host_without_winch_falls_back_without_creating_engines() {
    for force_backend in [None, Some(Backend::Cranelift)] {
        let engines = winch_engines_for_host(false, force_backend, || {
            panic!("engines created on a host that cannot run Winch")
        })
        .unwrap();
        assert!(engines.is_none(), "{force_backend:?}");
    }
}

#[test]
fn forced_winch_on_a_host_without_it_fails_startup() {
    let error = winch_engines_for_host(false, Some(Backend::Winch), failing_winch_engines)
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("forced"), "{error:#}");
}

#[test]
fn winch_engine_failure_on_a_capable_host_fails_startup() {
    for force_backend in [None, Some(Backend::Cranelift), Some(Backend::Winch)] {
        let error = winch_engines_for_host(true, force_backend, failing_winch_engines)
            .err()
            .unwrap_or_else(|| panic!("{force_backend:?} fell back"));
        assert!(
            format!("{error:#}").contains("broken Winch config"),
            "{error:#}"
        );
    }
}

// -- value-slot limit --

/// One function whose operand stack alone needs `extra` slots past the limit
fn value_slots_wasm(extra: isize) -> bytes::Bytes {
    slots_wasm_with(0, 0, "", extra)
}

/// `params` and `locals` count as slots too; `prefix` runs before the pushes
fn slots_wasm_with(params: usize, locals: usize, prefix: &str, extra: isize) -> bytes::Bytes {
    let depth = usize::try_from(top_limits::WASM_STACK_VALUE_SLOTS)
        .unwrap()
        .checked_add_signed(extra)
        .unwrap()
        - params
        - locals;
    let wat = format!(
        "(module (func (export \"f\") {} {} {prefix} {} {}))",
        "(param i32)".repeat(params),
        "(local i32)".repeat(locals),
        "(i32.const 0)".repeat(depth),
        "(drop)".repeat(depth)
    );
    bytes::Bytes::from(wat::parse_str(wat).unwrap())
}

async fn compiles_on_every_engine(supervisor: &Supervisor, wasm: bytes::Bytes) -> bool {
    let mut verdicts = Vec::new();
    for backend in [Backend::Cranelift, Backend::Winch] {
        for is_det in [true, false] {
            match supervisor
                .compile_wasm(wasm.clone(), MODULE_PATH, is_det, backend)
                .await
            {
                Ok(_) => verdicts.push(true),
                Err(error) => {
                    assert_validation_error(error);
                    verdicts.push(false);
                }
            }
        }
    }
    assert!(
        verdicts.iter().all(|&v| v == verdicts[0]),
        "engines disagree: {verdicts:?}"
    );
    verdicts[0]
}

#[tokio::test]
async fn params_and_locals_count_toward_the_value_slot_limit() {
    let fixture = EmissionTestContext::new(u32::MAX, 100);
    let supervisor = &fixture.context.data.supervisor;
    assert!(compiles_on_every_engine(supervisor, slots_wasm_with(3, 5, "", 0)).await);
    assert!(!compiles_on_every_engine(supervisor, slots_wasm_with(3, 5, "", 1)).await);
    fixture.shutdown().await;
}

#[tokio::test]
async fn forbidden_float_op_does_not_change_the_value_slot_verdict() {
    let fixture = EmissionTestContext::new(u32::MAX, 100);
    let supervisor = &fixture.context.data.supervisor;
    // Deterministic mode traps here, so it never reaches the pushes after it
    let float_op = "(drop (f32.add (f32.const 1) (f32.const 2)))";
    assert!(compiles_on_every_engine(supervisor, slots_wasm_with(0, 0, float_op, 0)).await);
    assert!(!compiles_on_every_engine(supervisor, slots_wasm_with(0, 0, float_op, 1)).await);
    fixture.shutdown().await;
}

#[tokio::test]
async fn function_over_the_value_slot_limit_is_a_validation_error() {
    let (registry, registered) = registered_runner();
    let fixture = EmissionTestContext::with_registry(&registry, LINE_FORK);
    let supervisor = &fixture.context.data.supervisor;
    let wasm = value_slots_wasm(1);
    for backend in [Backend::Cranelift, Backend::Winch] {
        for is_det in [true, false] {
            for runner in [user_runner(), registered] {
                let error = supervisor
                    .instantiable_module(
                        wasm.clone(),
                        runner,
                        MODULE_PATH,
                        is_det,
                        backend,
                        &rt::memlimiter::Limiter::new(),
                    )
                    .await
                    .err()
                    .unwrap_or_else(|| panic!("{backend:?} det={is_det} {runner} compiled"));
                assert_vm_error(
                    error,
                    public_abi::VmError::invalid_contract().wasm().validating(),
                );
            }
        }
    }
    fixture.shutdown().await;
}

#[tokio::test]
async fn function_at_the_value_slot_limit_compiles_on_both_backends() {
    let fixture = EmissionTestContext::new(u32::MAX, 100);
    let supervisor = &fixture.context.data.supervisor;
    for backend in [Backend::Cranelift, Backend::Winch] {
        for is_det in [true, false] {
            supervisor
                .compile_wasm(value_slots_wasm(0), MODULE_PATH, is_det, backend)
                .await
                .unwrap();
        }
    }
    fixture.shutdown().await;
}
