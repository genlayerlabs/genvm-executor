pub mod caching;
pub mod config;
pub mod domain;
pub mod host;
pub mod int_traits;
pub mod leader_public_data;
pub mod modules;
pub mod rt;
pub mod runners;
pub mod wasi;

use genlayer_sdk::abi;
pub use genlayer_sdk::abi::consts as public_abi;

pub use genlayer_sdk::calldata;
use genvm_common::*;

pub use host::{Host, SlotID};

use anyhow::{Context, Result};
use wasi::genlayer_sdk::ExtendedMessage;

use std::sync::Arc;

use crate::int_traits::*;
use crate::wasi::genlayer_sdk::VMDataAccumulator;

// wasmtime's own conversion boxes an executor `Error` beyond recovery, peel it
pub fn wasmtime_to_anyhow(e: wasmtime::Error) -> anyhow::Error {
    let e = match e.downcast::<rt::errors::Error>() {
        Ok(our_e) => return anyhow::Error::new(our_e),
        Err(e) => e,
    };

    match e.downcast() {
        Ok(anyhow_e) => anyhow_e,
        Err(e) => e.into(),
    }
}

// wasmtime's own conversion boxes an executor `Error` beyond recovery, peel it
pub fn anyhow_to_wasmtime(e: anyhow::Error) -> wasmtime::Error {
    let e = match e.downcast::<rt::errors::Error>() {
        Ok(our_e) => return wasmtime::Error::from(our_e),
        Err(e) => e,
    };

    match e.downcast() {
        Ok(wasmtime_e) => wasmtime_e,
        Err(e) => wasmtime::Error::from_anyhow(e),
    }
}

#[derive(Default, Debug, serde::Serialize)]
pub struct Metrics {
    pub supervisor: rt::Metrics,
    pub web_module: modules::Metrics,
    pub llm_module: modules::Metrics,
    pub hosts: Box<[host::Metrics]>,
    pub nondet_queue: rt::supervisor::QueueMetrics,
    #[serde(flatten)]
    pub timing: rt::timing::Metrics,
}

/// What this executor reports to the manager. Durations are in microseconds,
/// sizes in bytes
pub fn metrics_report(
    shared_data: &rt::SharedData,
    memory: Option<&rt::memlimiter::Peaks>,
) -> serde_json::Value {
    #[derive(serde::Serialize)]
    struct Report<'a> {
        #[serde(flatten)]
        metrics: &'a Metrics,
        allow_two_workers: bool,
        memory: Option<&'a rt::memlimiter::Peaks>,
        process: rt::timing::Process,
    }

    serde_json::to_value(Report {
        metrics: &shared_data.metrics,
        allow_two_workers: shared_data.allow_two_workers,
        memory,
        process: rt::timing::Process::snapshot(),
    })
    .unwrap_or_else(|e| {
        log_warn!(error:err = e; "serializing metrics");
        serde_json::Value::Null
    })
}

pub struct CreateSupervisorNamedArgs {
    pub method_hosts: Vec<u8>,
    pub gas_data: std::collections::BTreeMap<String, String>,
    pub initial_time_units_allocation: u32,
    pub leader_nondet_results: Option<Vec<bytes::Bytes>>,
    pub emit_leader_public_data: bool,
    pub record_actions: Vec<String>,
    pub memory_limit: Option<u32>,
    /// Whether this execution holds the storage-write permission, however it
    /// was granted. Slot locks bound what a run may write, so this -- not the
    /// route the run arrived by -- decides whether they are read.
    pub can_write_storage: bool,
    pub forks: runners::cache::Forks,
    /// Runs every VM on this backend; the caller allows it in debug mode only
    pub force_backend: Option<rt::supervisor::Backend>,
}

pub struct ExecutionContext {
    pub supervisor: Arc<rt::supervisor::Supervisor>,
    det_limiter: rt::memlimiter::Limiter,
    /// A contract-caused VMError raised while assembling the supervisor (reading
    /// the contract's own locked-slots / upgraders set out of storage). It is
    /// deferred to the run's prepare stage so it surfaces as a receipt instead
    /// of aborting the process.
    prepare_error: Option<public_abi::VmError>,
}

