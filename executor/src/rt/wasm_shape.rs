use anyhow::{bail, Context as _};
use genvm_common::internal_constants::{memory_limiter_consts, wasm_limits};
use wasmparser::{BlockType, CompositeInnerType, Operator, Payload, TableType, TypeRef};

/// Static measures of a module that passed [`check`]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Shape {
    /// Payload size of the code section
    pub code_section_bytes: u64,
    pub defined_functions: u64,
}

impl Shape {
    /// RAM charged for every instantiation of a user module, saturating
    pub fn compile_charge(&self) -> u64 {
        u64::from(memory_limiter_consts::WASM_COMPILE_BYTE)
            .saturating_mul(self.code_section_bytes)
            .saturating_add(
                u64::from(memory_limiter_consts::WASM_COMPILE_FUNCTION)
                    .saturating_mul(self.defined_functions),
            )
    }
}

fn cap(name: &str, limit: u32, actual: u64) -> anyhow::Result<()> {
    if actual > u64::from(limit) {
        bail!("wasm {name} {actual} exceeds the cap of {limit}");
    }
    Ok(())
}

fn table_limits(ty: &TableType) -> anyhow::Result<()> {
    cap("table elements", wasm_limits::TABLE_ELEMENTS, ty.initial)?;
    if let Some(max) = ty.maximum {
        cap("table elements", wasm_limits::TABLE_ELEMENTS, max)?;
    }
    Ok(())
}

/// Params of every function type by type index, `None` for other types
type FuncParams = Vec<Option<u64>>;

fn block_params(blockty: BlockType, types: &FuncParams) -> anyhow::Result<u64> {
    match blockty {
        BlockType::Empty | BlockType::Type(_) => Ok(0),
        BlockType::FuncType(idx) => types
            .get(usize::try_from(idx)?)
            .copied()
            .flatten()
            .with_context(|| format!("type {idx} is not a function type")),
    }
}

/// Returns the function's `vars * blocks`
fn check_body(
    body: &wasmparser::FunctionBody<'_>,
    params: u64,
    types: &FuncParams,
) -> anyhow::Result<u64> {
    cap(
        "function body bytes",
        wasm_limits::FUNCTION_BODY_BYTES,
        body.range().len().try_into()?,
    )?;

    let mut vars = params;
    for local in body.get_locals_reader()? {
        let (count, _) = local?;
        vars = vars.saturating_add(count.into());
        cap("function vars", wasm_limits::FUNCTION_VARS, vars)?;
    }

    let mut blocks = 0u64;
    let mut depth = 0u64;
    let mut ops = body.get_operators_reader()?;
    while !ops.eof() {
        match ops.read()? {
            Operator::Block { blockty } | Operator::Loop { blockty } | Operator::If { blockty } => {
                blocks += 1;
                depth += 1;
                cap("control nesting", wasm_limits::CONTROL_NESTING, depth)?;
                vars = vars.saturating_add(block_params(blockty, types)?);
                cap("function vars", wasm_limits::FUNCTION_VARS, vars)?;
            }
            Operator::Else => blocks += 1,
            // the last `end` closes the function itself
            Operator::End => depth = depth.saturating_sub(1),
            Operator::BrTable { targets } => cap(
                "br_table targets",
                wasm_limits::BR_TABLE_TARGETS,
                u64::from(targets.len()) + 1,
            )?,
            _ => {}
        }
    }

    let cost = vars.saturating_mul(blocks);
    cap("function ssa cost", wasm_limits::FUNCTION_SSA_COST, cost)?;
    Ok(cost)
}

