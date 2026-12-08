use genvm::rt::wasm_shape::{check, Shape};
use genvm_common::internal_constants::{memory_limiter_consts, wasm_limits};

const I32: u8 = 0x7f;
const I64: u8 = 0x7e;
const BLOCK: u8 = 0x02;
const IF: u8 = 0x04;
const ELSE: u8 = 0x05;
const END: u8 = 0x0b;
const BR_TABLE: u8 = 0x0e;
const DROP: u8 = 0x1a;
const I32_CONST_0: [u8; 2] = [0x41, 0x00];
const I64_CONST_0: [u8; 2] = [0x42, 0x00];
const EMPTY_BLOCK: [u8; 3] = [BLOCK, 0x40, END];
const NOP: u8 = 0x01;
const LOOP: u8 = 0x03;

fn uleb(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn len_prefixed(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    uleb(&mut out, bytes.len() as u64);
    out.extend_from_slice(bytes);
    out
}

fn name(s: &str) -> Vec<u8> {
    len_prefixed(s.as_bytes())
}

fn vec_of(items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    uleb(&mut out, items.len() as u64);
    for item in items {
        out.extend_from_slice(item);
    }
    out
}

fn func_type(params: &[u8], results: &[u8]) -> Vec<u8> {
    let mut out = vec![0x60];
    out.extend(len_prefixed(params));
    out.extend(len_prefixed(results));
    out
}

/// Locals as `count` i32s, then `ops` and the closing `end`
fn body(locals: u32, ops: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    if locals == 0 {
        out.push(0);
    } else {
        out.push(1);
        uleb(&mut out, locals.into());
        out.push(I32);
    }
    out.extend_from_slice(ops);
    out.push(END);
    out
}

fn limits(min: u64, max: Option<u64>) -> Vec<u8> {
    let mut out = vec![u8::from(max.is_some())];
    uleb(&mut out, min);
    if let Some(max) = max {
        uleb(&mut out, max);
    }
    out
}

fn funcref_table(min: u64, max: Option<u64>) -> Vec<u8> {
    let mut out = vec![0x70];
    out.extend(limits(min, max));
    out
}

fn func_import(field: usize) -> Vec<u8> {
    let mut out = name("m");
    out.extend(name(&field.to_string()));
    out.extend([0x00, 0x00]);
    out
}

fn table_import() -> Vec<u8> {
    let mut out = name("m");
    out.extend(name("t"));
    out.push(0x01);
    out.extend(funcref_table(0, None));
    out
}

fn global_import() -> Vec<u8> {
    let mut out = name("m");
    out.extend(name("g"));
    out.extend([0x03, I32, 0x00]);
    out
}

fn i32_global() -> Vec<u8> {
    vec![I32, 0x00, I32_CONST_0[0], I32_CONST_0[1], END]
}

fn func_export(field: usize) -> Vec<u8> {
    let mut out = name(&field.to_string());
    out.extend([0x00, 0x00]);
    out
}

fn passive_elements(count: usize) -> Vec<u8> {
    let mut out = vec![0x01, 0x00];
    out.extend(vec_of(&vec![vec![0x00]; count]));
    out
}

fn passive_data(len: usize) -> Vec<u8> {
    let mut out = vec![0x01];
    out.extend(len_prefixed(&vec![0; len]));
    out
}

fn custom(payload_len: usize) -> Vec<u8> {
    let mut out = name("c");
    out.resize(payload_len, 0);
    out
}

#[derive(Default)]
struct Module {
    types: Vec<Vec<u8>>,
    imports: Vec<Vec<u8>>,
    funcs: Vec<u32>,
    tables: Vec<Vec<u8>>,
    globals: Vec<Vec<u8>>,
    exports: Vec<Vec<u8>>,
    elements: Vec<Vec<u8>>,
    bodies: Vec<Vec<u8>>,
    data: Vec<Vec<u8>>,
    customs: Vec<Vec<u8>>,
}

impl Module {
    /// Type 0 is `() -> ()`
    fn new() -> Self {
        Self {
            types: vec![func_type(&[], &[])],
            ..Self::default()
        }
    }

    fn with_bodies(bodies: Vec<Vec<u8>>) -> Self {
        let mut module = Self::new();
        module.funcs = vec![0; bodies.len()];
        module.bodies = bodies;
        module
    }

    fn with_body(locals: u32, ops: &[u8]) -> Self {
        Self::with_bodies(vec![body(locals, ops)])
    }

    fn code_section(&self) -> Vec<u8> {
        let bodies: Vec<_> = self.bodies.iter().map(|b| len_prefixed(b)).collect();
        vec_of(&bodies)
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = b"\0asm\x01\0\0\0".to_vec();
        let mut section = |id: u8, payload: Vec<u8>| {
            out.push(id);
            out.extend(len_prefixed(&payload));
        };
        let funcs: Vec<_> = self
            .funcs
            .iter()
            .map(|&t| {
                let mut v = Vec::new();
                uleb(&mut v, t.into());
                v
            })
            .collect();
        for (id, items) in [
            (1, &self.types),
            (2, &self.imports),
            (3, &funcs),
            (4, &self.tables),
            (6, &self.globals),
            (7, &self.exports),
            (9, &self.elements),
        ] {
            if !items.is_empty() {
                section(id, vec_of(items));
            }
        }
        if !self.bodies.is_empty() {
            section(10, self.code_section());
        }
        if !self.data.is_empty() {
            section(11, vec_of(&self.data));
        }
        for c in &self.customs {
            section(0, c.clone());
        }
        out
    }
}

fn assert_passes(module: &Module) -> Shape {
    check(&module.encode()).unwrap_or_else(|e| panic!("unexpected rejection: {e:#}"))
}

fn assert_rejected(module: &Module, cap: &str) {
    assert_rejected_bytes(&module.encode(), cap);
}

fn assert_rejected_bytes(wasm: &[u8], cap: &str) {
    let err = check(wasm).expect_err("module must be rejected");
    let msg = format!("{err:#}");
    assert!(msg.contains(cap), "expected the {cap} cap, got: {msg}");
}

fn usize_of(cap: u32) -> usize {
    cap.try_into().unwrap()
}

fn repeat(ops: &[u8], n: usize) -> Vec<u8> {
    ops.repeat(n)
}

fn nested_blocks(n: usize, blockty: u8) -> Vec<u8> {
    let mut ops = Vec::new();
    for _ in 0..n {
        ops.extend([BLOCK, blockty]);
    }
    ops.extend(repeat(&[END], n));
    ops
}

fn br_table(targets: usize) -> Vec<u8> {
    let mut ops = vec![BLOCK, 0x40, I32_CONST_0[0], I32_CONST_0[1], BR_TABLE];
    uleb(&mut ops, targets as u64);
    ops.resize(ops.len() + targets + 1, 0x00);
    ops.push(END);
    ops
}

/// `locals` i32 locals and `blocks` sibling blocks, of which the last two are an `if`/`else`
fn ssa_body(locals: u32, blocks: usize) -> Vec<u8> {
    let mut ops = repeat(&EMPTY_BLOCK, blocks - 2);
    ops.extend(I32_CONST_0);
    ops.extend([IF, 0x40, ELSE, END]);
    body(locals, &ops)
}

// -- module and section sizes --

/// A module of exactly `total` bytes: max-size data, custom bytes and code
/// bodies, with a final custom section taking the remainder
fn module_of_size(total: usize) -> Vec<u8> {
    let mut module = Module::new();
    module.data = vec![passive_data(usize_of(wasm_limits::DATA_BYTES))];
    let body_bytes = usize_of(wasm_limits::FUNCTION_BODY_BYTES);
    let for_code = total - module.encode().len() - usize_of(wasm_limits::CUSTOM_SECTION_BYTES) / 2;
    let functions = for_code / (body_bytes + 8);
    module.bodies = vec![body(0, &vec![NOP; body_bytes - 2]); functions];
    module.funcs = vec![0; functions];
    let mut payload = total - module.encode().len();
    loop {
        module.customs = vec![custom(payload)];
        let len = module.encode().len();
        if len == total {
            return module.encode();
        }
        payload = payload + total - len;
    }
}

#[test]
fn module_bytes_cap() {
    let at_cap = module_of_size(usize_of(wasm_limits::MODULE_BYTES));
    check(&at_cap).unwrap_or_else(|e| panic!("unexpected rejection: {e:#}"));
    let mut over = at_cap;
    over.push(0);
    assert_rejected_bytes(&over, "module bytes");
}

#[test]
fn function_body_bytes_cap() {
    let at_cap = usize_of(wasm_limits::FUNCTION_BODY_BYTES) - 2;
    assert_passes(&Module::with_body(0, &vec![NOP; at_cap]));
    assert_rejected(
        &Module::with_body(0, &vec![NOP; at_cap + 1]),
        "function body bytes",
    );
}

#[test]
fn data_bytes_cap() {
    let mut module = Module::new();
    let half = usize_of(wasm_limits::DATA_BYTES) / 2;
    module.data = vec![passive_data(half), passive_data(half)];
    assert_passes(&module);
    module.data.push(passive_data(1));
    assert_rejected(&module, "data bytes");
}

#[test]
fn data_segments_cap() {
    let mut module = Module::new();
    module.data = vec![passive_data(0); usize_of(wasm_limits::DATA_SEGMENTS)];
    assert_passes(&module);
    module.data.push(passive_data(0));
    assert_rejected(&module, "data segments");
}

#[test]
fn custom_section_bytes_cap_sums_every_section() {
    let mut module = Module::new();
    let half = usize_of(wasm_limits::CUSTOM_SECTION_BYTES) / 2;
    module.customs = vec![custom(half), custom(half)];
    assert_passes(&module);
    module.customs = vec![custom(half), custom(half + 1)];
    assert_rejected(&module, "custom section bytes");
}

// -- index spaces --

#[test]
fn functions_cap_counts_imports() {
    let defined = usize_of(wasm_limits::FUNCTIONS) - 1;
    let mut module = Module::with_bodies(vec![body(0, &[]); defined]);
    module.imports = vec![func_import(0)];
    assert_passes(&module);
    module.funcs.push(0);
    module.bodies.push(body(0, &[]));
    assert_rejected(&module, "functions");
}

#[test]
fn imports_cap() {
    let mut module = Module::new();
    module.imports = (0..usize_of(wasm_limits::IMPORTS))
        .map(func_import)
        .collect();
    assert_passes(&module);
    module
        .imports
        .push(func_import(usize_of(wasm_limits::IMPORTS)));
    assert_rejected(&module, "imports");
}

#[test]
fn exports_cap() {
    let mut module = Module::with_body(0, &[]);
    module.exports = (0..usize_of(wasm_limits::EXPORTS))
        .map(func_export)
        .collect();
    assert_passes(&module);
    module
        .exports
        .push(func_export(usize_of(wasm_limits::EXPORTS)));
    assert_rejected(&module, "exports");
}

#[test]
fn globals_cap_counts_imports() {
    let mut module = Module::new();
    module.imports = vec![global_import()];
    module.globals = vec![i32_global(); usize_of(wasm_limits::GLOBALS) - 1];
    assert_passes(&module);
    module.globals.push(i32_global());
    assert_rejected(&module, "globals");
}

#[test]
fn tables_cap_counts_imports() {
    let mut module = Module::new();
    module.imports = vec![table_import()];
    module.tables = vec![funcref_table(0, None); usize_of(wasm_limits::TABLES) - 1];
    assert_passes(&module);
    module.tables.push(funcref_table(0, None));
    assert_rejected(&module, "tables");
}

#[test]
fn table_elements_cap_bounds_initial_size() {
    let cap = u64::from(wasm_limits::TABLE_ELEMENTS);
    let mut module = Module::new();
    module.tables = vec![funcref_table(cap, Some(cap))];
    assert_passes(&module);
    module.tables = vec![funcref_table(cap + 1, None)];
    assert_rejected(&module, "table elements");
}

#[test]
fn table_elements_cap_bounds_declared_maximum() {
    let cap = u64::from(wasm_limits::TABLE_ELEMENTS);
    let mut module = Module::new();
    module.tables = vec![funcref_table(0, Some(cap + 1))];
    assert_rejected(&module, "table elements");
}

#[test]
fn table_elements_cap_sums_element_segments() {
    let half = usize_of(wasm_limits::TABLE_ELEMENTS) / 2;
    let mut module = Module::with_body(0, &[]);
    module.elements = vec![passive_elements(half), passive_elements(half)];
    assert_passes(&module);
    module.elements.push(passive_elements(1));
    assert_rejected(&module, "table elements");
}

// -- types --

#[test]
fn types_cap() {
    let mut module = Module::new();
    module.types = vec![func_type(&[], &[]); usize_of(wasm_limits::TYPES)];
    assert_passes(&module);
    module.types.push(func_type(&[], &[]));
    assert_rejected(&module, "types");
}

#[test]
fn type_params_cap() {
    let cap = usize_of(wasm_limits::TYPE_PARAMS);
    let mut module = Module::new();
    module.types.push(func_type(&vec![I32; cap], &[]));
    assert_passes(&module);
    module.types.push(func_type(&vec![I32; cap + 1], &[]));
    assert_rejected(&module, "type params");
}

#[test]
fn type_results_cap() {
    let cap = usize_of(wasm_limits::TYPE_RESULTS);
    let mut module = Module::new();
    module.types.push(func_type(&[], &vec![I32; cap]));
    assert_passes(&module);
    module.types.push(func_type(&[], &vec![I32; cap + 1]));
    assert_rejected(&module, "type results");
}

// -- function bodies --

#[test]
fn br_table_targets_cap_includes_default() {
    let cap = usize_of(wasm_limits::BR_TABLE_TARGETS);
    assert_passes(&Module::with_body(0, &br_table(cap - 1)));
    assert_rejected(&Module::with_body(0, &br_table(cap)), "br_table targets");
}

#[test]
fn control_nesting_cap() {
    let cap = usize_of(wasm_limits::CONTROL_NESTING);
    assert_passes(&Module::with_body(0, &nested_blocks(cap, 0x40)));
    assert_rejected(
        &Module::with_body(0, &nested_blocks(cap + 1, 0x40)),
        "control nesting",
    );
}

#[test]
fn function_vars_cap_counts_locals() {
    let cap = wasm_limits::FUNCTION_VARS;
    assert_passes(&Module::with_body(cap, &[]));
    assert_rejected(&Module::with_body(cap + 1, &[]), "function vars");
}

/// Function type `(i32, i32) -> ()` and a `block`, `loop` and `if` each of
/// type `(i32) -> ()`, so 5 variables besides the locals
fn vars_module(locals: u32) -> Module {
    let mut module = Module::new();
    module.types = vec![func_type(&[I32, I32], &[]), func_type(&[I32], &[])];
    module.funcs = vec![0];
    let mut ops = Vec::new();
    for opener in [BLOCK, LOOP] {
        ops.extend(I32_CONST_0);
        ops.extend([opener, 0x01, DROP, END]);
    }
    ops.extend(I32_CONST_0);
    ops.extend(I32_CONST_0);
    ops.extend([IF, 0x01, DROP, ELSE, DROP, END]);
    module.bodies = vec![body(locals, &ops)];
    module
}

#[test]
fn function_vars_cap_counts_params_and_block_params() {
    let locals = wasm_limits::FUNCTION_VARS - 5;
    assert_passes(&vars_module(locals));
    assert_rejected(&vars_module(locals + 1), "function vars");
}

#[test]
fn function_ssa_cost_cap_counts_else() {
    let vars = wasm_limits::FUNCTION_VARS;
    let blocks = usize_of(wasm_limits::FUNCTION_SSA_COST / vars);
    assert_passes(&Module::with_bodies(vec![ssa_body(vars, blocks)]));
    assert_rejected(
        &Module::with_bodies(vec![ssa_body(vars, blocks + 1)]),
        "function ssa cost",
    );
}

#[test]
fn module_ssa_cost_cap_sums_functions() {
    let vars = wasm_limits::FUNCTION_VARS;
    let blocks = usize_of(wasm_limits::FUNCTION_SSA_COST / vars);
    let functions = usize_of(wasm_limits::MODULE_SSA_COST / wasm_limits::FUNCTION_SSA_COST);
    let mut module = Module::with_bodies(vec![ssa_body(vars, blocks); functions]);
    assert_passes(&module);
    module.bodies.push(ssa_body(vars, blocks));
    module.funcs.push(0);
    assert_rejected(&module, "module ssa cost");
}

#[test]
fn multi_value_block_bomb_is_rejected() {
    let mut module = Module::new();
    module.types.push(func_type(&[I64; 1000], &[I64; 1000]));
    let mut ops = repeat(&I64_CONST_0, 1000);
    ops.extend(nested_blocks(1000, 0x01));
    ops.extend(repeat(&[DROP], 1000));
    module.funcs = vec![0];
    module.bodies = vec![body(0, &ops)];
    assert_rejected(&module, "type params");
}

#[test]
fn locals_times_blocks_bomb_is_rejected() {
    assert_rejected(
        &Module::with_body(4096, &repeat(&EMPTY_BLOCK, 50_000)),
        "function vars",
    );
}

#[test]
fn many_blocks_within_the_vars_cap_are_rejected() {
    assert_rejected(
        &Module::with_body(wasm_limits::FUNCTION_VARS, &repeat(&EMPTY_BLOCK, 50_000)),
        "function ssa cost",
    );
}

#[test]
fn control_nesting_cap_counts_if() {
    let cap = usize_of(wasm_limits::CONTROL_NESTING);
    let nested_ifs = |n: usize| {
        let mut ops = Vec::new();
        for _ in 0..n {
            ops.extend(I32_CONST_0);
            ops.extend([IF, 0x40]);
        }
        ops.extend(repeat(&[ELSE, END], n));
        ops
    };
    assert_passes(&Module::with_body(0, &nested_ifs(cap)));
    assert_rejected(
        &Module::with_body(0, &nested_ifs(cap + 1)),
        "control nesting",
    );
}

// -- malformed input and the charge --

#[test]
fn malformed_modules_are_rejected() {
    assert!(check(b"invalid").is_err());
    let wasm = Module::with_body(0, &[]).encode();
    assert!(check(&wasm[..wasm.len() - 1]).is_err());
    assert!(
        check(b"\0asm\x0d\0\x01\0").is_err(),
        "a component is not a module"
    );
}

#[test]
fn code_without_function_section_is_rejected() {
    let mut module = Module::with_body(0, &[]);
    module.funcs.clear();
    assert!(check(&module.encode()).is_err());
}

#[test]
fn block_type_must_name_a_function_type() {
    let mut module = Module::with_body(0, &[BLOCK, 0x01, END]);
    // a GC struct type with no fields
    module.types.push(vec![0x5f, 0x00]);
    assert_rejected(&module, "not a function type");
    module.bodies = vec![body(0, &[BLOCK, 0x02, END])];
    assert_rejected(&module, "not a function type");
}

#[test]
fn shape_measures_code_section_and_defined_functions() {
    let mut module = Module::with_bodies(vec![body(1, &[NOP; 10]), body(0, &[])]);
    module.imports = vec![func_import(0)];
    let shape = assert_passes(&module);
    assert_eq!(
        shape,
        Shape {
            code_section_bytes: module.code_section().len() as u64,
            defined_functions: 2,
        }
    );
    assert_eq!(
        shape.compile_charge(),
        u64::from(memory_limiter_consts::WASM_COMPILE_BYTE) * shape.code_section_bytes
            + u64::from(memory_limiter_consts::WASM_COMPILE_FUNCTION) * 2
    );
}

#[test]
fn compile_charge_saturates() {
    let shape = Shape {
        code_section_bytes: u64::MAX,
        defined_functions: u64::MAX,
    };
    assert_eq!(shape.compile_charge(), u64::MAX);
}
