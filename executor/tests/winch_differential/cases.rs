//! In deterministic mode a module must behave identically whether Cranelift or
//! Winch compiled it: same results, traps, backtrace function indices and
//! memory fingerprints. Non-deterministic mode may differ in the NaN payloads of
//! float operations, which is accepted, so the modules here produce no NaN.
//!
//! Each test binary that includes this module configures Winch its own way
//! through `crate::configure_winch`.

use genvm::rt::{supervisor, DetNondet};

struct Engines {
    cranelift: DetNondet<wasmtime::Engine>,
    winch: DetNondet<wasmtime::Engine>,
}

fn engines() -> Engines {
    let no_cache = |config: &mut wasmtime::Config| {
        config.cache(None);
        Ok(())
    };
    Engines {
        cranelift: supervisor::create_engines(no_cache).unwrap(),
        winch: supervisor::create_winch_engines(|config| {
            config.cache(None);
            crate::configure_winch(config);
            Ok(())
        })
        .expect("these tests need a host that runs Winch: aarch64, or x86_64 with AVX"),
    }
}

#[derive(Debug, PartialEq)]
struct Outcome {
    results: Option<Vec<i32>>,
    trap: Option<wasmtime::Trap>,
    frames: Vec<u32>,
    depth: Option<i32>,
    fingerprint: String,
}

async fn run(engine: &wasmtime::Engine, wasm: &[u8], arg: i32) -> Outcome {
    let module = wasmtime::Module::new(engine, wasm).unwrap();
    let mut store = wasmtime::Store::new(
        engine,
        (),
        wasmtime::GenVMCtx {
            should_quit: std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0)),
        },
    );
    let instance = wasmtime::Instance::new_async(&mut store, &module, &[])
        .await
        .unwrap();
    let func = instance.get_func(&mut store, "run").unwrap();
    let mut results = vec![wasmtime::Val::I32(0); func.ty(&store).results().len()];
    let called = func
        .call_async(&mut store, &[wasmtime::Val::I32(arg)], &mut results)
        .await;

    let (results, trap, frames) = match called {
        Ok(()) => (
            Some(results.iter().map(|v| v.unwrap_i32()).collect()),
            None,
            Vec::new(),
        ),
        Err(e) => {
            let trap = e
                .downcast_ref::<wasmtime::Trap>()
                .copied()
                .unwrap_or_else(|| panic!("not a trap: {e:?}"));
            let frames = e
                .downcast_ref::<wasmtime::WasmBacktrace>()
                .map(|bt| bt.frames().iter().map(|f| f.func_index()).collect())
                .unwrap_or_default();
            (None, Some(trap), frames)
        }
    };
    let depth = instance
        .get_global(&mut store, "depth")
        .map(|g| g.get(&mut store).unwrap_i32());

    Outcome {
        results,
        trap,
        frames,
        depth,
        fingerprint: format!("{:?}", store.fingerprint().module_instances),
    }
}

/// Runs `wat` on both backends in both modes and requires identical outcomes.
async fn assert_same(wat: &str, arg: i32) -> DetNondet<Outcome> {
    let wasm = wat::parse_str(wat).unwrap();
    let engines = engines();
    let mut outcomes = Vec::new();
    for det in [true, false] {
        let cranelift = run(engines.cranelift.get(det), &wasm, arg).await;
        let winch = run(engines.winch.get(det), &wasm, arg).await;
        assert_eq!(cranelift, winch, "det = {det}");
        outcomes.push(cranelift);
    }
    let non_det = outcomes.pop().unwrap();
    let det = outcomes.pop().unwrap();
    DetNondet { det, non_det }
}

fn locals(ty: &str, count: usize) -> String {
    format!("(local {})", format!("{ty} ").repeat(count))
}

const STACK_OVERFLOW: wasmtime::Trap = wasmtime::Trap::StackOverflow;

// --- Semantic stack limits ---