/// Rejects a module past any of the `wasm_limits` caps, or one too malformed to
/// measure; a single pass that does not validate the module
pub fn check(wasm: &[u8]) -> anyhow::Result<Shape> {
    cap(
        "module bytes",
        wasm_limits::MODULE_BYTES,
        wasm.len().try_into()?,
    )?;

    let mut types = FuncParams::new();
    let mut defined_types = Vec::new();
    let mut functions = 0u64;
    let mut imports = 0u64;
    let mut exports = 0u64;
    let mut globals = 0u64;
    let mut tables = 0u64;
    let mut elements = 0u64;
    let mut data_segments = 0u64;
    let mut data_bytes = 0u64;
    let mut custom_bytes = 0u64;
    let mut module_ssa_cost = 0u64;
    let mut shape = Shape::default();

    for payload in wasmparser::Parser::new(0).parse_all(wasm) {
        match payload? {
            Payload::Version { encoding, .. } => {
                if encoding != wasmparser::Encoding::Module {
                    bail!("not a core wasm module");
                }
            }
            Payload::TypeSection(reader) => {
                for group in reader {
                    for sub in group?.types() {
                        let params = match &sub.composite_type.inner {
                            CompositeInnerType::Func(f) => {
                                let params = f.params().len().try_into()?;
                                cap("type params", wasm_limits::TYPE_PARAMS, params)?;
                                cap(
                                    "type results",
                                    wasm_limits::TYPE_RESULTS,
                                    f.results().len().try_into()?,
                                )?;
                                Some(params)
                            }
                            _ => None,
                        };
                        types.push(params);
                        cap("types", wasm_limits::TYPES, types.len().try_into()?)?;
                    }
                }
            }
            Payload::ImportSection(reader) => {
                for import in reader.into_imports() {
                    imports += 1;
                    cap("imports", wasm_limits::IMPORTS, imports)?;
                    match import?.ty {
                        TypeRef::Func(_) | TypeRef::FuncExact(_) => {
                            functions += 1;
                            cap("functions", wasm_limits::FUNCTIONS, functions)?;
                        }
                        TypeRef::Table(ty) => {
                            tables += 1;
                            cap("tables", wasm_limits::TABLES, tables)?;
                            table_limits(&ty)?;
                        }
                        TypeRef::Global(_) => {
                            globals += 1;
                            cap("globals", wasm_limits::GLOBALS, globals)?;
                        }
                        TypeRef::Memory(_) | TypeRef::Tag(_) => {}
                    }
                }
            }
            Payload::FunctionSection(reader) => {
                for ty in reader {
                    defined_types.push(ty?);
                    functions += 1;
                    cap("functions", wasm_limits::FUNCTIONS, functions)?;
                }
            }
            Payload::TableSection(reader) => {
                for table in reader {
                    tables += 1;
                    cap("tables", wasm_limits::TABLES, tables)?;
                    table_limits(&table?.ty)?;
                }
            }
            Payload::GlobalSection(reader) => {
                for global in reader {
                    global?;
                    globals += 1;
                    cap("globals", wasm_limits::GLOBALS, globals)?;
                }
            }
            Payload::ExportSection(reader) => {
                for export in reader {
                    export?;
                    exports += 1;
                    cap("exports", wasm_limits::EXPORTS, exports)?;
                }
            }
            Payload::ElementSection(reader) => {
                for element in reader {
                    let count = match element?.items {
                        wasmparser::ElementItems::Functions(items) => items.count(),
                        wasmparser::ElementItems::Expressions(_, items) => items.count(),
                    };
                    elements += u64::from(count);
                    cap("table elements", wasm_limits::TABLE_ELEMENTS, elements)?;
                }
            }
            Payload::DataSection(reader) => {
                for data in reader {
                    let data = data?;
                    data_segments += 1;
                    cap("data segments", wasm_limits::DATA_SEGMENTS, data_segments)?;
                    data_bytes += u64::try_from(data.data.len())?;
                    cap("data bytes", wasm_limits::DATA_BYTES, data_bytes)?;
                }
            }
            Payload::CustomSection(reader) => {
                custom_bytes += u64::try_from(reader.range().len())?;
                cap(
                    "custom section bytes",
                    wasm_limits::CUSTOM_SECTION_BYTES,
                    custom_bytes,
                )?;
            }
            // the parser rejects a code section whose count differs from the function section's
            Payload::CodeSectionStart { range, .. } => {
                shape.code_section_bytes = range.len().try_into()?;
            }
            Payload::CodeSectionEntry(body) => {
                let index = usize::try_from(shape.defined_functions)?;
                let ty = *defined_types
                    .get(index)
                    .context("more function bodies than functions")?;
                let params = block_params(BlockType::FuncType(ty), &types)?;
                let cost = check_body(&body, params, &types)?;
                module_ssa_cost = module_ssa_cost.saturating_add(cost);
                cap(
                    "module ssa cost",
                    wasm_limits::MODULE_SSA_COST,
                    module_ssa_cost,
                )?;
                shape.defined_functions += 1;
            }
            Payload::UnknownSection { id, .. } => bail!("unknown section {id}"),
            _ => {}
        }
    }

    Ok(shape)
}
