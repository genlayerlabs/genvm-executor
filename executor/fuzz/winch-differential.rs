//! Compiles a wasm-smith module with Cranelift and with Winch under GenVM's
//! engine configs, runs every export in both modes and requires identical
//! outcomes. Non-deterministic mode may differ only in NaN payloads, see
//! [`value`].

use genvm::rt::{supervisor, DetNondet};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

struct Engines {
    cranelift: DetNondet<wasmtime::Engine>,
    winch: DetNondet<wasmtime::Engine>,
}

static ENGINES: LazyLock<Engines> = LazyLock::new(|| {
    let no_cache = |config: &mut wasmtime::Config| {
        config.cache(None);
        Ok(())
    };
    Engines {
        cranelift: supervisor::create_engines(no_cache).unwrap(),
        winch: supervisor::create_winch_engines(|config| {
            config.cache(None);
            // Exercises the AVX-only paths of an x86_64 host without AVX2
            if std::env::var_os(WINCH_WITHOUT_AVX2).is_some() {
                // SAFETY: it only takes away an extension the host has
                unsafe {
                    config.cranelift_flag_set("has_avx2", "false");
                }
            }
            Ok(())
        })
        .unwrap(),
    }
});

const WINCH_WITHOUT_AVX2: &str = "GENVM_FUZZ_WINCH_WITHOUT_AVX2";

/// Winch must stay linear on any module, including large multi-value block
/// types that make Cranelift's SSA builder quadratic
const WINCH_COMPILE_BUDGET: Duration = Duration::from_secs(5);

fn smith_config(u: &mut arbitrary::Unstructured) -> arbitrary::Result<wasm_smith::Config> {
    use wasmparser::WasmFeatures as F;
    let pinned = |feature| supervisor::WASM_FEATURES.contains(feature);
    let mut config = wasm_smith::Config {
        max_imports: 0,
        max_memories: if pinned(F::MULTI_MEMORY) { 2 } else { 1 },
        max_tables: 2,
        max_memory32_bytes: 16 << 16,
        max_table_elements: 1000,
        max_funcs: 20,
        max_instructions: 1000,
        saturating_float_to_int_enabled: pinned(F::SATURATING_FLOAT_TO_INT),
        sign_extension_ops_enabled: pinned(F::SIGN_EXTENSION),
        reference_types_enabled: pinned(F::REFERENCE_TYPES),
        multi_value_enabled: pinned(F::MULTI_VALUE),
        bulk_memory_enabled: pinned(F::BULK_MEMORY),
        simd_enabled: pinned(F::SIMD),
        relaxed_simd_enabled: pinned(F::RELAXED_SIMD),
        tail_call_enabled: pinned(F::TAIL_CALL),
        extended_const_enabled: pinned(F::EXTENDED_CONST),
        memory64_enabled: pinned(F::MEMORY64),
        threads_enabled: pinned(F::THREADS),
        shared_everything_threads_enabled: pinned(F::SHARED_EVERYTHING_THREADS),
        exceptions_enabled: pinned(F::EXCEPTIONS),
        gc_enabled: pinned(F::GC),
        custom_page_sizes_enabled: pinned(F::CUSTOM_PAGE_SIZES),
        wide_arithmetic_enabled: pinned(F::WIDE_ARITHMETIC),
        custom_descriptors_enabled: pinned(F::CUSTOM_DESCRIPTORS),
        export_everything: true,
        canonicalize_nans: false,
        ..Default::default()
    };
    // Generates exactly what the engines accept; `GC_TYPES` is part of
    // wasm-smith's baseline but the gc proposal stays off
    assert_eq!(
        config.features().difference(F::GC_TYPES),
        supervisor::WASM_FEATURES
    );
    // The C6 shape: few functions with very wide block types
    if u.arbitrary::<u8>()? < 16 {
        config.max_type_size = 100_000;
        config.max_values = 2000;
        config.max_nesting_depth = 50;
        config.max_instructions = 5000;
    }
    Ok(config)
}

#[derive(Debug, PartialEq)]
enum Value {
    I32(i32),
    I64(i64),
    F32(u32),
    F64(u64),
    V128(u128),
    Ref(bool),
}

/// Masks NaN payloads in non-deterministic mode: there the backends may pick
/// different ones, which is accepted because non-deterministic outputs are
/// judged by the equivalence principle, never compared bit for bit
fn value(v: &wasmtime::Val, det: bool) -> Value {
    let canon_f32 = |bits: u32| {
        if !det && f32::from_bits(bits).is_nan() {
            0x7fc0_0000
        } else {
            bits
        }
    };
    let canon_f64 = |bits: u64| {
        if !det && f64::from_bits(bits).is_nan() {
            0x7ff8_0000_0000_0000
        } else {
            bits
        }
    };
    match v {
        wasmtime::Val::I32(x) => Value::I32(*x),
        wasmtime::Val::I64(x) => Value::I64(*x),
        wasmtime::Val::F32(x) => Value::F32(canon_f32(*x)),
        wasmtime::Val::F64(x) => Value::F64(canon_f64(*x)),
        // Lane shapes are unknown, so NaN lanes cannot be told apart from data
        wasmtime::Val::V128(x) if det => Value::V128(x.as_u128()),
        wasmtime::Val::V128(_) => Value::V128(0),
        wasmtime::Val::FuncRef(f) => Value::Ref(f.is_some()),
        wasmtime::Val::ExternRef(r) => Value::Ref(r.is_some()),
        other => Value::Ref(other.ref_().is_some_and(|r| !r.is_null())),
    }
}