#[tokio::test]
async fn call_depth_limit_fires_at_the_same_depth() {
    let wat = r#"
        (module
          (memory (export "mem") 1 1)
          (global $depth (export "depth") (mut i32) (i32.const 0))
          (func $run (export "run") (param i32)
            (global.set $depth (i32.add (global.get $depth) (i32.const 1)))
            (i32.store (i32.and (global.get $depth) (i32.const 0xfffc)) (global.get $depth))
            (call $run (local.get 0))))
    "#;
    let outcomes = assert_same(wat, 0).await;
    for outcome in [outcomes.det, outcomes.non_det] {
        assert_eq!(outcome.trap, Some(STACK_OVERFLOW), "{outcome:?}");
        assert_eq!(outcome.depth, Some(1024), "{outcome:?}");
    }
}

#[tokio::test]
async fn value_slot_limit_fires_at_the_same_depth() {
    let wat = format!(
        r#"
        (module
          (memory (export "mem") 1 1)
          (global $depth (export "depth") (mut i32) (i32.const 0))
          (func $run (export "run") (param i32) {}
            (global.set $depth (i32.add (global.get $depth) (i32.const 1)))
            (call $run (local.get 0))))
        "#,
        locals("i64", 2000)
    );
    let outcomes = assert_same(&wat, 0).await;
    for outcome in [outcomes.det, outcomes.non_det] {
        assert_eq!(outcome.trap, Some(STACK_OVERFLOW), "{outcome:?}");
        // 65535 slots over ~2003 per frame, far below the call-depth limit
        assert_eq!(outcome.depth, Some(32), "{outcome:?}");
    }
}

/// 100 frames of `$a` with `body`, then `$fill` frames until the value-slot
/// budget runs out. Each slot `$a` charges shifts the `$fill` depth by one
/// per ~100 slots, so a one-slot disagreement between the backends shows up
/// as a different `depth`.
fn slot_probe(body: &str) -> String {
    format!(
        r#"
        (module
          (memory (export "mem") 1 1)
          (global $depth (export "depth") (mut i32) (i32.const 0))
          (func $fill (param i32) {fill_locals}
            (global.set $depth (i32.add (global.get $depth) (i32.const 1)))
            (i32.store (i32.and (global.get $depth) (i32.const 0xfffc)) (global.get $depth))
            (call $fill (local.get 0)))
          (func $a (export "run") (param $n i32) {a_locals}
            (if (i32.eq (local.get $n) (i32.const -1))
              (then {body}))
            (if (i32.eqz (local.get $n))
              (then (call $fill (i32.const 0)))
              (else (call $a (i32.sub (local.get $n) (i32.const 1)))))))
        "#,
        fill_locals = locals("i64", 100),
        a_locals = locals("i64", 60),
    )
}

async fn assert_same_slots(body: &str) -> DetNondet<Outcome> {
    let outcomes = assert_same(&slot_probe(body), 100).await;
    for outcome in [&outcomes.det, &outcomes.non_det] {
        assert_eq!(outcome.trap, Some(STACK_OVERFLOW), "{outcome:?}");
        assert!(
            outcome.depth.is_some_and(|d| d > 100 && d < 1024 - 100),
            "the value-slot limit must fire, not the call-depth one: {outcome:?}"
        );
    }
    outcomes
}

fn pushes(count: usize) -> String {
    "(i32.const 1)".repeat(count) + &"(drop)".repeat(count)
}

#[tokio::test]
async fn slots_of_a_plain_operand_stack() {
    let short = assert_same_slots(&pushes(1)).await;
    let deep = assert_same_slots(&pushes(300)).await;
    assert_ne!(short.det.depth, deep.det.depth);
}

#[tokio::test]
async fn slots_of_if_with_parameters_and_else() {
    assert_same_slots(&format!(
        r#"
        (i32.const 1) (i32.const 2) (local.get $n)
        (if (param i32 i32) (result i32 i32)
          (then (i32.add) {} (i32.const 3))
          (else (i32.sub) (i32.const 6)))
        (drop) (drop)
        "#,
        pushes(40)
    ))
    .await;
}

