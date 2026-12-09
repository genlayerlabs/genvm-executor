use std::collections::VecDeque;
use std::sync::Arc;

use crate::{rt, runners};

use anyhow::Context as _;
use genvm_common::*;
use rt::errors::ResultExt as _;

use super::resolve::{resolve_runner_id, Resolved};
use super::{load_action, Ctx};

/// Error contexts of the `With`/`Depends` chain an action came from
type Contexts = Arc<VecDeque<String>>;

/// A wasm file inside an already loaded runner
pub(in crate::rt::supervisor) struct WasmFile {
    pub(in crate::rt::supervisor) runner: runners::cache::ArchivePin,
    pub(super) path: Arc<str>,
}

pub(super) enum LinearActionNode {
    MapFile {
        runner: runners::cache::ArchivePin,
        to: Arc<str>,
        file: Arc<str>,
    },
    AddEnv {
        name: String,
        val: String,
    },
    SetArgs(runners::SetArgs),
    LinkWasm(WasmFile),
}

pub(super) struct WithContexts<T> {
    pub(super) contexts: Contexts,
    pub(super) item: T,
}

/// Init actions in application order, with every runner they need already
/// loaded
pub(in crate::rt::supervisor) struct LinearActions {
    pub(super) nodes: Vec<WithContexts<LinearActionNode>>,
    pub(super) start: WithContexts<WasmFile>,
}

impl LinearActions {
    /// Every module the VM instantiates, in order
    pub(in crate::rt::supervisor) fn wasm_files(&self) -> impl Iterator<Item = &WasmFile> {
        self.nodes
            .iter()
            .filter_map(|node| match &node.item {
                LinearActionNode::LinkWasm(wasm) => Some(wasm),
                _ => None,
            })
            .chain(std::iter::once(&self.start.item))
    }
}

pub(super) fn next_action_context(
    capture: genvm_common::debug_mode::Capture,
    contexts: &VecDeque<String>,
    context: String,
) -> VecDeque<String> {
    match capture {
        genvm_common::debug_mode::Capture::Disabled => VecDeque::new(),
        genvm_common::debug_mode::Capture::Unbounded => {
            let mut contexts = contexts.clone();
            contexts.push_back(context);
            contexts
        }
        genvm_common::debug_mode::Capture::Bounded => {
            const CONTEXT_LIMIT: usize = 16;

            let mut contexts = contexts.clone();
            contexts.push_back(context);
            if contexts.len() >= CONTEXT_LIMIT {
                if contexts.get(1).map(String::as_str) == Some("...") {
                    contexts.remove(2);
                } else {
                    contexts[1] = "...".to_owned();
                    while contexts.len() > CONTEXT_LIMIT {
                        contexts.remove(2);
                    }
                }
            }
            contexts
        }
    }
}

pub(super) fn apply_contexts(mut err: anyhow::Error, contexts: &VecDeque<String>) -> anyhow::Error {
    for context in contexts.iter().rev() {
        err = err.context(context.clone());
    }
    err
}

impl Ctx<'_, '_, rt::vm::UnboundVM> {
    async fn resolve_runner(&self, id: &str) -> anyhow::Result<Resolved> {
        let limiter = self.vm.data.limits.clone();
        let id = resolve_runner_id(self.supervisor, &limiter, &self.topmost_runner_id, id).await?;
        Ok(id.into())
    }

    async fn get_arch(&mut self, resolved: Resolved) -> anyhow::Result<runners::cache::ArchivePin> {
        // A `Depends`/`With` in a runner.json goes through the load action, so a
        // `custom:` dependency resolves against this VM's loaded set only --
        // a granted `custom:` runner cannot pull in a non-granted one.
        let is_det = self.vm.config_copy.permissions.deterministic;
        let data = &mut self.vm.data;
        let limiter = data.limits.clone();
        let crate::wasi::genlayer_sdk::Context { loaded, data, .. } =
            &mut data.genlayer_ctx.genlayer_sdk;
        let det_fingerprint = is_det.then_some(&mut data.det_subvm_hashes);
        load_action(self.supervisor, &limiter, loaded, det_fingerprint, resolved).await
    }

