use std::collections::{BTreeMap, HashSet, VecDeque};

use crate::int_traits::*;
use crate::{caching, public_abi, rt, runners, wasi};

use anyhow::Context as _;
use genlayer_calldata::elide::{user_format, UserLogStr};
use genlayer_sdk::abi;
use genvm_common::internal_constants::{memory_limiter_consts, top_limits};
use genvm_common::*;
use rt::errors::ResultExt as _;
use wiggle::error::Context as _;

pub struct Ctx<'a, 'b> {
    pub env: runners::actions::Env,
    pub visited: HashSet<symbol_table::GlobalSymbol>,
    pub topmost_runner_id: runners::Id,
    pub supervisor: &'a rt::supervisor::Supervisor,
    pub vm: &'b mut rt::vm::VMBase,
}

fn next_action_context(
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
fn classify_instantiate_error(e: wasmtime::Error) -> anyhow::Error {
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

fn maps_into_vm(to: &str) -> bool {
    wasi::vfs::split_normalize_path(to, true)
        .first()
        .map(std::ops::Deref::deref)
        == Some("vm")
}

/// Rejects mapping targets that are forbidden or could escape their intended
/// location. `maps_into_vm` only inspects the first component, so a `..`
/// component (e.g. from an archive entry name like `../vm/secrets`) would slip
/// past it and resolve into `/vm/` once the VFS normalizes the path.
pub fn check_mapping_target(to: &str) -> anyhow::Result<()> {
    if maps_into_vm(to) {
        return Err(runners::malformed_runner_error(format!(
            "mapping into /vm/ is forbidden: {}",
            UserLogStr(to)
        ))
        .into());
    }
    if to.split('/').any(|component| component == "..") {
        return Err(runners::malformed_runner_error(format!(
            "mapping path with a '..' component is forbidden: {}",
            UserLogStr(to)
        ))
        .into());
    }
    Ok(())
}

/// How a resolved runner id should be loaded into the archive cache.
pub(crate) enum ResolvedKind {
    /// A packaged `name:hash` runner read from the runners directory.
    Disk {
        name: symbol_table::GlobalSymbol,
        hash: Bytes32Hash,
    },
    /// `chain:<address>:<d|f>:<slot>` -- code blob read from a storage slot. The
    /// current contract (`contract`) also resolves here, pointing at its own
    /// address/state/`code_slot`.
    Chain {
        address: calldata::Address,
        on: runners::ChainState,
        slot: crate::SlotID,
    },
    /// `custom:<hash>` -- a runner registered at runtime. Carries no data: a
    /// `custom:` runner resolves against the VM's loaded set only, never a
    /// registry lookup, so the load action needs nothing but the canonical id.
    Custom,
}

/// A runner id resolved to its canonical cache key together with the way it
/// should be loaded.
pub(crate) struct Resolved {
    id: symbol_table::GlobalSymbol,
    kind: ResolvedKind,
}

impl From<runners::Id> for Resolved {
    fn from(id: runners::Id) -> Self {
        let kind = match &id {
            runners::Id::Builtin { name, hash } => ResolvedKind::Disk {
                name: *name,
                hash: *hash,
            },
            runners::Id::Chain { address, on, slot } => ResolvedKind::Chain {
                address: *address,
                on: *on,
                slot: *slot,
            },
            runners::Id::Custom { .. } => ResolvedKind::Custom,
        };
        Self {
            id: id.canonical(),
            kind,
        }
    }
}

/// Resolves a runner id to its canonical cache key and load strategy.
///
/// Free-standing so it can be shared between contract initialization
/// ([`Ctx`]) and runtime `gl_call`s ([`load_action`]).
pub(crate) async fn resolve_runner_id(
    supervisor: &rt::supervisor::Supervisor,
    limiter: &rt::memlimiter::Limiter,
    topmost_runner_id: &runners::Id,
    id: &str,
) -> anyhow::Result<runners::Id> {
    let Some(parsed) = runners::parse_runner_id(id) else {
        return Err(
            runners::malformed_runner_error("runner id doesn't match expected format").into(),
        );
    };

    let resolved: runners::Id = match parsed {
        runners::IdUnresolved::Contract => topmost_runner_id.clone(),
        runners::IdUnresolved::Builtin { name, hash } => {
            let hash: Bytes32Hash = if hash == "test" || hash == "latest" {
                if !supervisor.shared_data.debug_mode.allows_latest_resolution() {
                    log_warn!(@user; ":{} runner used in non-debug mode, this is not allowed", UserLogStr(&hash));
                    return Err(runners::malformed_runner_error(
                        "runner id doesn't match expected format",
                    )
                    .into());
                }
                let new_latest = supervisor.runner_cache.get_latest(&name);
                log_info!(runner_id = name.as_str(), tag = hash.as_str(); "resolving :test/:latest runner");
                let Some(new_latest) = new_latest else {
                    return Err(runners::malformed_runner_error(
                        "runner id doesn't match expected format",
                    )
                    .into());
                };
                Bytes32Hash::from_gvm32(new_latest).map_err(|e| {
                    runners::malformed_runner_error(format!(
                        "runner hash `{new_latest}` is not valid gvm32: {e}"
                    ))
                })?
            } else {
                Bytes32Hash::from_gvm32(&hash).map_err(|e| {
                    runners::malformed_runner_error(format!(
                        "runner hash `{}` is not valid gvm32: {e}",
                        UserLogStr(&hash)
                    ))
                })?
            };

            let hash_gvm32 = hash.to_gvm32();
            // A contract picks this pair, so an uninstalled one must reach it
            // as a canonical error rather than as an internal abort. A runner
            // none of whose forks is active fails identically, as on an
            // executor that does not ship it.
            match supervisor.runner_cache.get_version(&name, &hash_gvm32) {
                None => {
                    return Err(runners::malformed_runner_error(format!(
                        "runner `{}:{hash_gvm32}` is not installed",
                        UserLogStr(&name)
                    ))
                    .into());
                }
                Some(version) if !version.is_visible_in(&supervisor.forks) => {
                    return Err(runners::malformed_runner_error(format!(
                        "runner `{}:{hash_gvm32}` is not available on this network",
                        UserLogStr(&name)
                    ))
                    .into());
                }
                Some(_) => {}
            }

            runners::Id::Builtin {
                name: symbol_table::GlobalSymbol::new(&name),
                hash,
            }
        }
        runners::IdUnresolved::Chain { address, on, slot } => {
            let on = on.unwrap_or(runners::ChainState::Decided);
            let slot = match slot {
                Some(s) => s,
                None => {
                    let mode = on.host_storage_type().ok_or_else(|| {
                        runners::malformed_runner_error(
                            "deploy-state chain runner cannot resolve its code slot from chain",
                        )
                    })?;
                    let mut storage = rt::vm::storage::Storage::new(
                        address,
                        supervisor.get_storage_limiter(),
                        limiter.clone(),
                        crate::wasi::genlayer_sdk::StorageHostHolder(
                            supervisor.host.clone(),
                            crate::wasi::genlayer_sdk::ReadToken {
                                account: address,
                                mode,
                            },
                        ),
                    );
                    storage.resolve_code_slot().await.with_ctx(|| {
                        format!(
                            "resolving code slot for chain runner 0x{}",
                            address.checksum_hex_string()
                        )
                    })?
                }
            };
            runners::Id::Chain { address, on, slot }
        }
        runners::IdUnresolved::Custom { hash } => {
            let hash = Bytes32Hash::from_gvm32(&hash).map_err(|e| {
                runners::malformed_runner_error(format!(
                    "custom runner hash `{}` is not valid gvm32: {e}",
                    UserLogStr(&hash)
                ))
            })?;
            runners::Id::Custom { hash }
        }
    };

    Ok(resolved)
}

async fn resolve_runner(
    supervisor: &rt::supervisor::Supervisor,
    limiter: &rt::memlimiter::Limiter,
    topmost_runner_id: &runners::Id,
    id: &str,
) -> anyhow::Result<Resolved> {
    Ok(
        resolve_runner_id(supervisor, limiter, topmost_runner_id, id)
            .await?
            .into(),
    )
}

/// Validates a `Sandbox`/`RunNondet` `custom_runners` grant list against the
/// parent's loaded set and returns the pins to grant the child.
///
/// - `list == None` -> grant every `custom:` runner in the parent's loaded set.
/// - `list == Some(list)` -> grant exactly `list`: every element must be a
///   `custom:<hash>` id, without duplicates, and present in the parent's loaded
///   set (i.e. the parent registered or was itself granted it).
///
/// `target` is the runner the child will execute; when it is a `custom:` id it
/// must be loaded in the parent and is auto-included (union) in the grant. Every
/// violation is the deterministic malformed-runner VM error. The returned pins
/// (Arc clones) keep the granted content alive across the parent's death, so a
/// queued nondet child still finds it; the child's spawn performs a load action
/// for each, charging its own limiter.
pub(crate) fn resolve_child_custom_runners(
    parent_loaded: &runners::cache::LoadedSet,
    list: Option<Vec<String>>,
    target: &runners::Id,
) -> anyhow::Result<Vec<runners::cache::ArchivePin>> {
    let mut granted_ids: HashSet<symbol_table::GlobalSymbol> = HashSet::new();
    let mut grants: Vec<runners::cache::ArchivePin> = match list {
        None => {
            let pins = parent_loaded.custom_pins();
            granted_ids.extend(pins.iter().map(|p| p.runner_id()));
            pins
        }
        Some(list) => {
            let mut grants = Vec::with_capacity(list.len());
            for elem in list {
                let hash = match runners::parse_runner_id(&elem) {
                    Some(runners::IdUnresolved::Custom { hash }) => hash,
                    _ => {
                        return Err(runners::malformed_runner_error(format!(
                            "custom_runners entry `{}` is not a `custom:` runner id",
                            UserLogStr(&elem)
                        ))
                        .into());
                    }
                };
                let hash = Bytes32Hash::from_gvm32(&hash).map_err(|e| {
                    runners::malformed_runner_error(format!(
                        "custom_runners entry `{}` hash is not valid gvm32: {e}",
                        UserLogStr(&elem)
                    ))
                })?;
                let id = runners::Id::Custom { hash }.canonical();
                let Some(pin) = parent_loaded.get(id) else {
                    return Err(runners::malformed_runner_error(format!(
                        "custom_runners entry `{}` is not loaded in this scope",
                        UserLogStr(&elem)
                    ))
                    .into());
                };
                if !granted_ids.insert(id) {
                    return Err(runners::malformed_runner_error(format!(
                        "custom_runners entry `{}` is duplicated",
                        UserLogStr(&elem)
                    ))
                    .into());
                }
                grants.push(pin.clone());
            }
            grants
        }
    };

    if let runners::Id::Custom { .. } = target {
        let id = target.canonical();
        let Some(pin) = parent_loaded.get(id) else {
            return Err(runners::malformed_runner_error(
                "runner to execute is a custom runner not loaded in this scope",
            )
            .into());
        };
        if granted_ids.insert(id) {
            grants.push(pin.clone());
        }
    }

    // Every granted pin is drawn from the parent's loaded set.
    #[cfg(debug_assertions)]
    for pin in &grants {
        debug_assert!(
            parent_loaded.contains(pin.runner_id()),
            "granted custom runner {} absent from parent loaded set",
            pin.runner_id().as_str(),
        );
    }

    Ok(grants)
}

/// A charged det-mode load folds its canonical runner id into the execution
/// fingerprint; when `None` (nondet mode, or a free/cached load) nothing is
/// folded. The id is hashed to a fixed 32 bytes first, so
/// variable-length ids cannot alias each other (or a 32-byte sub-VM small-hash)
/// in the shared fingerprint stream.
fn fold_det_fingerprint(
    det_fingerprint: Option<&mut sha3::Sha3_256>,
    id: symbol_table::GlobalSymbol,
) {
    if let Some(fp) = det_fingerprint {
        use sha3::Digest as _;
        let id_hash: [u8; 32] = sha3::Sha3_256::digest(id.as_str().as_bytes()).into();
        fp.update(id_hash);
    }
}

/// The stable per-load-action observability line: operators and the
/// integration harness grep for the `runner load` message. `status` is
/// `charged` or `cached`. (`const` is a Rust keyword, hence `runner_load_cost`.)
fn log_runner_load(id: symbol_table::GlobalSymbol, size: u32, status: &'static str) {
    log_info!(
        runner = id.as_str(),
        runner_load_cost = memory_limiter_consts::RUNNER_LOAD_COST,
        size = size,
        status = status;
        "runner load"
    );
}

async fn record_runner_load(
    supervisor: &rt::supervisor::Supervisor,
    id: symbol_table::GlobalSymbol,
    size: u32,
    status: &'static str,
) {
    supervisor
        .action_recorder
        .record_or_log(
            "runner_load",
            BTreeMap::from([
                ("runner_id".to_owned(), id.as_str().to_owned()),
                ("size".to_owned(), size.to_string()),
                ("status".to_owned(), status.to_owned()),
            ]),
        )
        .await;
}

/// Refuses a load that would take the VM past `MAX_RUNNERS`. A count cap is the
/// same kind of refusal as an exhausted budget -- the runner is well-formed, the
/// VM just cannot hold it -- so it raises the same OOM the charge would.
/// Checked before the charge, so a rejected load costs neither RAM nor a
/// materialization.
fn check_runner_slot(loaded: &runners::cache::LoadedSet) -> anyhow::Result<()> {
    if loaded.is_full() {
        log_warn!(
            @user,
            max = top_limits::MAX_RUNNERS;
            "a sub-VM cannot load more runners"
        );
        return Err(out_of_memory());
    }
    Ok(())
}

fn out_of_memory() -> anyhow::Error {
    rt::errors::Error::vm(abi::consts::VmError::out_of().memory().val()).into()
}

/// Charges `RUNNER_LOAD_COST + size` to the VM's limiter, OOM on failure.
/// A `size` past `u32::MAX`, or a sum that overflows, cannot fit any budget and
/// maps to the same OOM.
fn charge_load(limiter: &rt::memlimiter::Limiter, size: usize) -> anyhow::Result<()> {
    let ok = u32::try_from(size)
        .ok()
        .and_then(|size| memory_limiter_consts::RUNNER_LOAD_COST.checked_add(size))
        .is_some_and(|amount| limiter.consume(amount));
    if !ok {
        return Err(out_of_memory());
    }
    Ok(())
}

fn charge_load_post(
    limiter: &rt::memlimiter::Limiter,
    pin: &runners::cache::ArchivePin,
) -> anyhow::Result<()> {
    if !limiter.consume(pin.meta_size()) {
        return Err(out_of_memory());
    }

    Ok(())
}

/// Records an already-charged load: folds the det fingerprint, inserts the pin
/// into the loaded set, logs the line. Split from [`charge_load`] because a
/// cache miss charges *before* materializing (so the charge precedes the peak),
/// then records once the pin exists.
fn record_charged_load(
    loaded: &mut runners::cache::LoadedSet,
    det_fingerprint: Option<&mut sha3::Sha3_256>,
    pin: runners::cache::ArchivePin,
) {
    debug_assert!(
        !loaded.is_full(),
        "a load action charged past the runner count limit",
    );
    let id = pin.runner_id();
    let size = pin.total_size();
    fold_det_fingerprint(det_fingerprint, id);
    loaded.insert(pin);
    log_runner_load(id, size, "charged");
}

/// Attaches to an already-materialized shared cell: charges the base, content and
/// metadata, then records the load. Its charge equals a miss's by content-determinism, so
/// a VM cannot observe whether it materialized or attached.
fn attach_load(
    limiter: &rt::memlimiter::Limiter,
    loaded: &mut runners::cache::LoadedSet,
    det_fingerprint: Option<&mut sha3::Sha3_256>,
    pin: runners::cache::ArchivePin,
) -> anyhow::Result<runners::cache::ArchivePin> {
    charge_load(limiter, pin.total_size().into_int_comptime())?;
    let out = pin.clone();
    charge_load_post(limiter, &pin)?;
    record_charged_load(loaded, det_fingerprint, pin);
    Ok(out)
}

async fn materialize_load<Fut>(
    limiter: &rt::memlimiter::Limiter,
    loaded: &mut runners::cache::LoadedSet,
    det_fingerprint: Option<&mut sha3::Sha3_256>,
    cell: runners::cache::Cell,
    id: symbol_table::GlobalSymbol,
    size: usize,
    materialize: impl FnOnce(u32) -> Fut,
) -> anyhow::Result<runners::cache::ArchivePin>
where
    Fut: std::future::Future<Output = rt::errors::Result<runners::Archive>>,
{
    charge_load(limiter, size)?;
    let mut initialized_here = false;
    cell.get_or_try_init(|| async {
        let max_meta_size = limiter.get_remaining_memory();
        let archive = materialize(max_meta_size).await?;
        assert_eq!(
            u32_into_usize(archive.total_size),
            size,
            "materialized archive size differs from the charged size"
        );
        assert!(
            archive.meta_size <= max_meta_size,
            "materialized archive metadata exceeds the preflight budget"
        );
        initialized_here = true;
        Ok::<_, rt::errors::Error>(runners::ArchiveCache::new(id, archive))
    })
    .await?;
    let pin = runners::cache::pin_of(cell);
    assert_eq!(
        u32_into_usize(pin.total_size()),
        size,
        "materialized archive size differs from the charged size"
    );
    if initialized_here {
        charge_load_post(limiter, &pin).expect("preflighted runner metadata charge must succeed");
    } else {
        charge_load_post(limiter, &pin)?;
    }
    record_charged_load(loaded, det_fingerprint, pin.clone());
    Ok(pin)
}

/// The **load action**: the single way any runner enters a VM.
///
/// 1. already in the VM's loaded set -> free, done;
/// 2. else charge a slot (`MAX_RUNNERS`) and `RUNNER_LOAD_COST + size + metadata` to
///    `limiter` -- either refusal is the same OOM -- then
///    materialize-or-attach the content, insert the pin, fold the det
///    fingerprint.
///
/// `custom:` runners resolve against the loaded set *only*: they enter it via
/// `RegisterRunner` or an inherited grant (both insert directly), so a `custom:`
/// id that is not already loaded here is a malformed-runner error -- never a
/// registry lookup.
pub(crate) async fn load_action(
    supervisor: &rt::supervisor::Supervisor,
    limiter: &rt::memlimiter::Limiter,
    loaded: &mut runners::cache::LoadedSet,
    det_fingerprint: Option<&mut sha3::Sha3_256>,
    resolved: Resolved,
) -> anyhow::Result<runners::cache::ArchivePin> {
    if let Some(pin) = loaded.get(resolved.id) {
        log_runner_load(resolved.id, pin.total_size(), "cached");
        record_runner_load(supervisor, resolved.id, pin.total_size(), "cached").await;
        return Ok(pin.clone());
    }
    check_runner_slot(loaded)?;

    let Resolved { id, kind } = resolved;
    if matches!(kind, ResolvedKind::Custom) {
        return Err(runners::malformed_runner_error(format!(
            "custom runner {id} is not registered in this execution scope"
        ))
        .into());
    }
    let cell = supervisor.runner_cache.cell(id);
    if cell.initialized() {
        let pin = attach_load(
            limiter,
            loaded,
            det_fingerprint,
            runners::cache::pin_of(cell),
        )?;
        record_runner_load(supervisor, id, pin.total_size(), "charged").await;
        return Ok(pin);
    }
    let pin = match kind {
        ResolvedKind::Custom => unreachable!(),
        ResolvedKind::Disk { name, hash } => {
            // Miss: learn the size from the file, charge, then materialize (so the
            // charge precedes the resident copy).
            let mut path = supervisor.runner_cache.runners_path().to_owned();
            runners::append_runner_subpath(name.as_str(), &hash.to_gvm32(), &mut path);
            path.set_extension("zip");
            if !path.exists() {
                return Err(rt::errors::Error::internal(format!(
                    "runner {} not found",
                    UserLogStr(id.as_str())
                ))
                .into());
            }
            let charged_size = std::fs::metadata(&path)
                .with_ctx(|| format!("reading size of runner archive for {id}"))?
                .len()
                .into_int_downcast_panicking();
            materialize_load(
                limiter,
                loaded,
                det_fingerprint,
                cell,
                id,
                charged_size,
                |max_meta_size| async move {
                    let data = bytes::Bytes::from(
                        tokio::fs::read(&path)
                            .await
                            .with_ctx(|| format!("reading runner archive for {id}"))?,
                    );
                    runners::Archive::from_zip_bytes(data, max_meta_size)
                        .with_ctx(|| format!("parsing zip archive for {id}"))
                },
            )
            .await?
        }
        ResolvedKind::Chain { address, on, slot } => {
            let mode = on.host_storage_type().ok_or_else(|| {
                runners::malformed_runner_error(
                    "deploy-state chain runner is not available on chain",
                )
            })?;
            let mut storage = rt::vm::storage::Storage::new(
                address,
                supervisor.get_storage_limiter(),
                limiter.clone(),
                crate::wasi::genlayer_sdk::StorageHostHolder(
                    supervisor.host.clone(),
                    crate::wasi::genlayer_sdk::ReadToken {
                        account: address,
                        mode,
                    },
                ),
            );
            let dep_major = storage
                .read_major()
                .await
                .with_ctx(|| format!("reading major for chain runner {id}"))?;
            let node_major = genvm_common::version::CURRENT.major;
            if u16::from(dep_major) != node_major {
                return Err(rt::errors::vm_error!(
                    public_abi::VmError::invalid_contract().major_mismatch(),
                    "chain runner {id} major {dep_major} != node major {node_major}"
                )
                .into());
            }
            // Charge the content before fetching it; parsing determines the metadata charge.
            let code_size = storage
                .read_code_len(slot)
                .await
                .with_ctx(|| format!("reading chain runner code length for {id}"))?;
            materialize_load(
                limiter,
                loaded,
                det_fingerprint,
                cell,
                id,
                code_size.into_int_comptime(),
                |max_meta_size| async move {
                    let code = storage
                        .read_code_blob(slot, code_size)
                        .await
                        .with_ctx(|| format!("reading chain runner code for {id}"))?;
                    runners::parse(bytes::Bytes::from(code), max_meta_size)
                        .with_ctx(|| format!("parsing chain runner for {id}"))
                },
            )
            .await?
        }
    };
    record_runner_load(supervisor, id, pin.total_size(), "charged").await;
    Ok(pin)
}

/// Inherit-at-spawn load action for a granted custom runner: the child already
/// holds the pin (carried in `SingleVMData`), so this attaches to it -- charging
/// the child's limiter and inserting into the child's loaded set.
/// Idempotent: a grant equal to the child's `custom:` entry point is loaded once.
pub(crate) fn inherit_load(
    limiter: &rt::memlimiter::Limiter,
    loaded: &mut runners::cache::LoadedSet,
    det_fingerprint: Option<&mut sha3::Sha3_256>,
    pin: runners::cache::ArchivePin,
) -> anyhow::Result<()> {
    if loaded.contains(pin.runner_id()) {
        log_runner_load(pin.runner_id(), pin.total_size(), "cached");
        return Ok(());
    }
    check_runner_slot(loaded)?;
    attach_load(limiter, loaded, det_fingerprint, pin)?;
    Ok(())
}

/// Registers `code` as a `custom:<hash>` runner via the load action against the
/// current VM. The error ladder (spec: `RegisterRunner` error
/// guarantees), in check order:
///
/// 1. already in this VM's loaded set -> free no-op, same id;
/// 2. the VM is at `MAX_RUNNERS`, or `RUNNER_LOAD_COST + code.len()` does not
///    fit its budget -> OOM error, nothing charged or registered;
/// 3. parse (attach to a live registry entry, or parse and insert) -> a parse
///    failure is a deterministic invalid-contract error; the charge is retained
///    (released with the VM like any charge) and the runner is not in the loaded
///    set, hence not resolvable; insufficient metadata budget raises OOM;
/// 4. success -> metadata charged, pin inserted into the loaded set, canonical id returned.
///
/// The registered code length equals the archive `total_size`, so the charge
/// equals a later re-register's or an inherit's. A malformed `code` never enters
/// the weak registry (parse runs before insert), so the attach shortcut cannot
/// mask a parse error -- outcomes depend only on the bytes, never cache state.
pub(crate) async fn register_runner_load(
    supervisor: &rt::supervisor::Supervisor,
    limiter: &rt::memlimiter::Limiter,
    loaded: &mut runners::cache::LoadedSet,
    det_fingerprint: Option<&mut sha3::Sha3_256>,
    code: bytes::Bytes,
) -> anyhow::Result<symbol_table::GlobalSymbol> {
    let hash = runners::custom_runner_hash(&code);
    let id = runners::Id::Custom { hash }.canonical();
    let was_loaded = loaded.get(id).map(|pin| pin.total_size());
    let id = register_runner_load_into(
        &supervisor.custom_runners,
        limiter,
        loaded,
        det_fingerprint,
        code,
    )
    .await?;
    let (status, size) = match was_loaded {
        Some(size) => ("cached", size),
        None => (
            "charged",
            loaded.get(id).map(|pin| pin.total_size()).unwrap_or(0),
        ),
    };
    record_runner_load(supervisor, id, size, status).await;
    Ok(id)
}

/// Core of [`register_runner_load`], parameterized by the weak registry for
/// testability.
async fn register_runner_load_into(
    registry: &runners::cache::WeakCache,
    limiter: &rt::memlimiter::Limiter,
    loaded: &mut runners::cache::LoadedSet,
    det_fingerprint: Option<&mut sha3::Sha3_256>,
    code: bytes::Bytes,
) -> anyhow::Result<symbol_table::GlobalSymbol> {
    let hash = runners::custom_runner_hash(&code);
    let id = runners::Id::Custom { hash }.canonical();

    if let Some(pin) = loaded.get(id) {
        log_runner_load(id, pin.total_size(), "cached");
        return Ok(id);
    }
    check_runner_slot(loaded)?;

    let cell = registry.cell(id);
    materialize_load(
        limiter,
        loaded,
        det_fingerprint,
        cell,
        id,
        code.len(),
        |max_meta_size| async move { runners::parse(code, max_meta_size) },
    )
    .await?;
    Ok(id)
}

/// Maps a file (or, when `file` ends with `/`, a directory subtree) from a
/// runner archive into the VM filesystem at `to`. Mirrors [`InitAction::MapFile`]
/// so the runtime `MapFile` `gl_call` behaves identically.
pub(crate) fn map_archive_file(
    preview1: &mut crate::wasi::preview1::Context,
    limiter: &rt::memlimiter::Limiter,
    arch: &runners::ArchiveCache,
    file: &str,
    to: &str,
) -> anyhow::Result<()> {
    if file.ends_with("/") {
        let is_root = file == "/";

        let range = if is_root {
            arch.files.data.range::<str, std::ops::RangeFull>(..)
        } else {
            arch.files.data.range(String::from(file)..)
        };

        let must_start_with: &str = if is_root { "" } else { file };

        for (name, file_contents) in range {
            if name.ends_with("/") {
                continue;
            }

            if !name.starts_with(must_start_with) {
                log_trace!(
                    from = file,
                    to = to,
                    name = name,
                    must_start_with = must_start_with;
                    "aborting file mapping"
                );
                break;
            }

            let mut name_in_fs = String::from(to);
            if !name_in_fs.ends_with("/") {
                name_in_fs.push('/');
            }
            name_in_fs.push_str(&name[must_start_with.len()..]);

            check_mapping_target(&name_in_fs)?;

            let name_len: u32 = name_in_fs.len().into_int_downcast_panicking();
            if !limiter.consume(memory_limiter_consts::FILE_MAPPING + name_len) {
                return Err(
                    rt::errors::Error::vm(abi::consts::VmError::out_of().memory().val()).into(),
                );
            }

            preview1.map_file(&name_in_fs, file_contents.clone())?;
        }
    } else {
        check_mapping_target(to)?;

        let to_len: u32 = to.len().into_int_downcast_panicking();
        if !limiter.consume(memory_limiter_consts::FILE_MAPPING + to_len) {
            return Err(
                rt::errors::Error::vm(abi::consts::VmError::out_of().memory().val()).into(),
            );
        }

        preview1.map_file(to, arch.get_file(file)?)?;
    }

    Ok(())
}

/// Maps one of an already-resolved `runner`'s files into `preview1` at runtime.
/// This keeps all runner-loading knowledge in this module: callers (e.g. the
/// `MapFile` `gl_call`) resolve the id and delegate, instead of stitching the
/// archive loading together themselves.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn map_runner_file(
    supervisor: &rt::supervisor::Supervisor,
    preview1: &mut crate::wasi::preview1::Context,
    limiter: &rt::memlimiter::Limiter,
    loaded: &mut runners::cache::LoadedSet,
    det_fingerprint: Option<&mut sha3::Sha3_256>,
    runner: runners::Id,
    path_in_runner: &str,
    path_in_vfs: &str,
) -> anyhow::Result<()> {
    // The load action pins the archive into the VM's loaded set, keeping its
    // backing bytes (which the mapped files share) resident for the VM's life.
    let arch = load_action(supervisor, limiter, loaded, det_fingerprint, runner.into()).await?;
    map_archive_file(preview1, limiter, &arch, path_in_runner, path_in_vfs)?;
    Ok(())
}

impl Ctx<'_, '_> {
    async fn resolve_runner(&self, id: &str) -> anyhow::Result<Resolved> {
        let limiter = self.vm.store.data().limits.clone();
        resolve_runner(self.supervisor, &limiter, &self.topmost_runner_id, id).await
    }

    async fn get_arch(
        &mut self,
        resolved: Resolved,
    ) -> anyhow::Result<(symbol_table::GlobalSymbol, runners::cache::ArchivePin)> {
        // A `Depends`/`With` in a runner.json goes through the load action, so a
        // `custom:` dependency resolves against this VM's loaded set only --
        // a granted `custom:` runner cannot pull in a non-granted one.
        let id = resolved.id;
        let is_det = self.vm.config_copy.permissions.deterministic;
        let data = self.vm.store.data_mut();
        let limiter = data.limits.clone();
        let crate::wasi::genlayer_sdk::Context { loaded, data, .. } =
            &mut data.genlayer_ctx.genlayer_sdk;
        let det_fingerprint = is_det.then_some(&mut data.det_subvm_hashes);
        let pin = load_action(self.supervisor, &limiter, loaded, det_fingerprint, resolved).await?;
        Ok((id, pin))
    }

    async fn load_modules(
        &self,
        current: symbol_table::GlobalSymbol,
        path: &std::sync::Arc<str>,
    ) -> anyhow::Result<Option<rt::DetNondet<wasmtime::Module>>> {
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
        if !self.supervisor.runner_cache.has_in_all(id, hash) {
            return Ok(None);
        }

        let special_name = caching::path_in_zip_to_hash(path);
        let Some(cache_dir) = &self.supervisor.wasm_mod_cache.cache_dir else {
            return Ok(None);
        };

        let mut cache_dir = cache_dir.to_owned();
        cache_dir.push(caching::PRECOMPILE_DIR_NAME);
        runners::append_runner_subpath(id, hash, &mut cache_dir);
        cache_dir.push(special_name);

        let det_mod = cache_dir.with_extension(caching::DET_NON_DET_PRECOMPILED_SUFFIX.det);

        if !det_mod.exists() {
            return Ok(None);
        }

        cache_dir.set_extension(caching::DET_NON_DET_PRECOMPILED_SUFFIX.non_det);
        let non_det_mod = cache_dir;

        if !non_det_mod.exists() {
            return Ok(None);
        }

        self.supervisor
            .shared_data
            .metrics
            .supervisor
            .precompile_hits
            .increment();

        let deserialize = |engine: &wasmtime::Engine, file: std::path::PathBuf| {
            let engine = engine.clone();
            super::compilation::run_blocking(move || unsafe {
                wasmtime::Module::deserialize_file(&engine, &file)
            })
        };

        Ok(Some(rt::DetNondet {
            det: deserialize(&self.supervisor.engines.det, det_mod)
                .await
                .with_context(|| format!("deserializing det module {path:?} of {current}"))?,
            non_det: deserialize(&self.supervisor.engines.non_det, non_det_mod)
                .await
                .with_context(|| format!("deserializing non-det module {path:?} of {current}"))?,
        }))
    }

    async fn link_wasm(
        &mut self,
        contents: bytes::Bytes,
        current: symbol_table::GlobalSymbol,
        path: &std::sync::Arc<str>,
    ) -> anyhow::Result<sync::DArc<rt::DetNondet<wasmtime::Module>>> {
        let mut wasm_key = String::from(current.as_str());
        wasm_key.push(':');
        wasm_key.push_str(path);

        let wasm_key = symbol_table::GlobalSymbol::from(wasm_key);

        let ret_mod = self
            .supervisor
            .wasm_mod_cache
            .wasm_modules_cache
            .get_or_create(wasm_key, || async {
                match self.load_modules(current, path).await {
                    Ok(Some(loaded)) => return Ok(loaded),
                    Ok(None) => {}
                    Err(e) => {
                        log_error!(@operator, path:? = path, error:ah = e; "failed to load precompiled wasm module, recompiling");
                    }
                }

                self.supervisor
                    .compile_wasm(contents.clone(), wasm_key.as_str())
                    .await
                    .with_context(|| {
                        format!(
                            "compiling wasm {} of {current}",
                            user_format(format_args!("{path:?}"))
                        )
                    })
            })
            .await?;

        Ok(ret_mod)
    }

    pub async fn apply(
        &mut self,
        action: &runners::InitAction,
        current: symbol_table::GlobalSymbol,
        current_runner_arch: &runners::ArchiveCache,
    ) -> anyhow::Result<Option<wasmtime::Instance>> {
        use runners::InitAction;

        #[derive(Clone)]
        enum RunnerArchive<'a> {
            Borrowed(&'a runners::ArchiveCache),
            Owned(runners::cache::ArchivePin),
        }

        impl<'a> std::ops::Deref for RunnerArchive<'a> {
            type Target = runners::ArchiveCache;

            fn deref(&self) -> &Self::Target {
                match self {
                    Self::Borrowed(arch) => arch,
                    Self::Owned(arch) => arch,
                }
            }
        }

        enum Work<'a> {
            SetState {
                current: symbol_table::GlobalSymbol,
                current_runner_arch: RunnerArchive<'a>,
                contexts: VecDeque<String>,
            },
            Action(InitAction),
        }

        let context_capture = self.supervisor.shared_data.debug_mode.capture();
        let next_context = |contexts: &VecDeque<String>, context: String| {
            next_action_context(context_capture, contexts, context)
        };

        let apply_contexts = |mut err: anyhow::Error, contexts: &VecDeque<String>| {
            for context in contexts.iter().rev() {
                err = err.context(context.clone());
            }
            err
        };
        macro_rules! try_context {
            ($expr:expr, $contexts:expr) => {
                match $expr {
                    Ok(v) => v,
                    Err(e) => return Err(apply_contexts(e.into(), $contexts)),
                }
            };
        }

        let mut current = current;
        let mut current_runner_arch = RunnerArchive::Borrowed(current_runner_arch);
        let mut contexts = VecDeque::new();
        let mut stack = vec![Work::Action(action.clone())];

        while let Some(work) = stack.pop() {
            let action = match work {
                Work::SetState {
                    current: next_current,
                    current_runner_arch: next_arch,
                    contexts: next_contexts,
                } => {
                    current = next_current;
                    current_runner_arch = next_arch;
                    contexts = next_contexts;
                    continue;
                }
                Work::Action(action) => action,
            };

            match action {
                InitAction::MapFile { to, file } => {
                    let limiter = self.vm.store.data_mut().limits.clone();
                    let preview1 = &mut self.vm.store.data_mut().genlayer_ctx_mut().preview1;
                    try_context!(
                        map_archive_file(preview1, &limiter, &current_runner_arch, &file, &to),
                        &contexts
                    );
                }
                InitAction::AddEnv { name, val } => {
                    try_context!(self.env.set_patching(&name, &val), &contexts);
                }
                InitAction::SetArgs(args) => {
                    try_context!(
                        self.vm
                            .store
                            .data_mut()
                            .genlayer_ctx_mut()
                            .preview1
                            .set_args(&args),
                        &contexts
                    );
                }
                InitAction::LinkWasm(path) => {
                    let contents = try_context!(
                        current_runner_arch.get_file(&path).with_ctx(|| format!(
                            "getting file {}",
                            user_format(format_args!("{path:?}"))
                        )),
                        &contexts
                    );

                    let module = try_context!(
                        self.link_wasm(contents, current, &path)
                            .await
                            .with_context(|| format!(
                                "linking wasm {}",
                                user_format(format_args!("{path:?}"))
                            )),
                        &contexts
                    );
                    let module =
                        module.into_gep(|x| x.get(self.vm.config_copy.permissions.deterministic));

                    let instance = {
                        let instance = try_context!(
                            self.vm
                                .linker
                                .instantiate_async(&mut self.vm.store, &module)
                                .await
                                .map_err(classify_instantiate_error)
                                .with_context(|| format!(
                                    "instantiating {}",
                                    user_format(format_args!("{path:?}"))
                                )),
                            &contexts
                        );
                        let name = try_context!(
                            module.name().ok_or_else(|| {
                                rt::errors::vm_error!(
                                    public_abi::VmError::invalid_contract().wasm().linking(),
                                    "can't link unnamed module {} of {current}",
                                    user_format(format_args!("{path:?}"))
                                )
                            }),
                            &contexts
                        );
                        try_context!(
                            self.vm
                                .linker
                                .instance(&mut self.vm.store, name, instance)
                                .map_err(|e| {
                                    rt::errors::Error::wrap(
                                        public_abi::VmError::invalid_contract().wasm().linking(),
                                        e,
                                    )
                                })
                                .with_ctx(|| {
                                    format!(
                                        "linking instance {} for {}",
                                        UserLogStr(name),
                                        user_format(format_args!("{path:?}"))
                                    )
                                }),
                            &contexts
                        );
                        instance
                    };
                    match instance.get_typed_func::<(), ()>(&mut self.vm.store, "_initialize") {
                        Err(_) => {}
                        Ok(func) => {
                            log_info!(runner = current_runner_arch.runner_id().as_str(), path = path; "calling _initialize");
                            try_context!(
                                func.call_async(&mut self.vm.store, ())
                                    .await
                                    .map_err(|e| reject_init_return(e)
                                        .map_or_else(|returned| returned, anyhow::Error::from)),
                                &contexts
                            );
                        }
                    }
                }
                InitAction::StartWasm(path) => {
                    try_context!(
                        self.vm
                            .store
                            .data_mut()
                            .genlayer_ctx_mut()
                            .preview1
                            .set_env(&self.env),
                        &contexts
                    );
                    let contents = try_context!(
                        current_runner_arch.get_file(&path).with_ctx(|| format!(
                            "getting file {}",
                            user_format(format_args!("{path:?}"))
                        )),
                        &contexts
                    );
                    let module = try_context!(
                        self.link_wasm(contents, current, &path)
                            .await
                            .with_context(|| format!(
                                "linking wasm {}",
                                user_format(format_args!("{path:?}"))
                            )),
                        &contexts
                    );

                    let module =
                        module.into_gep(|x| x.get(self.vm.config_copy.permissions.deterministic));

                    return Ok(Some(try_context!(
                        self.vm
                            .linker
                            .instantiate_async(&mut self.vm.store, &module)
                            .await
                            .map_err(classify_instantiate_error)
                            .with_context(|| format!(
                                "instantiating {}",
                                user_format(format_args!("{path:?}"))
                            )),
                        &contexts
                    )));
                }
                InitAction::When { cond, action: next } => {
                    if (cond == runners::WasmMode::Det)
                        == self.vm.config_copy.permissions.deterministic
                    {
                        stack.push(Work::Action(*next));
                    }
                }
                InitAction::Seq(vec) => {
                    for act in vec.into_iter().rev() {
                        stack.push(Work::Action(act));
                    }
                }
                InitAction::With {
                    runner: uid,
                    action: next,
                } => {
                    let resolved = try_context!(self.resolve_runner(&uid).await, &contexts);
                    let (uid, new_arch) = try_context!(self.get_arch(resolved).await, &contexts);

                    let old_current = current;
                    let old_arch = current_runner_arch.clone();
                    let old_contexts = contexts.clone();

                    let next_contexts = next_context(&contexts, format!("With {uid}"));

                    stack.push(Work::SetState {
                        current: old_current,
                        current_runner_arch: old_arch,
                        contexts: old_contexts,
                    });
                    stack.push(Work::Action(*next));
                    stack.push(Work::SetState {
                        current: uid,
                        current_runner_arch: RunnerArchive::Owned(new_arch),
                        contexts: next_contexts,
                    });
                }
                InitAction::Depends(uid) => {
                    let resolved = try_context!(self.resolve_runner(&uid).await, &contexts);

                    if self.visited.insert(resolved.id) {
                        let uid = resolved.id;
                        log_trace!(uid = uid; "adding dependency");

                        let (uid, new_arch) = try_context!(
                            self.get_arch(resolved)
                                .await
                                .with_context(|| format!("getting archive for {uid}")),
                            &contexts
                        );

                        let new_action = try_context!(
                            new_arch
                                .get_actions()
                                .await
                                .with_ctx(|| format!("loading {uid} runner.json")),
                            &contexts
                        );

                        let old_current = current;
                        let old_arch = current_runner_arch.clone();
                        let old_contexts = contexts.clone();

                        let next_contexts =
                            next_context(&contexts, format!("applying Depends {uid}"));

                        stack.push(Work::SetState {
                            current: old_current,
                            current_runner_arch: old_arch,
                            contexts: old_contexts,
                        });
                        stack.push(Work::Action((*new_action).clone()));
                        stack.push(Work::SetState {
                            current: uid,
                            current_runner_arch: RunnerArchive::Owned(new_arch),
                            contexts: next_contexts,
                        });
                    }
                }
            }
        }

        Ok(None)
    }
}

#[cfg(test)]
#[path = "actions_test.rs"]
mod tests;