#[tokio::test]
async fn slots_of_if_without_else() {
    assert_same_slots(&format!(
        r#"
        (i32.const 5) (local.get $n)
        (if (param i32) (result i32) (then {} (i32.const 1) (i32.add)))
        (drop)
        "#,
        pushes(40)
    ))
    .await;
}

#[tokio::test]
async fn slots_after_a_block_that_never_ends_reachably() {
    // Cranelift translates nothing after this `end`, so the pushes cost nothing
    assert_same_slots(&format!(
        "(block (result i32) (unreachable)) (drop) {}",
        pushes(200)
    ))
    .await;
}

#[tokio::test]
async fn slots_after_a_loop_that_only_branches_to_itself() {
    // A branch to a loop targets its header, so the code after it is dead
    assert_same_slots(&format!("(loop (br 0)) {}", pushes(200))).await;
}

#[tokio::test]
async fn slots_after_a_statically_out_of_bounds_access() {
    assert_same_slots(&format!(
        "(drop (i32.load offset=131072 (i32.const 0))) {}",
        pushes(200)
    ))
    .await;
}

#[tokio::test]
async fn slots_after_a_forbidden_float_op() {
    let outcomes = assert_same_slots(&format!(
        "(drop (f32.add (f32.const 1) (f32.const 2))) {}",
        pushes(200)
    ))
    .await;
    // Deterministic mode traps there, so it charges fewer slots
    assert_ne!(outcomes.det.depth, outcomes.non_det.depth);
}

#[tokio::test]
async fn slots_of_loops_and_branch_tables() {
    assert_same_slots(&format!(
        r#"
        (i32.const 7)
        (block $out (param i32) (result i32)
          (loop $l (param i32) (result i32)
            {} (i32.const 1)
            (br_table $out $l $out (local.get $n))))
        (drop)
        (block $b (result i32)
          (br_if $b (i32.const 2) (local.get $n))
          (drop)
          (i32.const 3))
        (drop)
        "#,
        pushes(30)
    ))
    .await;
}

#[tokio::test]
async fn native_stack_outlasts_the_value_slot_limit_with_v128_frames() {
    let wat = format!(
        r#"
        (module
          (memory (export "mem") 1 1)
          (global $depth (export "depth") (mut i32) (i32.const 0))
          (func $run (export "run") (param i32) {}
            (global.set $depth (i32.add (global.get $depth) (i32.const 1)))
            {}
            (call $run (local.get 0))
            {}))
        "#,
        locals("v128", 200),
        "(v128.const i64x2 1 2)".repeat(60),
        "(drop)".repeat(60),
    );
    let outcomes = assert_same(&wat, 0).await;
    for outcome in [outcomes.det, outcomes.non_det] {
        assert_eq!(outcome.trap, Some(STACK_OVERFLOW), "{outcome:?}");
        // 65535 slots over 1 + 200 locals and 60 vectors plus the call argument
        assert_eq!(outcome.depth, Some(65535 / 262), "{outcome:?}");
    }
}

// --- Deterministic floats ---

#[tokio::test]
async fn forbidden_float_ops_trap_only_in_deterministic_mode() {
    for op in [
        "(f32.add (f32.convert_i32_s (local.get 0)) (f32.const 0.5))",
        "(f32.convert_i32_s (i32.trunc_f64_s (f64.const 2.5)))",
        "(select (f32.const 1) (f32.const 2) (f64.lt (f64.const 1) (f64.const 2)))",
    ] {
        let wat = format!(
            r#"
            (module
              (memory (export "mem") 1 1)
              (func $helper (param i32) (result i32)
                (i32.reinterpret_f32 {op}))
              (func (export "run") (param i32) (result i32)
                (i32.store (i32.const 8) (i32.const 77))
                (call $helper (local.get 0))))
            "#
        );
        let outcomes = assert_same(&wat, 3).await;
        assert_eq!(
            outcomes.det.trap,
            Some(wasmtime::Trap::NondetInstruction),
            "{op}: {:?}",
            outcomes.det
        );
        assert_eq!(outcomes.det.frames, vec![0, 1], "{op}");
        assert!(
            outcomes.non_det.results.is_some(),
            "{op}: {:?}",
            outcomes.non_det
        );
    }
}