pub fn create_supervisor(
    config: &config::Config,
    mut hosts: Vec<Host>,
    named: CreateSupervisorNamedArgs,
    host_data: genvm_modules_interfaces::HostData,
    shared_data: sync::DArc<rt::SharedData>,
    message: &genvm_modules_interfaces::MessageData,
) -> Result<ExecutionContext> {
    let metrics = shared_data.gep(|x| &x.metrics);

    let role = if named.leader_nondet_results.is_none() {
        genvm_modules_interfaces::Role::Leader
    } else {
        genvm_modules_interfaces::Role::Validator
    };

    let modules = modules::All {
        web: Arc::new(modules::Module::new(
            modules::ModuleNamedArgs {
                name: "web".into(),
                url: config.modules.web.address.clone(),
                gas_data: named.gas_data.clone(),
                initial_time_units_allocation: named.initial_time_units_allocation,
            },
            shared_data.genvm_id,
            role,
            host_data.clone(),
            metrics.gep(|x| &x.web_module),
        )),
        llm: Arc::new(modules::Module::new(
            modules::ModuleNamedArgs {
                name: "llm".into(),
                url: config.modules.llm.address.clone(),
                gas_data: named.gas_data,
                initial_time_units_allocation: named.initial_time_units_allocation,
            },
            shared_data.genvm_id,
            role,
            host_data,
            metrics.gep(|x| &x.llm_module),
        )),
    };

    let limiter_det = rt::memlimiter::Limiter::with_limit(named.memory_limit.unwrap_or(u32::MAX));

    let storage_host_idx =
        if (host::host_fns::Methods::StorageRead as usize) < named.method_hosts.len() {
            named.method_hosts[host::host_fns::Methods::StorageRead as usize].into()
        } else {
            0
        };

    // Slot locks only ever reject a write, so a run that cannot write does not
    // need them -- and paying to read a set it can never consult would charge
    // memory for nothing.
    //
    // The set lives in the contract's own root storage, so its length word is
    // contract-controlled: an over-limit `upgraders`/`locked_slots` count, or a
    // memory budget exhausted while reading it, is a `VmError::out_of(..)`. That
    // is a contract fault, not an executor fault, so it must become a receipt --
    // defer it to the run's prepare stage rather than letting it `?` out of the
    // process. A genuine host-read failure stays internal and still propagates.
    let mut prepare_error = None;
    let locked_slots = if named.can_write_storage {
        match hosts[storage_host_idx].get_locked_slots_for_sender(
            calldata::Address::from(message.contract_address.raw()),
            calldata::Address::from(message.sender_address.raw()),
            &limiter_det,
        ) {
            Ok(set) => set,
            Err(e) => match e.downcast::<rt::errors::Error>() {
                Ok(
                    err @ rt::errors::Error {
                        kind: rt::errors::ErrorKind::Vm(_),
                        ..
                    },
                )
                | Ok(
                    err @ rt::errors::Error {
                        kind: rt::errors::ErrorKind::FatalVm(_),
                        ..
                    },
                ) => {
                    prepare_error = Some(match err.kind {
                        rt::errors::ErrorKind::Vm(code) | rt::errors::ErrorKind::FatalVm(code) => {
                            code
                        }
                        _ => unreachable!(),
                    });
                    host::LockedSlotsSet::empty()
                }
                Ok(err) => return Err(anyhow::Error::new(err).context("reading locked slots")),
                Err(e) => return Err(e.context("reading locked slots")),
            },
        }
    } else {
        host::LockedSlotsSet::empty()
    };

    let multi_host = host::MultiHost::new(hosts, named.method_hosts);

    let ctor = rt::supervisor::Ctor {
        shared_data,
        modules,
        locked_slots,
        leader_nondet_results: named.leader_nondet_results,
        emit_leader_public_data: named.emit_leader_public_data,
        multi_host,
        record_actions: named.record_actions,
        forks: named.forks,
        force_backend: named.force_backend,
    };

    Ok(ExecutionContext {
        supervisor: rt::supervisor::Supervisor::start(config, ctor)?,
        det_limiter: limiter_det,
        prepare_error,
    })
}

fn convert_message_data(
    message: genvm_modules_interfaces::MessageData,
    is_init: bool,
    stack: Vec<calldata::Address>,
    create2: genvm_modules_interfaces::Create2Data,
) -> genlayer_sdk::abi::entry::MessageData {
    genlayer_sdk::abi::entry::MessageData {
        contract_address: message.contract_address,
        sender_address: message.sender_address,
        origin_address: message.origin_address,
        signer_address: message.signer_address,
        stack,
        chain_id: message.chain_id,
        value: message.value,
        is_init,
        datetime: message.transaction_timestamp,
        create2: genlayer_sdk::abi::entry::Create2Data {
            deployer: create2.deployer,
            code_hash: create2.code_hash,
        },
    }
}

