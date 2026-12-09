use crate::{public_abi, rt, wasi};

use anyhow::Context as _;
use genlayer_calldata::elide::{user_format, UserLogStr};
use genvm_common::*;
use rt::errors::ResultExt as _;

use super::linearize::{apply_contexts, LinearActionNode, LinearActions, WasmFile, WithContexts};
use super::{map_archive_file, Ctx};

/// Only the entry point may end a run with a value, not a start function or `_initialize`
fn reject_init_return(e: wasmtime::Error) -> Result<wasmtime::Error, anyhow::Error> {
    if !e.is::<wasi::genlayer_sdk::ContractReturn>() {
        return Ok(e);
    }
    log_warn!(@user; "contract returned during wasm initialization, which is not allowed; only its entry point may return");
    Err(rt::errors::vm_error!(
        public_abi::VmError::invalid_contract().val(),
        "contract returned during wasm initialization"
    )
    .into())
}

/// Instantiation also runs the start function, whose traps and host calls keep
/// their own classification; a host failure is internal; any other failure is
/// the module not linking
pub(super) fn classify_instantiate_error(e: wasmtime::Error) -> anyhow::Error {
    let e = match reject_init_return(e) {
        Ok(e) => e,
        Err(returned) => return returned,
    };
    let raised_by_execution = e.is::<wasmtime::Trap>()
        || e.is::<wiggle::GuestError>()
        || e.is::<rt::errors::Error>()
        || e.is::<wasmtime::OutOfMemory>();
    if raised_by_execution {
        return e.into();
    }
    // `chain` also follows `source()`, which is where e.g. `memfd::Error` keeps its io error
    let by_host = e
        .chain()
        .any(|c| c.is::<rustix::io::Errno>() || c.is::<std::io::Error>());
    if by_host {
        return rt::errors::Error::internal(format!("host failure during instantiation: {e:#}"))
            .into();
    }
    rt::errors::Error::wrap(
        public_abi::VmError::invalid_contract().wasm().linking(),
        anyhow::Error::from(e),
    )
    .into()
}

impl Ctx<'_, '_, rt::vm::VMBase> {
    async fn compile_wasm(&self, wasm: &WasmFile) -> anyhow::Result<sync::DArc<wasmtime::Module>> {
        let path = &wasm.path;
        let contents = wasm
            .runner
            .get_file(path)
            .with_ctx(|| format!("getting file {}", user_format(format_args!("{path:?}"))))?;
        let limiter = self.vm.store.data().limits.clone();
        self.supervisor
            .instantiable_module(
                contents,
                wasm.runner.runner_id(),
                path,
                self.vm.config_copy.permissions.deterministic,
                self.vm.backend,
                &limiter,
            )
            .await
            .with_context(|| format!("linking wasm {}", user_format(format_args!("{path:?}"))))
    }

    /// Instantiation runs the start function, so the module sees the
    /// environment as of this point
    async fn instantiate(
        &mut self,
        module: &wasmtime::Module,
        path: &str,
    ) -> anyhow::Result<wasmtime::Instance> {
        self.vm
            .store
            .data_mut()
            .genlayer_ctx_mut()
            .preview1
            .set_env(&self.env)?;
        self.vm
            .linker
            .instantiate_async(&mut self.vm.store, module)
            .await
            .map_err(classify_instantiate_error)
            .with_context(|| format!("instantiating {}", user_format(format_args!("{path:?}"))))
    }

    async fn link_wasm(&mut self, wasm: &WasmFile) -> anyhow::Result<()> {
        let path = &wasm.path;
        let module = self.compile_wasm(wasm).await?;
        let instance = self.instantiate(&module, path).await?;
        let name = module.name().ok_or_else(|| {
            rt::errors::vm_error!(
                public_abi::VmError::invalid_contract().wasm().linking(),
                "can't link unnamed module {} of {}",
                user_format(format_args!("{path:?}")),
                wasm.runner.runner_id()
            )
        })?;
        self.vm
            .linker
            .instance(&mut self.vm.store, name, instance)
            .map_err(|e| {
                rt::errors::Error::wrap(public_abi::VmError::invalid_contract().wasm().linking(), e)
            })
            .with_ctx(|| {
                format!(
                    "linking instance {} for {}",
                    UserLogStr(name),
                    user_format(format_args!("{path:?}"))
                )
            })?;

        if let Ok(func) = instance.get_typed_func::<(), ()>(&mut self.vm.store, "_initialize") {
            log_info!(runner = wasm.runner.runner_id().as_str(), path = path; "calling _initialize");
            func.call_async(&mut self.vm.store, ()).await.map_err(|e| {
                reject_init_return(e).map_or_else(|returned| returned, anyhow::Error::from)
            })?;
        }
        Ok(())
    }

    async fn apply_node(&mut self, node: &LinearActionNode) -> anyhow::Result<()> {
        match node {
            LinearActionNode::MapFile { runner, to, file } => {
                let limiter = self.vm.store.data().limits.clone();
                let preview1 = &mut self.vm.store.data_mut().genlayer_ctx_mut().preview1;
                map_archive_file(preview1, &limiter, runner, file, to)
            }
            LinearActionNode::AddEnv { name, val } => Ok(self.env.set_patching(name, val)?),
            LinearActionNode::SetArgs(args) => self
                .vm
                .store
                .data_mut()
                .genlayer_ctx_mut()
                .preview1
                .set_args(args),
            LinearActionNode::LinkWasm(wasm) => self.link_wasm(wasm).await,
        }
    }

    fn set_gl_call_forbidden(&mut self, forbidden: bool) {
        self.vm
            .store
            .data_mut()
            .genlayer_ctx_mut()
            .genlayer_sdk
            .gl_call_forbidden = forbidden;
    }

    /// Applies `nodes` in order; linked modules run with `gl_call` forbidden
    pub(in crate::rt::supervisor) async fn run(
        &mut self,
        LinearActions { nodes, start }: LinearActions,
    ) -> anyhow::Result<wasmtime::Instance> {
        self.set_gl_call_forbidden(true);
        for WithContexts { contexts, item } in &nodes {
            self.apply_node(item)
                .await
                .map_err(|e| apply_contexts(e, contexts))?;
        }
        self.set_gl_call_forbidden(false);

        let wasm = &start.item;
        async {
            let module = self.compile_wasm(wasm).await?;
            self.instantiate(&module, &wasm.path).await
        }
        .await
        .map_err(|e| apply_contexts(e, &start.contexts))
    }
}