#[tokio::test]
async fn bit_exact_float_ops_run_in_deterministic_mode() {
    let wat = r#"
        (module
          (memory (export "mem") 1 1)
          (func (export "run") (param i32) (result i32)
            (f32.store (i32.const 0) (f32.reinterpret_i32 (local.get 0)))
            (i32.reinterpret_f32
              (f32x4.extract_lane 2
                (f32x4.replace_lane 2
                  (f32x4.splat (f32.load (i32.const 0)))
                  (f32.const -0))))))
    "#;
    let outcomes = assert_same(wat, 0x7fc0_0001).await;
    assert_eq!(outcomes.det.results, Some(vec![i32::MIN]));
    assert_eq!(outcomes.det, outcomes.non_det);
}

// --- Tail calls ---

#[tokio::test]
async fn tail_recursion_runs_in_constant_stack() {
    // Far past the call-depth limit, so every tail call must refund its frame
    let wat = r#"
        (module
          (memory (export "mem") 1 1)
          (global $depth (export "depth") (mut i32) (i32.const 0))
          (func $run (export "run") (param i32) (result i32)
            (global.set $depth (i32.add (global.get $depth) (i32.const 1)))
            (if (result i32) (local.get 0)
              (then (return_call $run (i32.sub (local.get 0) (i32.const 1))))
              (else (global.get $depth)))))
    "#;
    let outcomes = assert_same(wat, 100_000).await;
    assert_eq!(outcomes.det.results, Some(vec![100_001]));
}

#[tokio::test]
async fn tail_call_charges_the_callee_after_refunding_the_caller() {
    // `$light` frames pile up through plain calls; each one tail calls into the
    // heavy `$heavy`, so the overflow depth is set by refund-then-charge order
    let wat = format!(
        r#"
        (module
          (memory (export "mem") 1 1)
          (global $depth (export "depth") (mut i32) (i32.const 0))
          (func $heavy (param i32) {}
            (call $run (local.get 0)))
          (func $run (export "run") (param i32) {}
            (global.set $depth (i32.add (global.get $depth) (i32.const 1)))
            (return_call $heavy (local.get 0))))
        "#,
        locals("i64", 1500),
        locals("i64", 700),
    );
    let outcomes = assert_same(&wat, 0).await;
    for outcome in [outcomes.det, outcomes.non_det] {
        assert_eq!(outcome.trap, Some(STACK_OVERFLOW), "{outcome:?}");
        // Only `$heavy` frames stay live: 65535 / ~1502 slots
        assert_eq!(outcome.depth, Some(44), "{outcome:?}");
    }
}

#[tokio::test]
async fn indirect_tail_calls_match() {
    let wat = r#"
        (module
          (memory (export "mem") 1 1)
          (type $t (func (param i32) (result i32)))
          (table 2 funcref)
          (elem (i32.const 0) $even $odd)
          (func $even (type $t)
            (if (result i32) (local.get 0)
              (then (return_call_indirect (type $t)
                (i32.sub (local.get 0) (i32.const 1)) (i32.const 1)))
              (else (i32.const 1))))
          (func $odd (type $t)
            (if (result i32) (local.get 0)
              (then (return_call_indirect (type $t)
                (i32.sub (local.get 0) (i32.const 1)) (i32.const 0)))
              (else (i32.const 0))))
          (func (export "run") (param i32) (result i32)
            (return_call_indirect (type $t) (local.get 0) (i32.const 7))))
    "#;
    // Table index 7 is out of bounds: same trap and frames on both backends
    let outcomes = assert_same(wat, 50_001).await;
    assert_eq!(outcomes.det.trap, Some(wasmtime::Trap::TableOutOfBounds));

    let ok = wat.replace("(i32.const 7)", "(i32.const 0)");
    let outcomes = assert_same(&ok, 50_001).await;
    assert_eq!(outcomes.det.results, Some(vec![0]));
}

