//! Whose work this process claims.
//!
//! A process serving some tenants of a store that other processes share (a
//! shared service while another instance hands over to it, say) must not wake
//! or launch another tenant's runs: it has neither that tenant's credential
//! keys nor the fleet's routing for them. By default every tenant's work is
//! claimed, as by a process that has its store to itself.

use std::sync::{Arc, RwLock};

static TENANTS: RwLock<Option<Arc<[String]>>> = RwLock::new(None);

/// Claim only `tenants`' wakes and launches from now on. Set at boot, and
/// again whenever the tenants a process serves change.
pub fn set_claim_tenants(tenants: Vec<String>) {
    *TENANTS.write().unwrap_or_else(|e| e.into_inner()) = Some(tenants.into());
}

/// The tenants whose work this process claims now; `None` for every tenant.
pub fn claim_tenants() -> Option<Arc<[String]>> {
    TENANTS.read().unwrap_or_else(|e| e.into_inner()).clone()
}
