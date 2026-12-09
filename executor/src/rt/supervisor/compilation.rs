#[cfg(test)]
#[path = "compilation_test.rs"]
mod tests;

use genlayer_calldata::elide::user_format;
use genlayer_sdk::abi;
use wiggle::error::Context as _;

use crate::{caching, rt, runners};
use genvm_common::internal_constants::top_limits;
use genvm_common::*;

/// Runs CPU-bound or blocking `f` off the async workers, resuming its panic
async fn run_blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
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
    fn validate_wasm(wasm: &[u8]) -> wasmtime::Result<()> {
        wasmparser::Validator::new_with_features(super::WASM_FEATURES)
            .validate_all(wasm)
            .with_context(|| {
                format!(
                    "validating {}",
                    String::from_utf8_lossy(&wasm[..10.min(wasm.len())])
                )
            })?;

        Ok(())
    }

    /// Everything that rejects a module as invalid, for each backend alike and
    /// before any compiler runs: the pinned features and the value-slot limit
    /// on each function
    pub fn check_before_compiling(engine: &wasmtime::Engine, wasm: &[u8]) -> wasmtime::Result<()> {
        let validating = || abi::consts::VmError::invalid_contract().wasm().validating();
        Self::validate_wasm(wasm).map_err(|e| rt::errors::Error::wrap(validating(), e))?;

        // Fails only on what validation has already rejected, so an error here
        // is an executor bug and stays internal
        let slots = engine.max_function_value_stack_slots(wasm)?;
        if slots > top_limits::WASM_STACK_VALUE_SLOTS {
            return Err(rt::errors::Error::wrap(
                validating(),
                anyhow::anyhow!(
                    "a function takes {slots} value-stack slots, more than the limit of {}",
                    top_limits::WASM_STACK_VALUE_SLOTS
                ),
            )
            .into());
        }
        Ok(())
    }

    async fn compile_wasm(
        &self,
        wasm: bytes::Bytes,
        debug_path: &str,
        is_det: bool,
        backend: super::Backend,
    ) -> wasmtime::Result<wasmtime::Module> {
        log_debug!(path = debug_path, is_det = is_det, backend = backend.as_str(); "compilation");
        let metrics = self
            .shared_data
            .gep(move |x| x.metrics.supervisor.get(is_det));
        metrics.compiled_modules.increment();
        let _tok = stats::tracker::Time::new(metrics.gep(|x| &x.compilation_time));

        let engine = self.engines_for(backend).get(is_det).clone();
        let debug_path = debug_path.to_owned();
        run_blocking(move || Self::compile_blocking(&engine, &wasm, &debug_path, is_det)).await
    }

    fn compile_blocking(
        engine: &wasmtime::Engine,
        wasm: &[u8],
        debug_path: &str,
        is_det: bool,
    ) -> wasmtime::Result<wasmtime::Module> {
        Self::check_before_compiling(engine, wasm)?;

        let start_time = std::time::Instant::now();
        let module = wasmtime::CodeBuilder::new(engine)
            .wasm_binary(
                std::borrow::Cow::Borrowed(wasm),
                Some(std::path::Path::new(debug_path)),
            )?
            .compile_module()?;

        log_info!(status = "done", is_det = is_det, duration:? = start_time.elapsed(), path = debug_path; "cache compiling");

        Ok(module)
    }

    /// Deserializes the module that `genvm precompile` wrote for `path` of
    /// `current` in the given mode and backend, or `None` when there is none
    async fn load_precompiled(
        &self,
        current: symbol_table::GlobalSymbol,
        path: &str,
        is_det: bool,
        backend: super::Backend,
    ) -> anyhow::Result<Option<wasmtime::Module>> {
        let Some((id, hash)) = runners::verify_runner(current.as_str()) else {
            return Ok(None);
        };

        // `deserialize_file` below trusts the file as native code without looking
        // at the wasm it was built from, so only ids the precompiler can actually
        // have written may derive a path here. `precompile` only ever emits
        // artifacts for runners listed in `all.json`. Every other id must fall
        // through to a normal compile instead of picking up whatever happens to
        // sit at that path, notably `custom:<hash>`, which an attacker chooses
        // via RegisterRunner and which parses as a plain `name:hash` pair.
        if !self.runner_cache.has_in_all(id, hash) {
            return Ok(None);
        }

        let Some(cache_dir) = &self.wasm_mod_cache.cache_dir else {
            return Ok(None);
        };

        let mut module_path = cache_dir.join(caching::PRECOMPILE_DIR_NAME);
        runners::append_runner_subpath(id, hash, &mut module_path);
        module_path.push(caching::path_in_zip_to_hash(path));
        module_path.set_extension(caching::precompiled_suffix(backend, is_det));

        if !module_path.exists() {
            return Ok(None);
        }

        let engine = self.engines_for(backend).get(is_det).clone();
        let file = module_path.clone();
        let module =
            run_blocking(move || unsafe { wasmtime::Module::deserialize_file(&engine, &file) })
                .await
                .with_context(|| {
                    format!("deserializing {module_path:?} for {path:?} of {current}")
                })?;

        self.shared_data
            .metrics
            .supervisor
            .get(is_det)
            .precompile_hits
            .increment();

        Ok(Some(module))
    }

    /// The module for `path` of `current` in the given mode and backend: cached,
    /// precompiled for this backend or compiled from `contents`, in this order
    pub(crate) async fn get_wasm_module(
        &self,
        contents: bytes::Bytes,
        current: symbol_table::GlobalSymbol,
        path: &str,
        is_det: bool,
        backend: super::Backend,
    ) -> anyhow::Result<sync::DArc<wasmtime::Module>> {
        let wasm_key = symbol_table::GlobalSymbol::from(format!("{current}:{path}"));
        let cache = match backend {
            super::Backend::Cranelift => &self.wasm_mod_cache.wasm_modules_cache,
            super::Backend::Winch => &self.wasm_mod_cache.winch_modules_cache,
        };

        let module = cache
            .get(is_det)
            .get_or_create(wasm_key, || async {
                match self.load_precompiled(current, path, is_det, backend).await {
                    Ok(Some(loaded)) => return Ok(loaded),
                    Ok(None) => {}
                    Err(e) => {
                        log_error!(@operator, path:? = path, is_det = is_det, backend = backend.as_str(), error:ah = e; "failed to load precompiled wasm module, recompiling");
                    }
                }

                self.compile_wasm(contents, wasm_key.as_str(), is_det, backend)
                    .await
                    .with_context(|| {
                        format!(
                            "compiling wasm {} of {current}",
                            user_format(format_args!("{path:?}"))
                        )
                    })
            })
            .await?;
        Ok(module)
    }

    /// Registry runners, those listed in `all.json`, are trusted; everything
    /// else (`chain:`, `custom:`) is user wasm
    fn is_registry_runner(&self, current: symbol_table::GlobalSymbol) -> bool {
        runners::verify_runner(current.as_str())
            .is_some_and(|(id, hash)| self.runner_cache.has_in_all(id, hash))
    }

    /// [`Self::get_wasm_module`] behind the shape caps and the compile charge to
    /// `limiter` for user wasm. Both run on every call, before the cache is
    /// consulted, so their outcome never depends on what is cached
    pub(crate) async fn instantiable_module(
        &self,
        contents: bytes::Bytes,
        current: symbol_table::GlobalSymbol,
        path: &str,
        is_det: bool,
        backend: super::Backend,
        limiter: &rt::memlimiter::Limiter,
    ) -> anyhow::Result<sync::DArc<wasmtime::Module>> {
        if !self.is_registry_runner(current) {
            let wasm = contents.clone();
            let shape = run_blocking(move || rt::wasm_shape::check(&wasm))
                .await
                .map_err(|e| {
                    rt::errors::Error::wrap(
                        abi::consts::VmError::invalid_contract().wasm().validating(),
                        e,
                    )
                })?;
            let charged =
                u32::try_from(shape.compile_charge()).is_ok_and(|charge| limiter.consume(charge));
            if !charged {
                return Err(
                    rt::errors::Error::vm(abi::consts::VmError::out_of().memory().val()).into(),
                );
            }
        }
        self.get_wasm_module(contents, current, path, is_det, backend)
            .await
    }

    pub(crate) fn engines_for(&self, backend: super::Backend) -> &rt::DetNondet<wasmtime::Engine> {
        match (backend, &self.winch_engines) {
            (super::Backend::Cranelift, _) => &self.engines,
            (super::Backend::Winch, Some(winch_engines)) => winch_engines,
            (super::Backend::Winch, None) => {
                unreachable!("Winch is chosen only when its engines exist")
            }
        }
    }

    /// The backend of a VM whose modules come from `module_runners`: Cranelift
    /// when every one is a registry runner, which `genvm precompile` covers,
    /// and Winch, whose compile time is linear in the module, as soon as one is
    /// not. Deterministic-mode results never depend on it; in non-deterministic
    /// mode the NaN payloads of float operations may, as non-deterministic
    /// outputs are judged by the equivalence principle
    pub(super) fn backend_for(
        &self,
        mut module_runners: impl Iterator<Item = symbol_table::GlobalSymbol>,
    ) -> super::Backend {
        if let Some(forced) = self.force_backend {
            return forced;
        }
        if self.winch_engines.is_some()
            && module_runners.any(|runner| !self.is_registry_runner(runner))
        {
            return super::Backend::Winch;
        }
        super::Backend::Cranelift
    }
}