#[tokio::test]
async fn tail_calls_resize_the_stack_argument_area() {
    // 12 i64 parameters overflow the argument registers; the chain goes
    // through 1-, 12- and 3-argument callees with two results
    let many = "(param i64 i64 i64 i64 i64 i64 i64 i64 i64 i64 i64 i64)";
    let sum_of_first_ten = (1..10).fold("(local.get 0)".to_owned(), |expr, i| {
        format!("(i64.add {expr} (local.get {i}))")
    });
    let wat = format!(
        r#"
        (module
          (memory (export "mem") 1 1)
          (func $sum3 (param i64 i64 i64) (result i64 i64)
            (i64.add (local.get 0) (i64.add (local.get 1) (local.get 2)))
            (local.get 2))
          (func $many {many} (result i64 i64)
            (return_call $sum3 {sum_of_first_ten} (local.get 10) (local.get 11)))
          (func $one (param i64) (result i64 i64)
            (return_call $many
              (local.get 0) (i64.const 1) (i64.const 2) (i64.const 3) (i64.const 4)
              (i64.const 5) (i64.const 6) (i64.const 7) (i64.const 8) (i64.const 9)
              (i64.const 10) (i64.const 11)))
          (func (export "run") (param i32) (result i32) (local $sum i64) (local $last i64)
            (call $one (i64.extend_i32_s (local.get 0)))
            (local.set $last)
            (local.set $sum)
            (i32.add
              (i32.mul (i32.wrap_i64 (local.get $sum)) (i32.const 1000))
              (i32.wrap_i64 (local.get $last)))))
        "#,
    );
    let outcomes = assert_same(&wat, 5).await;
    assert_eq!(
        outcomes.det.results,
        Some(vec![(5 + 45 + 10 + 11) * 1000 + 11])
    );
}

#[tokio::test]
async fn tail_calls_keep_and_shrink_stack_arguments() {
    // `$acc` tail calls itself with the same 12-slot stack-argument area,
    // `$wide` shrinks 14 to 12, `$vec` passes v128 values on the stack
    let i64s = |n: usize| format!("(param {})", "i64 ".repeat(n));
    let v128s = |n: usize| format!("(param {})", "v128 ".repeat(n));
    let rotated = (2..13)
        .map(|i| format!("(local.get {i})"))
        .collect::<String>();
    let wat = format!(
        r#"
        (module
          (memory (export "mem") 1 1)
          (func $acc {acc_params} (result i64)
            (if (result i64) (i64.eqz (local.get 0))
              (then (i64.add (local.get 1) (local.get 12)))
              (else (return_call $acc
                (i64.sub (local.get 0) (i64.const 1))
                {rotated}
                (i64.add (local.get 1) (local.get 0))))))
          (func $wide {wide_params} (result i64)
            (return_call $acc
              (local.get 0) (local.get 1) (local.get 2) (local.get 3) (local.get 4)
              (local.get 5) (local.get 6) (local.get 7) (local.get 8) (local.get 9)
              (local.get 10) (local.get 11) (i64.add (local.get 12) (local.get 13))))
          (func $vec {vec_params} (result i64)
            (i64x2.extract_lane 1 (i64x2.add (local.get 9) (local.get 10))))
          (func $vec_caller {vec_caller_params} (result i64)
            (return_call $vec
              (local.get 0) (local.get 1) (local.get 2) (local.get 3) (local.get 4)
              (local.get 5) (local.get 6) (local.get 7) (local.get 8) (local.get 9)
              (local.get 10)))
          (func (export "run") (param i32) (result i32)
            (i64.add
              (call $wide (i64.extend_i32_u (local.get 0))
                (i64.const 1) (i64.const 2) (i64.const 3) (i64.const 4) (i64.const 5)
                (i64.const 6) (i64.const 7) (i64.const 8) (i64.const 9) (i64.const 10)
                (i64.const 11) (i64.const 12) (i64.const 13))
              (call $vec_caller {vectors}))
            (i32.wrap_i64)))
        "#,
        acc_params = i64s(13),
        wide_params = i64s(14),
        vec_params = v128s(11),
        vec_caller_params = v128s(12),
        vectors = (0..12)
            .map(|i| format!("(v128.const i64x2 {i} {})", i * 100))
            .collect::<String>(),
    );
    let outcomes = assert_same(&wat, 1000).await;
    assert!(outcomes.det.results.is_some(), "{:?}", outcomes.det);
}