fn convert_nested_storage_type(
    state_mode: genvm_modules_interfaces::NestedStorageType,
) -> public_abi::StorageView {
    match state_mode {
        genvm_modules_interfaces::NestedStorageType::Default => public_abi::StorageView::Default,
        genvm_modules_interfaces::NestedStorageType::LatestFinalized => {
            public_abi::StorageView::LatestFinalized
        }
        genvm_modules_interfaces::NestedStorageType::LatestDecided => {
            public_abi::StorageView::LatestDecided
        }
    }
}

fn convert_nested_permissions(
    permissions: genvm_modules_interfaces::NestedPermissions,
) -> wasi::base::Permissions {
    use genvm_modules_interfaces::NestedPermissions as P;

    wasi::base::Permissions {
        deterministic: permissions.contains(P::DETERMINISTIC),
        write_storage: permissions.contains(P::WRITE_STORAGE),
        send_messages: permissions.contains(P::SEND_MESSAGES),
        call_others: permissions.contains(P::CALL_OTHERS),
        spawn_nondet: permissions.contains(P::SPAWN_NONDET),
        can_use_balance_for_message_fees: permissions.contains(P::USE_BALANCE_FOR_MESSAGE_FEES),
    }
}

fn extra_leader_nondet_output_error(
    supervisor: &rt::supervisor::Supervisor,
    run_ok: &rt::vm::RunOk,
) -> Option<public_abi::VmError> {
    let executed = supervisor
        .nondet_call_no
        .load(std::sync::atomic::Ordering::SeqCst);
    let published = supervisor
        .leader_nondet_results
        .as_ref()
        .map_or(0, Vec::len);

    validate_leader_output_count(supervisor.shared_data.run_mode, executed, published, run_ok)
}

pub fn validate_leader_output_count(
    run_mode: rt::RunMode,
    executed: u32,
    published: usize,
    run_ok: &rt::vm::RunOk,
) -> Option<public_abi::VmError> {
    if matches!(run_ok, rt::vm::RunOk::FatalVMError(..)) {
        return None;
    }

    if !has_extra_leader_output(run_mode, executed, published) {
        return None;
    }

    let encoded = rt::vm::ContractOutcome::try_from(run_ok.duplicate())
        .expect("fatal results return before extra leader output is checked")
        .encode();
    Some(rt::errors::vm_error_for_leader_extra(encoded.as_slice()))
}

fn has_extra_leader_output(run_mode: rt::RunMode, executed: u32, published: usize) -> bool {
    run_mode != rt::RunMode::Leader && published > executed as usize
}

