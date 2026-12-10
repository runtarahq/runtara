//! How an MCP request is bound to a tenant.
//!
//! Decided by the transport's auth middleware from the path and the
//! deployment, never from the caller's memberships, so the tools a caller is
//! shown do not change when they join or leave a workspace.

/// How an MCP request is bound to a tenant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpTenancy {
    /// The connection acts in one tenant: `/mcp/{tenant}`, or bare `/mcp`
    /// where it can be no other (one served tenant, or a provider without
    /// members). Tools take no `workspace_id`.
    Fixed(String),
    /// Bare `/mcp` on a process serving several tenants through an identity
    /// provider: each workspace tool names its tenant in a required
    /// `workspace_id`, verified on every call as a REST request naming that
    /// tenant is.
    PerCall,
}