#[tokio::test]
async fn indirect_tail_call_traps_match() {
    let wat = r#"
        (module
          (memory (export "mem") 1 1)
          (type $t (func (param i32) (result i32)))
          (type $u (func (param i64) (result i32)))
          (table 3 funcref)
          (elem (i32.const 1) $ok $wrong)
          (func $ok (type $t) (local.get 0))
          (func $wrong (type $u) (i32.wrap_i64 (local.get 0)))
          (func (export "run") (param i32) (result i32)
            (return_call_indirect (type $t) (local.get 0) (local.get 0))))
    "#;
    let null = assert_same(wat, 0).await;
    assert_eq!(null.det.trap, Some(wasmtime::Trap::IndirectCallToNull));
    let ok = assert_same(wat, 1).await;
    assert_eq!(ok.det.results, Some(vec![1]));
    let mismatch = assert_same(wat, 2).await;
    assert_eq!(mismatch.det.trap, Some(wasmtime::Trap::BadSignature));
}

#[tokio::test]
async fn trap_in_a_tail_callee_reports_the_same_frames() {
    let wat = r#"
        (module
          (memory (export "mem") 1 1)
          (func $leaf (param i32) (result i32) (unreachable))
          (func $mid (param i32) (result i32)
            (block (result i32)
              (local.get 0)
              (br_if 0 (i32.eqz (local.get 0)))
              (return_call $leaf)))
          (func (export "run") (param i32) (result i32)
            (call $mid (local.get 0))))
    "#;
    let outcomes = assert_same(wat, 1).await;
    assert_eq!(
        outcomes.det.trap,
        Some(wasmtime::Trap::UnreachableCodeReached)
    );
    // `$mid` is gone from the stack once it tail calls
    assert_eq!(outcomes.det.frames, vec![0, 2]);
}

// --- Native stack ---

/// Native stack bytes one frame of `$rec` takes: the distance between the
/// host probe at recursion depth 0 and at depth 64, per frame.
async fn native_frame_bytes(
    engine: &wasmtime::Engine,
    params: &str,
    locals: &str,
    live_operands: &str,
    drops: &str,
) -> usize {
    let args = (1..=params.matches("v128").count())
        .map(|i| format!("(local.get {i})"))
        .collect::<String>();
    let zeros = "(v128.const i64x2 0 0)".repeat(params.matches("v128").count());
    let wat = format!(
        r#"
        (module
          (import "" "probe" (func $probe))
          (func $rec (param $n i32) {params} {locals}
            {live_operands}
            (call $probe)
            (if (local.get $n)
              (then (call $rec (i32.sub (local.get $n) (i32.const 1)) {args})))
            {drops})
          (func (export "run") (param i32)
            (call $rec (local.get 0) {zeros})))
        "#
    );
    let module = wasmtime::Module::new(engine, wat::parse_str(&wat).unwrap()).unwrap();
    let mut store = wasmtime::Store::new(
        engine,
        Vec::<usize>::new(),
        wasmtime::GenVMCtx {
            should_quit: std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0)),
        },
    );
    let probe = wasmtime::Func::wrap(
        &mut store,
        |mut caller: wasmtime::Caller<'_, Vec<usize>>| {
            let marker = 0u8;
            caller
                .data_mut()
                .push(std::hint::black_box(&marker) as *const u8 as usize);
        },
    );
    let instance = wasmtime::Instance::new_async(&mut store, &module, &[probe.into()])
        .await
        .unwrap();
    instance
        .get_typed_func::<i32, ()>(&mut store, "run")
        .unwrap()
        .call_async(&mut store, 64)
        .await
        .unwrap();
    let sp = store.data();
    (sp[0] - sp[64]) / 64
}