fn arg(ty: &wasmtime::ValType) -> Option<wasmtime::Val> {
    Some(match ty {
        wasmtime::ValType::I32 => wasmtime::Val::I32(1),
        wasmtime::ValType::I64 => wasmtime::Val::I64(2),
        wasmtime::ValType::F32 => wasmtime::Val::F32(1.5f32.to_bits()),
        wasmtime::ValType::F64 => wasmtime::Val::F64(2.5f64.to_bits()),
        wasmtime::ValType::V128 => wasmtime::Val::V128(0x0102_0304_0506_0708u128.into()),
        wasmtime::ValType::Ref(r) if r.is_nullable() => wasmtime::Val::null_ref(r.heap_type()),
        wasmtime::ValType::Ref(_) => return None,
    })
}

#[derive(Debug, PartialEq)]
enum Called {
    Returned(Vec<Value>),
    Trapped(wasmtime::Trap, Vec<u32>),
    Skipped,
}

fn called(res: wasmtime::Result<Vec<Value>>) -> Called {
    match res {
        Ok(values) => Called::Returned(values),
        Err(e) => {
            let trap = *e
                .downcast_ref::<wasmtime::Trap>()
                .unwrap_or_else(|| panic!("not a trap: {e:?}"));
            let frames = e
                .downcast_ref::<wasmtime::WasmBacktrace>()
                .map(|bt| bt.frames().iter().map(|f| f.func_index()).collect())
                .unwrap_or_default();
            Called::Trapped(trap, frames)
        }
    }
}

#[derive(Debug, PartialEq)]
struct Outcome {
    instantiated: Called,
    calls: Vec<(String, Called)>,
    globals: Vec<(String, Value)>,
    fingerprint: String,
}

async fn run(engine: &wasmtime::Engine, module: &wasmtime::Module, det: bool) -> Outcome {
    let mut store = wasmtime::Store::new(
        engine,
        (),
        wasmtime::GenVMCtx {
            should_quit: std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0)),
        },
    );
    let instance = match wasmtime::Instance::new_async(&mut store, module, &[]).await {
        Ok(instance) => instance,
        Err(e) => {
            return Outcome {
                instantiated: called(Err(e)),
                calls: Vec::new(),
                globals: Vec::new(),
                fingerprint: format!("{:?}", store.fingerprint().module_instances),
            };
        }
    };
    let exports: Vec<(String, wasmtime::Extern)> = instance
        .exports(&mut store)
        .map(|e| (e.name().to_owned(), e.into_extern()))
        .collect();
    let mut calls = Vec::new();
    for (name, ext) in &exports {
        let wasmtime::Extern::Func(func) = ext else {
            continue;
        };
        let ty = func.ty(&store);
        let Some(args) = ty.params().map(|p| arg(&p)).collect::<Option<Vec<_>>>() else {
            calls.push((name.clone(), Called::Skipped));
            continue;
        };
        let mut results = vec![wasmtime::Val::I32(0); ty.results().len()];
        let res = func
            .call_async(&mut store, &args, &mut results)
            .await
            .map(|()| results.iter().map(|v| value(v, det)).collect());
        calls.push((name.clone(), called(res)));
    }
    let globals = exports
        .iter()
        .filter_map(|(name, ext)| match ext {
            wasmtime::Extern::Global(g) => {
                let v = g.get(&mut store);
                Some((name.clone(), value(&v, det)))
            }
            _ => None,
        })
        .collect();
    Outcome {
        instantiated: Called::Returned(Vec::new()),
        calls,
        globals,
        fingerprint: format!("{:?}", store.fingerprint().module_instances),
    }
}

fn check(data: &[u8], rt: &tokio::runtime::Runtime) {
    let mut u = arbitrary::Unstructured::new(data);
    let Ok(config) = smith_config(&mut u) else {
        return;
    };
    let Ok(mut module) = wasm_smith::Module::new(config, &mut u) else {
        return;
    };
    if module.ensure_termination(10_000).is_err() {
        return;
    }
    let wasm = module.to_bytes();

    for det in [true, false] {
        let start = Instant::now();
        let winch = wasmtime::Module::new(ENGINES.winch.get(det), &wasm);
        let winch_time = start.elapsed();
        assert!(
            winch_time < WINCH_COMPILE_BUDGET,
            "Winch took {winch_time:?} to compile"
        );
        let cranelift = wasmtime::Module::new(ENGINES.cranelift.get(det), &wasm);
        let (cranelift, winch) = match (cranelift, winch) {
            (Ok(c), Ok(w)) => (c, w),
            (Err(_), Err(_)) => continue,
            (c, w) => panic!("det = {det}: Cranelift {:?}, Winch {:?}", c.err(), w.err()),
        };
        let (c, w) = rt.block_on(async {
            (
                run(ENGINES.cranelift.get(det), &cranelift, det).await,
                run(ENGINES.winch.get(det), &winch, det).await,
            )
        });
        assert_eq!(c, w, "det = {det}");
    }
}

fn main() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    afl::fuzz!(|data: &[u8]| {
        check(data, &rt);
    });
}