    /// Loads every runner `action` reaches and flattens it up to its
    /// `StartWasm`. Runs no wasm, so a runner that fails to load is reported
    /// before any `_initialize` executes
    pub(in crate::rt::supervisor) async fn linearize(
        &mut self,
        action: &runners::InitAction,
        mut runner: runners::cache::ArchivePin,
    ) -> anyhow::Result<LinearActions> {
        use runners::InitAction;

        enum Work {
            SetState {
                runner: runners::cache::ArchivePin,
                contexts: Contexts,
            },
            Action(InitAction),
        }

        let context_capture = self.supervisor.shared_data.debug_mode.capture();
        let next_contexts = |contexts: &Contexts, context: String| -> Contexts {
            Arc::new(next_action_context(context_capture, contexts, context))
        };

        let mut contexts = Contexts::default();
        let mut nodes = Vec::new();
        let mut stack = vec![Work::Action(action.clone())];

        while let Some(work) = stack.pop() {
            let action = match work {
                Work::SetState {
                    runner: next_runner,
                    contexts: next_contexts,
                } => {
                    runner = next_runner;
                    contexts = next_contexts;
                    continue;
                }
                Work::Action(action) => action,
            };

            let node = match action {
                InitAction::MapFile { to, file } => LinearActionNode::MapFile {
                    runner: runner.clone(),
                    to,
                    file,
                },
                InitAction::AddEnv { name, val } => LinearActionNode::AddEnv { name, val },
                InitAction::SetArgs(args) => LinearActionNode::SetArgs(args),
                InitAction::LinkWasm(path) => LinearActionNode::LinkWasm(WasmFile {
                    runner: runner.clone(),
                    path,
                }),
                InitAction::StartWasm(path) => {
                    return Ok(LinearActions {
                        nodes,
                        start: WithContexts {
                            contexts,
                            item: WasmFile { runner, path },
                        },
                    });
                }
                InitAction::When { cond, action: next } => {
                    if (cond == runners::WasmMode::Det)
                        == self.vm.config_copy.permissions.deterministic
                    {
                        stack.push(Work::Action(*next));
                    }
                    continue;
                }
                InitAction::Seq(vec) => {
                    stack.extend(vec.into_iter().rev().map(Work::Action));
                    continue;
                }
                InitAction::With {
                    runner: uid,
                    action: next,
                } => {
                    let new_runner = async {
                        let resolved = self.resolve_runner(&uid).await?;
                        self.get_arch(resolved).await
                    }
                    .await
                    .map_err(|e| apply_contexts(e, &contexts))?;

                    let inner_contexts =
                        next_contexts(&contexts, format!("With {}", new_runner.runner_id()));
                    stack.push(Work::SetState {
                        runner: runner.clone(),
                        contexts: contexts.clone(),
                    });
                    stack.push(Work::Action(*next));
                    stack.push(Work::SetState {
                        runner: new_runner,
                        contexts: inner_contexts,
                    });
                    continue;
                }
                InitAction::Depends(uid) => {
                    let resolved = self
                        .resolve_runner(&uid)
                        .await
                        .map_err(|e| apply_contexts(e, &contexts))?;
                    let uid = resolved.id;
                    if !self.visited.insert(uid) {
                        continue;
                    }
                    log_trace!(uid = uid; "adding dependency");

                    let (new_runner, new_action) = async {
                        let new_runner = self
                            .get_arch(resolved)
                            .await
                            .with_context(|| format!("getting archive for {uid}"))?;
                        let new_action = new_runner
                            .get_actions()
                            .await
                            .with_ctx(|| format!("loading {uid} runner.json"))?;
                        anyhow::Ok((new_runner, new_action))
                    }
                    .await
                    .map_err(|e| apply_contexts(e, &contexts))?;

                    let inner_contexts =
                        next_contexts(&contexts, format!("applying Depends {uid}"));
                    stack.push(Work::SetState {
                        runner: runner.clone(),
                        contexts: contexts.clone(),
                    });
                    stack.push(Work::Action((*new_action).clone()));
                    stack.push(Work::SetState {
                        runner: new_runner,
                        contexts: inner_contexts,
                    });
                    continue;
                }
            };
            nodes.push(WithContexts {
                contexts: contexts.clone(),
                item: node,
            });
        }

        Err(runners::malformed_runner_error(format!(
            "init actions for contract {} have no start instruction",
            self.topmost_runner_id
        ))
        .into())
    }
}

#[cfg(test)]
#[path = "linearize_test.rs"]
mod tests;