#[tokio::test]
async fn native_frames_fit_the_stack_budget() {
    let engines = engines();
    let none = String::new;
    let live = |value: &str| (value.repeat(200), "(drop)".repeat(200));
    let (v128_live, v128_drops) = live("(i32x4.splat (local.get $n))");
    let (i64_live, i64_drops) = live("(i64.extend_i32_u (local.get $n))");
    // Slots: the `$n` parameter, locals, and the deepest operand stack
    for (slots, params, locals, live, drops) in [
        (3, none(), none(), none(), none()),
        (203, none(), locals("i64", 200), none(), none()),
        (203, none(), locals("v128", 200), none(), none()),
        (203, none(), none(), v128_live, v128_drops),
        (203, none(), none(), i64_live, i64_drops),
        (
            402,
            format!("(param {})", "v128 ".repeat(200)),
            none(),
            none(),
            none(),
        ),
    ] {
        let budget = supervisor::NATIVE_STACK_BYTES_PER_CALL
            + slots * supervisor::NATIVE_STACK_BYTES_PER_SLOT;
        for engine in [
            &engines.cranelift.det,
            &engines.cranelift.non_det,
            &engines.winch.det,
            &engines.winch.non_det,
        ] {
            let used = native_frame_bytes(engine, &params, &locals, &live, &drops).await;
            assert!(
                used <= budget as usize,
                "a {slots}-slot frame uses {used} native bytes, over its budget of {budget}"
            );
        }
    }
}

// --- Compile cost ---

fn leb(mut n: usize, out: &mut Vec<u8>) {
    loop {
        let byte = (n & 0x7f) as u8;
        n >>= 7;
        if n == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn section(id: u8, body: &[u8], out: &mut Vec<u8>) {
    out.push(id);
    leb(body.len(), out);
    out.extend_from_slice(body);
}

/// Pushes `width` i64 values, then runs `count` empty loops typed
/// `[i64; width] -> [i64; width]`: Cranelift's cost grows superlinearly here
fn wide_loops_module(count: usize, width: usize) -> Vec<u8> {
    let mut types = vec![2, 0x60, 0, 0, 0x60];
    for _ in 0..2 {
        leb(width, &mut types);
        types.extend(std::iter::repeat_n(0x7e, width));
    }
    let mut body = vec![0];
    for _ in 0..width {
        body.extend_from_slice(&[0x42, 0]);
    }
    for _ in 0..count {
        body.extend_from_slice(&[0x03, 1, 0x0b]);
    }
    body.extend(std::iter::repeat_n(0x1a, width));
    body.push(0x0b);
    let mut code = vec![1];
    leb(body.len(), &mut code);
    code.extend_from_slice(&body);

    let mut module = b"\0asm\x01\0\0\0".to_vec();
    section(1, &types, &mut module);
    section(3, &[1, 0], &mut module);
    section(7, &[1, 1, b'f', 0, 0], &mut module);
    section(10, &code, &mut module);
    module
}

const COMPILE_BOMB_CHILD: &str = "GENVM_WINCH_COMPILE_BOMB_CHILD";

/// Runs in a child process so the peak RSS it reports is its own.
#[test]
fn compile_bomb_child() {
    if std::env::var_os(COMPILE_BOMB_CHILD).is_none() {
        return;
    }
    let engines = engines();
    let wasm = wide_loops_module(3200, 1000);
    for det in [true, false] {
        wasmtime::Module::new(engines.winch.get(det), &wasm).unwrap();
    }
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let peak = status.lines().find(|l| l.starts_with("VmHWM:")).unwrap();
    println!("{peak}");
}

#[test]
fn compile_bomb_stays_flat_with_winch() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "cases::compile_bomb_child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(COMPILE_BOMB_CHILD, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    let peak_kb: u64 = stdout
        .lines()
        .find_map(|l| l.split_once("VmHWM:").map(|(_, v)| v))
        .and_then(|v| v.trim().strip_suffix("kB"))
        .unwrap_or_else(|| panic!("no peak RSS reported: {stdout}"))
        .trim()
        .parse()
        .unwrap();
    // Cranelift needs about 2.6 GB for an eighth of these loops
    assert!(peak_kb < 100 * 1024, "peak RSS {peak_kb} kB");
}

// ── Splats: AVX2 broadcasts and their AVX-only fallback ─────────────

/// A module whose `run` splats `splat`, a v128 expression of the `i32` param,
/// stores it at 0 and returns its 4 `i32` lanes
fn splat_module(splat: &str) -> String {
    format!(
        r#"(module
          (memory 1)
          (data (i32.const 16) "\00\7f\80\ff\01\fe\ff\7f\00\80\34\12\cd\ab\00\00\80\3f")
          (func (export "run") (param i32) (result i32 i32 i32 i32)
            (local v128)
            (local.set 1 {splat})
            (v128.store (i32.const 0) (local.get 1))
            (i32x4.extract_lane 0 (local.get 1))
            (i32x4.extract_lane 1 (local.get 1))
            (i32x4.extract_lane 2 (local.get 1))
            (i32x4.extract_lane 3 (local.get 1))))"#
    )
}

