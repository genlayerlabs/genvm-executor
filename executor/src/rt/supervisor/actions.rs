use std::collections::{BTreeMap, HashSet};

use crate::int_traits::*;
use crate::{public_abi, rt, runners, wasi};

use genlayer_calldata::elide::UserLogStr;
use genlayer_sdk::abi;
use genvm_common::internal_constants::{memory_limiter_consts, top_limits};
use genvm_common::*;
use rt::errors::ResultExt as _;

mod linearize;
mod resolve;
mod run;

pub(crate) use resolve::resolve_runner_id;
use resolve::{Resolved, ResolvedKind};

pub struct Ctx<'a, 'b> {
    pub env: runners::actions::Env,
    pub visited: HashSet<symbol_table::GlobalSymbol>,
    pub topmost_runner_id: runners::Id,
    pub supervisor: &'a rt::supervisor::Supervisor,
    pub vm: &'b mut rt::vm::VMBase,
}

impl Ctx<'_, '_> {
    /// Applies `action` of the already loaded `runner`: loads every runner it
    /// reaches before running any wasm
    pub async fn apply(
        &mut self,
        action: &runners::InitAction,
        runner: runners::cache::ArchivePin,
    ) -> anyhow::Result<wasmtime::Instance> {
        let linear = self.linearize(action, runner).await?;
        self.run(linear).await
    }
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

#[cfg(test)]
#[path = "actions_test.rs"]
mod tests;
