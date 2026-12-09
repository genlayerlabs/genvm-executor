//! The differential cases with Winch limited to AVX, as on an x86_64 host
//! without AVX2
#![cfg(target_arch = "x86_64")]

#[path = "winch_differential/cases.rs"]
mod cases;

fn configure_winch(config: &mut wasmtime::Config) {
    // SAFETY: it only takes away an instruction set extension the host has
    unsafe {
        config.cranelift_flag_set("has_avx2", "false");
    }
}
