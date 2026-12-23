pub mod backends;
pub mod mcp;

// Re-export module paths for backwards-compatible imports.
pub use mcp::{adapter, client, http, stdio};

pub use backends::{
    AcpClientConfig, AcpStdioClient, CodexAppServerClient, CodexClientConfig, ExternalAgentClient,
    ExternalBackendConfig, ExternalBackendKind, ExternalModelOption, ExternalSessionSummary,
};
pub use mcp::{
    HttpMcpClient, McpClient, McpToolAdapter, StdioMcpClient, connect_and_register_mcp_servers,
};
