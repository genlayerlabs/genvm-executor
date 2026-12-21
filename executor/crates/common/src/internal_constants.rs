// This file is auto-generated. Do not edit!

#![allow(dead_code, clippy::all)]

pub mod memory_limiter_consts {
    pub const TABLE_ENTRY: u32 = 64;
    pub const FILE_MAPPING: u32 = 256;
    pub const FD_ALLOCATION: u32 = 96;
    pub const RUNNER_LOAD_COST: u32 = 1048576;
    pub const VM_SPAWN_COST: u32 = 134217728;
    pub const NEW_STORAGE_PAGE: u32 = 256;
    pub const STORAGE_PAGE_INHERITED: u32 = 128;
    pub const EXECUTION_EMISSION_BASE_SIZE: u32 = 1024;
    pub const MESSAGE_FEE_ROTATION_ELEMENT_SIZE: u32 = 128;
    pub const NONDET_OUTPUT_BASE_SIZE: u32 = 128;
    pub const ZIP_FILE_COST: u32 = 128;
    pub const WASM_COMPILE_BYTE: u32 = 32;
    pub const WASM_COMPILE_FUNCTION: u32 = 1024;
}

pub mod top_limits {
    pub const NONDET_BLOCKS: u32 = 4096;
    pub const EMISSIONS: u32 = 65535;
    pub const DEFAULT_ALLOCATION_TREE_DEPTH: u32 = 5;
    pub const DESCENDANT_GRANT_NODES: u32 = 24;
    pub const DESCENDANT_GRANT_FEE_PARAMS_BYTES: u32 = 1024;
    pub const LOCKED_SLOTS: u32 = 256;
    pub const UPGRADERS: u32 = 32;
    pub const VM_RECURSION: u32 = 512;
    pub const WEB_SOCKETS: u32 = 8;
    pub const WEB_REQUEST_MIN_SPACE: u32 = 65536;
    pub const WEB_RENDER_MIN_SPACE: u32 = 134217728;
    pub const EXEC_PROMPT_MIN_SPACE: u32 = 134217728;
    pub const MAX_FDS: u32 = 1024;
    pub const MAX_RUNNERS: u32 = 128;
    pub const WASM_CALL_DEPTH: u32 = 1024;
    pub const WASM_STACK_VALUE_SLOTS: u32 = 65535;
    pub const VFS_PATH_COMPONENTS: u32 = 128;
    pub const VFS_PATH_LEN: u32 = 16384;
}

pub mod runner_limits {
    pub const ENV_NAME_LEN: u32 = 128;
    pub const ENV_VALUE_LEN: u32 = 1048576;
    pub const INIT_ACTION_DEPTH: u32 = 128;
}

pub mod wasm_limits {
    pub const MODULE_BYTES: u32 = 67108864;
    pub const FUNCTIONS: u32 = 65536;
    pub const FUNCTION_BODY_BYTES: u32 = 1048576;
    pub const FUNCTION_VARS: u32 = 2048;
    pub const FUNCTION_SSA_COST: u32 = 8388608;
    pub const MODULE_SSA_COST: u32 = 67108864;
    pub const TYPE_PARAMS: u32 = 64;
    pub const TYPE_RESULTS: u32 = 16;
    pub const TYPES: u32 = 1024;
    pub const BR_TABLE_TARGETS: u32 = 16384;
    pub const CONTROL_NESTING: u32 = 1024;
    pub const GLOBALS: u32 = 256;
    pub const IMPORTS: u32 = 1024;
    pub const EXPORTS: u32 = 1024;
    pub const TABLES: u32 = 4;
    pub const TABLE_ELEMENTS: u32 = 65536;
    pub const DATA_SEGMENTS: u32 = 65536;
    pub const DATA_BYTES: u32 = 33554432;
    pub const CUSTOM_SECTION_BYTES: u32 = 4194304;
}

pub const ROOT_RESERVED_LEN: u32 = 69;
pub const HOST_STORAGE_READ_CHUNK: u32 = 16777216;
pub const EXTERNAL_CALL_CALLDATA_MAX: u32 = 262144;

// EOF
