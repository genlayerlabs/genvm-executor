use crate::{rt, runners};

use genlayer_calldata::elide::UserLogStr;
use genvm_common::*;
use rt::errors::ResultExt as _;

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
    pub(super) id: symbol_table::GlobalSymbol,
    pub(super) kind: ResolvedKind,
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
/// ([`super::Ctx`]) and runtime `gl_call`s ([`super::load_action`]).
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
