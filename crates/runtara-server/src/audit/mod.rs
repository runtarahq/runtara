//! Local audit-event recording (re-exported from `runtara-admin`).
//!
//! runtara writes audit events to its own per-tenant `audit_events` table: who
//! (`actor_user_id`, the subject) did what (`event_type`) to which resource. See
//! `docs/users.md` for the events of who belongs.

pub use runtara_admin::audit::{AuditEvent, SOURCE, emit};