const SPLAT_SCALARS: &[i32] = &[
    0,
    1,
    -1,
    0x7f,
    0x80,
    0xff,
    0x7fff,
    0x8000,
    0xffff,
    0x1234_56ab,
    i32::MIN,
    i32::MAX,
];

#[tokio::test]
async fn register_splats_match() {
    for splat in [
        "(i8x16.splat (local.get 0))",
        "(i16x8.splat (local.get 0))",
        "(i32x4.splat (local.get 0))",
        "(i64x2.splat (i64.extend_i32_s (local.get 0)))",
        "(f32x4.splat (f32.reinterpret_i32 (local.get 0)))",
        "(f64x2.splat (f64.reinterpret_i64 (i64.extend_i32_u (local.get 0))))",
    ] {
        for &scalar in SPLAT_SCALARS {
            // NaN bit patterns are not compared in non-deterministic mode
            if splat.starts_with("(f32") && f32::from_bits(scalar as u32).is_nan() {
                continue;
            }
            let outcome = assert_same(&splat_module(splat), scalar).await;
            assert!(
                outcome.det.results.is_some(),
                "{splat} {scalar:#x}: {outcome:?}"
            );
        }
    }
}

#[tokio::test]
async fn constant_splats_match() {
    for &scalar in SPLAT_SCALARS {
        for splat in [
            format!("(i8x16.splat (i32.const {scalar}))"),
            format!("(i16x8.splat (i32.const {scalar}))"),
            format!("(i32x4.splat (i32.const {scalar}))"),
            format!("(i64x2.splat (i64.const {scalar}))"),
        ] {
            assert_same(&splat_module(&splat), 0).await;
        }
    }
    for value in ["0", "-0", "1.5", "-3.25", "0x1p-149", "inf", "-inf"] {
        for splat in [
            format!("(f32x4.splat (f32.const {value}))"),
            format!("(f64x2.splat (f64.const {value}))"),
        ] {
            assert_same(&splat_module(&splat), 0).await;
        }
    }
}

#[tokio::test]
async fn load_splats_match() {
    let last = 65536;
    for load in [
        "v128.load8_splat",
        "v128.load16_splat",
        "v128.load32_splat",
        "v128.load64_splat",
    ] {
        // Every byte of the data segment as the first, the last bytes of
        // memory, and the first address past them
        for address in (16..34).chain(last - 8..last + 1) {
            let outcome =
                assert_same(&splat_module(&format!("({load} (local.get 0))")), address).await;
            let width = match load {
                "v128.load8_splat" => 1,
                "v128.load16_splat" => 2,
                "v128.load32_splat" => 4,
                _ => 8,
            };
            assert_eq!(
                outcome.det.trap.is_some(),
                address + width > last,
                "{load} at {address}: {outcome:?}"
            );
        }
    }
}
