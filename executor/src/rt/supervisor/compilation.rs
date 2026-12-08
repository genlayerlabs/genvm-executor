#[cfg(test)]
#[path = "compilation_test.rs"]
mod tests;

use genlayer_sdk::abi;
use wiggle::error::Context as _;

use crate::rt;
use genvm_common::*;

/// Runs CPU-bound or blocking `f` off the async workers, resuming its panic
pub(super) async fn run_blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(f).await {
        Ok(result) => result,
        Err(e) => match e.try_into_panic() {
            Ok(payload) => std::panic::resume_unwind(payload),
            // runtime shutdown cancels it, but also drops this future first
            Err(e) => unreachable!("blocking task cancelled: {e}"),
        },
    }
}

impl super::Supervisor {
    fn validate_wasm(
        engines: &rt::DetNondet<wasmtime::Engine>,
        wasm: &[u8],
    ) -> wasmtime::Result<()> {
        use wasmparser::*;

        let add_features = WasmFeatures::REFERENCE_TYPES.bits() | WasmFeatures::FLOATS.bits();

        let det_features = engines.det.config().get_features().bits() | add_features;

        let non_det_features = engines.non_det.config().get_features().bits() | add_features;

        let mut det_validator = wasmparser::Validator::new_with_features(
            WasmFeatures::from_bits(det_features).expect("invalid deterministic wasm feature bits"),
        );
        let mut non_det_validator = wasmparser::Validator::new_with_features(
            WasmFeatures::from_bits(non_det_features)
                .expect("invalid non-deterministic wasm feature bits"),
        );
        det_validator.validate_all(wasm).with_context(|| {
            format!(
                "validating {}",
                String::from_utf8_lossy(&wasm[..10.min(wasm.len())])
            )
        })?;
        non_det_validator.validate_all(wasm).with_context(|| {
            format!(
                "validating {}",
                String::from_utf8_lossy(&wasm[..10.min(wasm.len())])
            )
        })?;

        Ok(())
    }

    pub async fn compile_wasm(
        &self,
        wasm: bytes::Bytes,
        debug_path: &str,
    ) -> wasmtime::Result<rt::DetNondet<wasmtime::Module>> {
        log_debug!(path = debug_path; "compilation");
        self.shared_data
            .metrics
            .supervisor
            .compiled_modules
            .increment();
        let _tok = stats::tracker::Time::new(
            self.shared_data
                .gep(|x| &x.metrics.supervisor.compilation_time),
        );

        let engines = self.engines.clone();
        let debug_path = debug_path.to_owned();
        run_blocking(move || Self::compile_blocking(&engines, &wasm, &debug_path)).await
    }

    fn compile_blocking(
        engines: &rt::DetNondet<wasmtime::Engine>,
        wasm: &[u8],
        debug_path: &str,
    ) -> wasmtime::Result<rt::DetNondet<wasmtime::Module>> {
        if let Err(validate) = Self::validate_wasm(engines, wasm) {
            return Err(rt::errors::Error::wrap(
                abi::consts::VmError::invalid_contract().wasm().validating(),
                validate,
            )
            .into());
        }

        let start_time = std::time::Instant::now();
        let module_det = wasmtime::CodeBuilder::new(&engines.det)
            .wasm_binary(
                std::borrow::Cow::Borrowed(wasm),
                Some(std::path::Path::new(debug_path)),
            )?
            .compile_module()?;

        let module_non_det = wasmtime::CodeBuilder::new(&engines.non_det)
            .wasm_binary(
                std::borrow::Cow::Borrowed(wasm),
                Some(std::path::Path::new(debug_path)),
            )?
            .compile_module()?;

        log_info!(status = "done", duration:? = start_time.elapsed(), path = debug_path; "cache compiling");

        Ok(rt::DetNondet {
            det: module_det,
            non_det: module_non_det,
        })
    }
}
