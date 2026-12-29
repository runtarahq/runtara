//! MCP (Model Context Protocol) server for Runtara Runtime.
//!
//! Exposes workflow authoring, Spaces organization, execution monitoring,
//! operations inbox, connections, and agent discovery via Streamable HTTP transport.

mod per_call;
pub mod server;
mod session_store;
mod tenancy;
pub mod tool_permissions;
pub mod tools;
mod workspaces;

pub use server::create_mcp_router;
pub use session_store::{ValkeyMcpSessionStore, scope_session_tenant};
pub use tenancy::McpTenancy;
