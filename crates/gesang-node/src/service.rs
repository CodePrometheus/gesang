//! Background service generators for Linux (`systemd --user`) and macOS (`launchd`).

use std::{
    fs,
    path::{Path, PathBuf},
};

use crate::error::{NodeError, Result};

/// Target init/service manager platform for generated unit files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServicePlatform {
    /// macOS `launchd` LaunchAgent wrapped with `/usr/bin/caffeinate -dimsu`.
    Macos,
    /// Linux `systemd --user` service unit with hardening directives.
    Linux,
}

impl ServicePlatform {
    /// Returns the host's default platform.
    #[must_use]
    pub const fn host_default() -> Self {
        if cfg!(target_os = "macos") {
            Self::Macos
        } else {
            Self::Linux
        }
    }

    /// Returns the standard per-user installation path for this platform's unit file.
    #[must_use]
    pub fn default_install_path(self) -> PathBuf {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_owned());
        match self {
            Self::Macos => PathBuf::from(home).join("Library/LaunchAgents/dev.gesang.node.plist"),
            Self::Linux => PathBuf::from(home).join(".config/systemd/user/gesang-node.service"),
        }
    }
}

/// Renders a hardened `systemd --user` service unit for `gesang-node run`.
pub fn generate_systemd_unit(
    exe_path: &Path,
    state_dir: &Path,
    adapter: &str,
    workspace_roots: &[PathBuf],
) -> Result<String> {
    let mut args = vec![
        systemd_quote(&exe_path.to_string_lossy())?,
        "run".to_owned(),
        "--state-dir".to_owned(),
        systemd_quote(&state_dir.to_string_lossy())?,
        "--adapter".to_owned(),
        systemd_quote(adapter)?,
    ];
    for root in workspace_roots {
        args.push("--workspace-root".to_owned());
        args.push(systemd_quote(&root.to_string_lossy())?);
    }
    let exec_start = args.join(" ");
    Ok(format!(
        "[Unit]\n\
Description=gesang-node outbound multi-host connector\n\
After=network-online.target\n\
Wants=network-online.target\n\
\n\
[Service]\n\
Type=simple\n\
ExecStart={exec_start}\n\
Restart=always\n\
RestartSec=3\n\
NoNewPrivileges=true\n\
PrivateTmp=true\n\
\n\
[Install]\n\
WantedBy=default.target\n"
    ))
}

/// Renders a macOS `launchd` LaunchAgent plist wrapping `gesang-node run` under `caffeinate`.
pub fn generate_launchd_plist(
    exe_path: &Path,
    state_dir: &Path,
    adapter: &str,
    workspace_roots: &[PathBuf],
) -> Result<String> {
    let exe_str = exe_path.to_string_lossy();
    let state_str = state_dir.to_string_lossy();
    reject_control_chars(&exe_str)?;
    reject_control_chars(&state_str)?;
    reject_control_chars(adapter)?;
    let mut argv = vec![
        "/usr/bin/caffeinate".to_owned(),
        "-dimsu".to_owned(),
        exe_str.into_owned(),
        "run".to_owned(),
        "--state-dir".to_owned(),
        state_str.into_owned(),
        "--adapter".to_owned(),
        adapter.to_owned(),
    ];
    for root in workspace_roots {
        let root_str = root.to_string_lossy();
        reject_control_chars(&root_str)?;
        argv.push("--workspace-root".to_owned());
        argv.push(root_str.into_owned());
    }
    let program_args = argv
        .iter()
        .map(|arg| format!("        <string>{}</string>", xml_escape(arg)))
        .collect::<Vec<_>>()
        .join("\n");
    let log_dir = state_dir.join("logs");
    let stdout_log = xml_escape(&log_dir.join("gesang-node.out.log").to_string_lossy());
    let stderr_log = xml_escape(&log_dir.join("gesang-node.err.log").to_string_lossy());
    Ok(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n\
<dict>\n\
    <key>Label</key>\n\
    <string>dev.gesang.node</string>\n\
    <key>ProgramArguments</key>\n\
    <array>\n\
{program_args}\n\
    </array>\n\
    <key>RunAtLoad</key>\n\
    <true/>\n\
    <key>KeepAlive</key>\n\
    <true/>\n\
    <key>StandardOutPath</key>\n\
    <string>{stdout_log}</string>\n\
    <key>StandardErrorPath</key>\n\
    <string>{stderr_log}</string>\n\
</dict>\n\
</plist>\n"
    ))
}

/// Writes the rendered service file to its standard per-user path, creating parent directories.
pub fn install_service_file(platform: ServicePlatform, content: &str) -> Result<PathBuf> {
    let target = platform.default_install_path();
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|source| NodeError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    fs::write(&target, content).map_err(|source| NodeError::Io {
        path: target.clone(),
        source,
    })?;
    Ok(target)
}

fn reject_control_chars(value: &str) -> Result<()> {
    if value.chars().any(|ch| ch.is_control() || ch == '\0') {
        return Err(NodeError::InvalidConfig(
            "service unit arguments must not contain control characters or newlines".into(),
        ));
    }
    Ok(())
}

fn systemd_quote(value: &str) -> Result<String> {
    reject_control_chars(value)?;
    let needs_quotes = value.is_empty()
        || value
            .chars()
            .any(|ch| ch.is_whitespace() || matches!(ch, '"' | '\'' | '\\' | '$' | '%'));
    if !needs_quotes {
        return Ok(value.to_owned());
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '%' => out.push_str("%%"),
            '$' => out.push_str("$$"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    Ok(out)
}

fn xml_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}
