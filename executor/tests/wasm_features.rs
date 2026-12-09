use genvm::rt::{supervisor, DetNondet};

fn all_engines() -> Vec<(&'static str, wasmtime::Engine)> {
    let no_cache = |config: &mut wasmtime::Config| {
        config.cache(None);
        Ok(())
    };
    let DetNondet { det, non_det } = supervisor::create_engines(no_cache).unwrap();
    let mut engines = vec![("cranelift det", det), ("cranelift non-det", non_det)];
    let DetNondet { det, non_det } = supervisor::create_winch_engines(no_cache).unwrap();
    engines.extend([("winch det", det), ("winch non-det", non_det)]);
    engines
}

/// Compiles with the engine alone, without the executor's own validation
fn accepted(engine: &wasmtime::Engine, wat: &str) -> bool {
    wasmtime::Module::new(engine, wat::parse_str(wat).unwrap()).is_ok()
}

const IN_SPEC: &[(&str, &str)] = &[
    (
        "multi value",
        "(module (func (export \"f\") (result i32 i32) (i32.const 1) (i32.const 2)))",
    ),
    (
        "sign extension",
        "(module (func (export \"f\") (result i32) (i32.extend8_s (i32.const 255))))",
    ),
    (
        "saturating float to int",
        "(module (func (export \"f\") (result i32) (i32.trunc_sat_f32_s (f32.const 1))))",
    ),
    (
        "bulk memory",
        "(module (memory 1) (func (export \"f\") (memory.fill (i32.const 0) (i32.const 0) (i32.const 1))))",
    ),
    (
        "mutable global export",
        "(module (global (export \"g\") (mut i32) (i32.const 0)))",
    ),
    (
        "simd",
        "(module (func (export \"f\") (result v128) (i32x4.add (v128.const i64x2 1 2) (v128.const i64x2 3 4))))",
    ),
    (
        "tail call",
        "(module (func $g (result i32) (i32.const 1)) (func (export \"f\") (result i32) (return_call $g)))",
    ),
    (
        "funcref select and tables",
        r#"(module
          (func $f (result i32) (i32.const 1))
          (table 2 funcref)
          (table 1 funcref)
          (elem declare func $f)
          (func (export "run") (param i32) (result i32)
            (table.set 1 (i32.const 0) (ref.func $f))
            (ref.is_null (select (result funcref) (ref.func $f) (ref.null func) (local.get 0)))))"#,
    ),
];

const OUT_OF_SPEC: &[(&str, &str)] = &[
    (
        "function references: call_ref",
        r#"(module
          (type $t (func (result i32)))
          (func $f (type $t) (i32.const 7))
          (elem declare func $f)
          (func (export "run") (result i32) (call_ref $t (ref.func $f))))"#,
    ),
    (
        "function references: typed local",
        "(module (type $t (func)) (func (export \"f\") (result i32) (local (ref null $t)) (ref.is_null (local.get 0))))",
    ),
    (
        "function references: br_on_null",
        r#"(module
          (type $t (func (result i32)))
          (func (export "run") (result i32)
            (block (result i32)
              (br_on_null 0 (i32.const 3) (ref.null $t))
              (drop) (drop) (i32.const 9))))"#,
    ),
    (
        "gc types: externref",
        "(module (func (export \"f\") (result i32) (local externref) (ref.is_null (local.get 0))))",
    ),
    (
        "gc",
        "(module (type $s (struct (field i32))) (func (export \"f\") (result i32) (struct.get $s 0 (struct.new $s (i32.const 1)))))",
    ),
    (
        "multi memory",
        "(module (memory 1 1) (memory $m 1 1) (func (export \"f\") (result i32) (i32.load $m (i32.const 0))))",
    ),
    (
        "extended const",
        "(module (global $g i32 (i32.add (i32.const 1) (i32.const 2))) (func (export \"f\") (result i32) (global.get $g)))",
    ),
    (
        "relaxed simd",
        "(module (func (export \"f\") (result v128) (i8x16.relaxed_swizzle (v128.const i64x2 0 0) (v128.const i64x2 0 0))))",
    ),
    (
        "exceptions",
        "(module (tag $e) (func (export \"f\") (try_table (catch_all 0) (throw $e))))",
    ),
    ("memory64", "(module (memory i64 1))"),
    ("table64", "(module (table i64 1 funcref))"),
    (
        "threads",
        "(module (memory 1 1 shared) (func (export \"f\") (result i32) (i32.atomic.load (i32.const 0))))",
    ),
    (
        "wide arithmetic",
        "(module (func (export \"f\") (result i64 i64) (i64.add128 (i64.const 1) (i64.const 2) (i64.const 3) (i64.const 4))))",
    ),
    ("custom page sizes", "(module (memory 1 (pagesize 1)))"),
];

#[test]
fn every_engine_accepts_each_pinned_proposal() {
    for (engine_name, engine) in all_engines() {
        for (proposal, wat) in IN_SPEC {
            assert!(accepted(&engine, wat), "{engine_name} rejected {proposal}");
        }
    }
}

#[test]
fn every_engine_rejects_proposals_outside_the_pinned_set() {
    for (engine_name, engine) in all_engines() {
        for (proposal, wat) in OUT_OF_SPEC {
            assert!(!accepted(&engine, wat), "{engine_name} accepted {proposal}");
        }
    }
}

#[test]
fn the_validator_agrees_with_the_engines() {
    let validates = |features, wat: &str| {
        wasmparser::Validator::new_with_features(features)
            .validate_all(&wat::parse_str(wat).unwrap())
            .is_ok()
    };
    for (proposal, wat) in IN_SPEC {
        assert!(
            validates(supervisor::WASM_FEATURES, wat),
            "rejected {proposal}"
        );
    }
    for (proposal, wat) in OUT_OF_SPEC {
        assert!(
            validates(wasmparser::WasmFeatures::all(), wat),
            "{proposal} is invalid even with every proposal"
        );
        assert!(
            !validates(supervisor::WASM_FEATURES, wat),
            "accepted {proposal}"
        );
    }
}