pub async fn run_with_impl(
    mut entry_data: genvm_modules_interfaces::ExecutionData,
    context: &ExecutionContext,
    permissions: &str,
    deploy_pin: &mut Option<runners::cache::ArchivePin>,
) -> anyhow::Result<rt::vm::FullResult> {
    // A deployment is exactly a run that carries code
    let is_init = entry_data.code.is_some();

    let supervisor = context.supervisor.clone();
    let storage_pages_limit = supervisor.get_storage_limiter();
    let limiter_det = context.det_limiter.derived();

    // Everything a nested run imports arrives together or not at all, so unpack
    // it once here rather than probing the same option at four call sites.
    let (imported_state_mode, imported_permissions, imported_runner_id, stack) =
        match entry_data.nested.take() {
            Some(nested) => (
                Some(convert_nested_storage_type(nested.state_mode)),
                Some(nested.permissions),
                Some(nested.topmost_runner_id),
                nested.stack,
            ),
            None => (None, None, None, Vec::new()),
        };
    let storage_read_mode = imported_state_mode.unwrap_or(public_abi::StorageView::LatestDecided);

    let mut topmost_storage = rt::vm::storage::Storage::new(
        entry_data.message.contract_address,
        storage_pages_limit,
        limiter_det.clone(),
        wasi::genlayer_sdk::StorageHostHolder(
            supervisor.host.clone(),
            wasi::genlayer_sdk::ReadToken {
                mode: storage_read_mode,
                account: entry_data.message.contract_address,
            },
        ),
    );

    let (topmost_runner_id, root_permissions) = match async {
        // A contract-caused VMError deferred from supervisor assembly (reading
        // this contract's own locked-slots / upgraders set) surfaces here so the
        // catch below turns it into a receipt.
        if let Some(code) = &context.prepare_error {
            return Err(rt::errors::Error::vm(code.clone()).into());
        }

        let entry_call_data: abi::entry::MainCallData = calldata::decode_obj(&entry_data.calldata)
            .map_err(|e| rt::errors::Error {
                kind: rt::errors::ErrorKind::Vm(public_abi::VmError::malformed_entry()),
                context: Vec::new(),
                source: Some(Box::new(e)),
            })?;

        if is_init && entry_call_data.name.is_some() {
            return Err(rt::errors::Error::vm(public_abi::VmError::malformed_entry()).into());
        }

        if is_init && topmost_storage.holds_contract().await? {
            return Err(rt::errors::vm_error!(
                public_abi::VmError::forbidden(),
                "deployment target already holds a contract"
            )
            .into());
        }

        // Contract-owned permissions live in the root slot, not the node-granted
        // `permissions` string; pre-read them before running the wasm. A deploy
        // has nothing to read: the bitfield is written by the very constructor
        // that is about to run, so a deployment gets every contract-owned
        // permission granted instead.
        let root_permissions = match entry_data.code {
            Some(_) => None,
            None => Some(topmost_storage.read_permissions().await?),
        };

        let id = if let Some(code) = &entry_data.code {
            log_debug!("using provided code for execution");

            topmost_storage.write_code(code).await?;
            // Record the major this contract is deployed for, so later runs can
            // verify major compatibility (see `read_major` / major_mismatch check).
            topmost_storage
                .write_major(
                    genvm_common::version::CURRENT
                        .major
                        .into_int_downcast_panicking(),
                )
                .await?;

            let code_slot = rt::vm::storage::default_code_slot();
            let archive = runners::parse(code.clone(), limiter_det.get_remaining_memory())?;
            *deploy_pin = Some(supervisor.prepopulate_deploy_runner(
                entry_data.message.contract_address,
                code_slot,
                archive,
            ));

            runners::Id::Chain {
                address: entry_data.message.contract_address,
                on: runners::ChainState::Deploy,
                slot: code_slot,
            }
        } else {
            log_debug!(@user, "code is null, it is not a deployment");

            let code_slot = topmost_storage.check_major_and_resolve_code_slot().await?;

            runners::Id::Chain {
                address: entry_data.message.contract_address,
                // No code was supplied, so nothing seeded a deploy-state cell:
                // such an id could never be loaded from chain.
                on: runners::ChainState::for_vm(false, storage_read_mode),
                slot: code_slot,
            }
        };

        let id = match &imported_runner_id {
            Some(imported) => rt::supervisor::actions::resolve_runner_id(
                &supervisor,
                &limiter_det,
                &id,
                &imported.0,
            )
            .await
            .context("resolving imported topmost runner id")?,
            None => id,
        };

        anyhow::Ok((id, root_permissions))
    }
    .await
    {
        Ok(v) => v,
        // A VMError raised while preparing the contract (bad code, major
        // mismatch, missing code slot) is a contract error, not an internal
        // failure: surface it as a VMError result. Genuine internal errors still
        // propagate via `?`.
        Err(e) => {
            let run_ok = rt::errors::unwrap_vm_errors(e.into())?;
            // A leader that published more output than the run consumed is a
            // leader fault whenever it is detected, so it is fatal here too
            if let Some(code) = extra_leader_nondet_output_error(&supervisor, &run_ok) {
                return Ok(rt::vm::FullResult::empty_from(rt::vm::RunOk::FatalVMError(
                    code, None,
                )));
            }
            return Ok(rt::vm::FullResult::empty_from(run_ok));
        }
    };

    let can_use_balance_for_message_fees = root_permissions.is_none_or(|raw| {
        primitive_types::U256::from_little_endian(&raw).bit(
            public_abi::Permissions::CanUseBalanceForMessageFees
                .value()
                .into_int_comptime(),
        )
    });
    let vm_permissions = match imported_permissions {
        Some(imported) => convert_nested_permissions(imported),
        None => wasi::base::Permissions {
            deterministic: true,
            write_storage: permissions.contains("w"),
            send_messages: permissions.contains("s"),
            call_others: permissions.contains("c"),
            spawn_nondet: permissions.contains("n"),
            can_use_balance_for_message_fees,
        },
    };

    let data_fees_limit = supervisor.shared_data.gep(|x| &x.data_fees_limit);
    let message_fee_cascade = entry_data.message_fee_cascade;

    let essential_data = Box::new(wasi::genlayer_sdk::SingleVMData {
        limiter: limiter_det,
        // A budget minted elsewhere is a remainder, not an authority: a chain
        // root on a line with a looser limit must not buy depth this executor
        // does not offer.
        remaining_recursion: entry_data
            .remaining_recursion
            .map_or(internal_constants::top_limits::VM_RECURSION, |supplied| {
                supplied.min(internal_constants::top_limits::VM_RECURSION)
            }),
        spawn_kind: "initial".to_owned(),
        // Permission model: docs/website/src/spec/03-vm/02-meta-properties.rst
        conf: wasi::base::Config {
            needs_error_fingerprint: true,
            permissions: vm_permissions,
            execution: wasi::base::Execution {
                state_mode: imported_state_mode.unwrap_or(crate::public_abi::StorageView::Default),
                topmost_runner_id,
            },
        },
        message_data: ExtendedMessage {
            message: convert_message_data(entry_data.message, is_init, stack, entry_data.create2),
            entry_kind: public_abi::EntryKind::Main,
            entry_data: entry_data.calldata,
            entry_stage_data: calldata::Value::Null,
        },
        supervisor: supervisor.clone(),

        storage: topmost_storage,
        accumulator: VMDataAccumulator {
            data_fees_limit,
            messages_value_decremented: primitive_types::U256::zero(),
            emissions: Vec::new(),
            message_fee_allocation_consumed: vec![
                primitive_types::U256::zero();
                entry_data.message_fee_allocation.len()
            ],
            message_fee_allocation: entry_data.message_fee_allocation,
        },
        det_subvm_hashes: Default::default(),
        // The root VM inherits no custom runners; it loads its own tree at init.
        granted_custom: Vec::new(),
        web_sockets: Default::default(),
    });

    let mut run_result = rt::spawn_apply_run(&supervisor, essential_data).await?;

    if let Some(cascade) = &message_fee_cascade {
        rt::cascade::apply(&mut run_result.vm_data.accumulator.emissions, cascade);
    }

    if let Some(code) = extra_leader_nondet_output_error(&supervisor, &run_result.run_ok) {
        return Ok(rt::vm::FullResult::empty_from(rt::vm::RunOk::FatalVMError(
            code, None,
        )));
    }

    Ok(rt::vm::FullResult {
        kind: match &run_result.run_ok {
            rt::vm::RunOk::Return(_) => host::host_fns::ResultCode::Return,
            rt::vm::RunOk::UserError(_) => host::host_fns::ResultCode::UserError,
            rt::vm::RunOk::VMError(_, _) => host::host_fns::ResultCode::VmError,
            rt::vm::RunOk::FatalVMError(_, _) => host::host_fns::ResultCode::FatalVmError,
        },
        data: match run_result.run_ok {
            rt::vm::RunOk::Return(buf) => buf,
            rt::vm::RunOk::UserError(val) => val,
            rt::vm::RunOk::VMError(msg, _) => calldata::Value::Str(msg.0.into()).into(),
            rt::vm::RunOk::FatalVMError(msg, _) => calldata::Value::Str(msg.0.into()).into(),
        },
        backtrace: run_result.backtrace,
        wasm_store_hashes: run_result.wasm_store_hashes,
        subvm_hashes: bytes::Bytes::from(
            sha3::Digest::finalize(run_result.vm_data.det_subvm_hashes).to_vec(),
        ),
        storage_deltas: run_result.vm_data.storage.make_delta(),
        emissions: run_result.vm_data.accumulator.emissions,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReportingBoundary {
    TopLevel,
    Nested,
}

impl ReportingBoundary {
    fn for_execution_data(entry_data: &genvm_modules_interfaces::ExecutionData) -> Self {
        if entry_data.nested.is_some() {
            Self::Nested
        } else {
            Self::TopLevel
        }
    }

    fn normalize(self, result: &mut rt::vm::FullResult) {
        if self == Self::TopLevel {
            result.coalesce_fatal_for_top_level();
        }
    }
}

pub async fn run_with(
    entry_data: genvm_modules_interfaces::ExecutionData,
    context: ExecutionContext,
    permissions: &str,
) -> anyhow::Result<host::FullResult> {
    // Deploy-time weak-cache bridge: the prepopulated deploy-runner
    // entry must outlive not just the deterministic run but also the secondary
    // nondet validator queue -- a queued nondet VM whose runner is `contract`
    // during deploy attaches to this very entry at spawn. Dropping the pin
    // earlier would make that load's outcome depend on which queue processed it.
    let mut deploy_pin: Option<runners::cache::ArchivePin> = None;
    let reporting_boundary = ReportingBoundary::for_execution_data(&entry_data);

    let supervisor = context.supervisor.clone();

    let res = run_with_impl(entry_data, &context, permissions, &mut deploy_pin).await;

    log_debug!("deterministic execution done");

    let nondet_disagree_res = rt::supervisor::await_nondet_vms(&supervisor).await;

    log_debug!("non-deterministic execution done");
    drop(deploy_pin);

    let merged_result = match (res, nondet_disagree_res) {
        (Err(e_res), Err(e_nondet)) => {
            log_error!(@operator, error:ah = e_nondet; "non-deterministic execution failed");

            Err(e_res)
        }
        (Err(e_res), Ok(_)) => Err(e_res),
        (Ok(_), Err(e_nondet)) => {
            match rt::errors::unwrap_vm_errors(rt::errors::UnwrapDynError::from(e_nondet)) {
                Ok(run_ok) => Ok((rt::vm::FullResult::empty_from(run_ok), None)),
                Err(e) => Err(e),
            }
        }
        (Ok(res), Ok(c)) => Ok((res, c)),
    };

    let res = merged_result.inspect_err(|e| {
        log_error!(@operator, error:ah = &e; "internal error");
    });

    if let Ok((_, Some(disag))) = &res {
        let mut host = supervisor
            .host
            .lock_for(host::host_fns::Methods::NotifyNondetDisagreement)
            .await;
        host.notify_nondet_disagreement(*disag)
            .context("notify non-deterministic disagreement")?;
    }

    log_debug!("sending final result");

    let data_fees_remaining = supervisor.shared_data.data_fees_limit.remaining().await;
    let data_fees_consumed = supervisor.shared_data.data_fees_limit.consumed().await;
    let llm_consumption = *supervisor.shared_data.llm_consumption.lock().await;

    let res = match res {
        Ok((mut a, b)) => {
            a.discard_effects_unless_returned();
            reporting_boundary.normalize(&mut a);

            let nondet_results = supervisor.take_nondet_results().await;
            let leader_public_data = if supervisor.shared_data.run_mode == rt::RunMode::Leader
                && supervisor.emit_leader_public_data
            {
                leader_public_data::LeaderPublicData {
                    nd_outs: nondet_results,
                }
                .encode()
            } else {
                bytes::Bytes::new()
            };

            Ok(host::FullResult::new(
                a,
                leader_public_data,
                b,
                data_fees_remaining,
                data_fees_consumed,
                llm_consumption,
                supervisor.take_recorded_actions().await,
            ))
        }
        Err(e) => Err(e),
    };

    let report = metrics_report(&supervisor.shared_data, Some(context.det_limiter.peaks()));
    if let Some(mut host) = supervisor
        .host
        .try_lock_for(host::host_fns::Methods::ReportMetrics)
        .await
    {
        if let Err(e) = host.report_metrics(&report) {
            log_warn!(error:ah = e; "reporting metrics");
        }
    }

    {
        let mut host = supervisor
            .host
            .lock_for(host::host_fns::Methods::ConsumeResult)
            .await;
        host.consume_result(&res).context("consume result")?;
    }

    supervisor
        .host
        .flush_all()
        .await
        .context("flush hosts before exit")?;

    host::all_useful_work_done();

    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn det_only_child_has_no_extra_leader_output() {
        assert!(!has_extra_leader_output(rt::RunMode::Leader, 0, 0));
        assert!(!has_extra_leader_output(rt::RunMode::Sync, 0, 0));
    }

    #[test]
    fn reporting_boundary_coalesces_only_top_level_fatality() {
        let fatal = || {
            rt::vm::FullResult::empty_from(rt::vm::RunOk::FatalVMError(
                public_abi::VmError::timeout(),
                None,
            ))
        };
        let mut top_level = fatal();
        let mut nested = fatal();

        ReportingBoundary::TopLevel.normalize(&mut top_level);
        ReportingBoundary::Nested.normalize(&mut nested);

        assert_eq!(top_level.kind, host::host_fns::ResultCode::VmError);
        assert_eq!(nested.kind, host::host_fns::ResultCode::FatalVmError);
    }
}
