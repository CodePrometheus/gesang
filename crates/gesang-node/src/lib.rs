//! Universal outbound multi-host agent daemon with pluggable CLI, lifecycle-hook, and workspace-multiplexer drivers.

pub mod autonomy;
pub mod claude;
pub mod credentials;
pub mod error;
pub mod hook_server;
pub mod orca;
pub mod service;
pub mod tunnel;
pub mod upgrade;
pub mod workspace;

pub use claude::{
    ClaudeAdapter, PendingResolution, install_claude_hooks, merge_claude_hooks_settings,
    run_hook_client,
};
pub use credentials::{
    HookEndpoint, NodeCredentials, default_state_dir, load_credentials, load_hook_endpoint,
    save_credentials, save_hook_endpoint,
};
pub use error::{NodeError, Result};
pub use hook_server::{HookServer, start_hook_server};
pub use orca::OrcaAdapter;
pub use service::{
    ServicePlatform, generate_launchd_plist, generate_systemd_unit, install_service_file,
};
pub use tunnel::{AdapterMode, RunNodeOptions, enroll_with_hub, run_node_daemon};
pub use upgrade::{
    compute_sha256_hex, current_node_version, current_target_triple, download_and_stage_upgrade,
    exec_self_replace, run_cli_upgrade, run_doctor,
};
pub use workspace::WorkspaceAllowlist;
