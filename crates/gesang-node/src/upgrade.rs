//! Atomic same-directory temp-inode OTA upgrade, Unix `execv` hot swap, and `doctor` diagnostics.

use std::{
    fmt::Write as _,
    fs::{self, File},
    io::Write as _,
    path::{Path, PathBuf},
};

use gesang_api::{HubVersionResponse, ReleaseArtifactEntry, ReleaseManifest};
use reqwest::header::AUTHORIZATION;
use sha2::{Digest as _, Sha256};

use crate::{
    credentials::{constant_time_eq, load_credentials},
    error::{NodeError, Result},
};

/// Returns the compile-time target triple for this `gesang-node` binary.
#[must_use]
pub const fn current_target_triple() -> &'static str {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "aarch64-apple-darwin"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "x86_64-apple-darwin"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "musl"))]
    {
        "x86_64-unknown-linux-musl"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64", target_env = "musl"))]
    {
        "aarch64-unknown-linux-musl"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64", not(target_env = "musl")))]
    {
        "x86_64-unknown-linux-gnu"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64", not(target_env = "musl")))]
    {
        "aarch64-unknown-linux-gnu"
    }
    #[cfg(not(any(
        all(
            target_os = "macos",
            any(target_arch = "aarch64", target_arch = "x86_64")
        ),
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        )
    )))]
    {
        "unknown"
    }
}

/// Returns the running version string reported in `hello`.
#[must_use]
pub fn current_node_version() -> String {
    env!("CARGO_PKG_VERSION").to_owned()
}

/// Outcome metadata for a staged upgrade download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpgradeDownloadReport {
    /// True when reconstructed from a Zstd `ref_prefix` binary delta patch.
    pub used_delta: bool,
    /// Total bytes transferred over HTTP.
    pub bytes_downloaded: u64,
}

/// Downloads an artifact from `hub_url + download_path`, attempting a Zstd `ref_prefix` binary
/// delta patch first and falling back to a resumable full download, verifies SHA-256 in constant
/// time, and atomically swaps `gesang-node` (and sibling `gesang-mcp` if present).
pub async fn download_and_stage_upgrade(
    hub_url: &str,
    node_token: &str,
    download_path: &str,
    expected_sha256: &str,
    current_exe: &Path,
) -> Result<()> {
    let _ = download_and_stage_upgrade_with_report(
        hub_url,
        node_token,
        download_path,
        expected_sha256,
        current_exe,
    )
    .await?;
    Ok(())
}

/// Same as [`download_and_stage_upgrade`] but reports whether a Zstd delta was used and the
/// exact number of bytes downloaded over the wire.
pub async fn download_and_stage_upgrade_with_report(
    hub_url: &str,
    node_token: &str,
    download_path: &str,
    expected_sha256: &str,
    current_exe: &Path,
) -> Result<UpgradeDownloadReport> {
    use std::io::Read as _;

    let exe_dir = current_exe
        .parent()
        .ok_or_else(|| NodeError::Adapter("cannot resolve executable directory".into()))?;
    let pid = std::process::id();
    let download_tmp = exe_dir.join(format!(".gesang-download.{pid}.tmp"));
    let expected_norm = expected_sha256.trim().to_ascii_lowercase();
    let base_url = hub_url.trim_end_matches('/');
    let client = reqwest::Client::new();

    // 1. Try Zstd ref_prefix binary delta against the running executable.
    let artifact_name = download_path
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty() && !s.contains(".."));
    let mut used_delta = false;
    let mut bytes_downloaded: u64 = 0;
    let mut verified_bytes: Option<Vec<u8>> = None;

    if let Some(name) = artifact_name
        && let Ok(old_bytes) = fs::read(current_exe)
    {
        let base_sha = compute_sha256_hex(&old_bytes);
        let delta_url = format!("{base_url}/v1/releases/delta/{name}?base_sha256={base_sha}");
        if let Ok(resp) = client
            .get(&delta_url)
            .header(AUTHORIZATION, format!("Bearer {node_token}"))
            .send()
            .await
            && resp.status() == reqwest::StatusCode::OK
            && let Ok(patch_bytes) = resp.bytes().await
            && !patch_bytes.is_empty()
            && let Ok(mut decoder) = zstd::stream::read::Decoder::with_ref_prefix(
                std::io::BufReader::new(patch_bytes.as_ref()),
                &old_bytes,
            )
        {
            let _ = decoder.window_log_max(27);
            let mut reconstructed = Vec::new();
            if decoder.read_to_end(&mut reconstructed).is_ok() {
                let actual_hex = compute_sha256_hex(&reconstructed);
                if constant_time_eq(actual_hex.as_bytes(), expected_norm.as_bytes()) {
                    used_delta = true;
                    bytes_downloaded = patch_bytes.len() as u64;
                    verified_bytes = Some(reconstructed);
                }
            }
        }
    }

    // 2. Fallback: resumable HTTP Range full download.
    let bytes = match verified_bytes {
        Some(b) => b,
        None => {
            let url = format!("{base_url}{download_path}");
            let mut existing_len = fs::metadata(&download_tmp).map(|m| m.len()).unwrap_or(0);
            let mut req = client
                .get(&url)
                .header(AUTHORIZATION, format!("Bearer {node_token}"));
            if existing_len > 0 {
                req = req.header(reqwest::header::RANGE, format!("bytes={existing_len}-"));
            }
            let resp = req
                .send()
                .await
                .map_err(|err| NodeError::Adapter(format!("upgrade download failed: {err}")))?;
            let status = resp.status();
            let chunk = if status == reqwest::StatusCode::PARTIAL_CONTENT {
                let mut existing = fs::read(&download_tmp).unwrap_or_default();
                let tail = resp.bytes().await.map_err(|err| {
                    NodeError::Adapter(format!("failed reading upgrade range payload: {err}"))
                })?;
                bytes_downloaded = tail.len() as u64;
                existing.extend_from_slice(&tail);
                existing
            } else if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
                existing_len = 0;
                let _ = existing_len;
                let full_resp = client
                    .get(&url)
                    .header(AUTHORIZATION, format!("Bearer {node_token}"))
                    .send()
                    .await
                    .map_err(|err| NodeError::Adapter(format!("upgrade retry failed: {err}")))?;
                if !full_resp.status().is_success() {
                    return Err(NodeError::Adapter(format!(
                        "upgrade download returned HTTP {}",
                        full_resp.status()
                    )));
                }
                let data = full_resp.bytes().await.map_err(|err| {
                    NodeError::Adapter(format!("failed reading upgrade payload: {err}"))
                })?;
                bytes_downloaded = data.len() as u64;
                data.to_vec()
            } else if status.is_success() {
                let data = resp.bytes().await.map_err(|err| {
                    NodeError::Adapter(format!("failed reading upgrade payload: {err}"))
                })?;
                bytes_downloaded = data.len() as u64;
                data.to_vec()
            } else {
                return Err(NodeError::Adapter(format!(
                    "upgrade download returned HTTP {status}"
                )));
            };

            let actual_hex = compute_sha256_hex(&chunk);
            if !constant_time_eq(actual_hex.as_bytes(), expected_norm.as_bytes()) {
                return Err(NodeError::Adapter(format!(
                    "SHA-256 mismatch: expected {expected_norm}, got {actual_hex}"
                )));
            }
            chunk
        }
    };

    let mut tmp_file = File::create(&download_tmp).map_err(|source| NodeError::Io {
        path: download_tmp.clone(),
        source,
    })?;
    tmp_file.write_all(&bytes).map_err(|source| NodeError::Io {
        path: download_tmp.clone(),
        source,
    })?;
    tmp_file.sync_all().map_err(|source| NodeError::Io {
        path: download_tmp.clone(),
        source,
    })?;
    drop(tmp_file);

    let is_tarball = download_path.ends_with(".tar.gz") || download_path.ends_with(".tgz");
    if is_tarball {
        let extract_dir = exe_dir.join(format!(".gesang-extract.{pid}.tmp"));
        fs::create_dir_all(&extract_dir).map_err(|source| NodeError::Io {
            path: extract_dir.clone(),
            source,
        })?;
        let status = tokio::process::Command::new("tar")
            .args(["-xzf"])
            .arg(&download_tmp)
            .arg("-C")
            .arg(&extract_dir)
            .status()
            .await
            .map_err(|err| NodeError::Adapter(format!("failed to invoke tar: {err}")))?;
        if !status.success() {
            return Err(NodeError::Adapter(format!(
                "tar extraction exited with status {status}"
            )));
        }
        let staged_node_src = find_binary_in_dir(&extract_dir, "gesang-node")
            .ok_or_else(|| NodeError::Adapter("bundle missing gesang-node binary".into()))?;
        atomic_replace_binary(&staged_node_src, current_exe, exe_dir, "gesang-node", pid)?;
        if let Some(staged_mcp_src) = find_binary_in_dir(&extract_dir, "gesang-mcp") {
            let mcp_dest = exe_dir.join("gesang-mcp");
            let _ = atomic_replace_binary(&staged_mcp_src, &mcp_dest, exe_dir, "gesang-mcp", pid);
        }
    } else {
        atomic_replace_binary(&download_tmp, current_exe, exe_dir, "gesang-node", pid)?;
    }

    Ok(UpgradeDownloadReport {
        used_delta,
        bytes_downloaded,
    })
}

/// Replaces the current Unix process image in-place using `execv` (preserves PID).
#[cfg(unix)]
pub fn exec_self_replace(current_exe: &Path, args: &[String]) -> NodeError {
    use std::os::unix::process::CommandExt as _;
    let err = std::process::Command::new(current_exe).args(args).exec();
    NodeError::Io {
        path: current_exe.to_path_buf(),
        source: err,
    }
}

/// Non-Unix fallback returning an explicit unsupported error.
#[cfg(not(unix))]
pub fn exec_self_replace(current_exe: &Path, _args: &[String]) -> NodeError {
    NodeError::Adapter(format!(
        "in-place execv restart unsupported on this platform for {}",
        current_exe.display()
    ))
}

/// Executes `gesang-node upgrade` by fetching `/v1/releases/manifest` from the configured hub.
pub async fn run_cli_upgrade(state_dir: &Path) -> Result<String> {
    let creds = load_credentials(state_dir)?;
    let url = format!(
        "{}/v1/releases/manifest",
        creds.hub_url.trim_end_matches('/')
    );
    let client = reqwest::Client::new();
    let resp = client
        .get(&url)
        .header(
            AUTHORIZATION,
            format!("Bearer {}", creds.node_token.as_str()),
        )
        .send()
        .await
        .map_err(|err| NodeError::Adapter(format!("failed to fetch manifest: {err}")))?;
    if !resp.status().is_success() {
        return Err(NodeError::Adapter(format!(
            "manifest request returned HTTP {}",
            resp.status()
        )));
    }
    let manifest: ReleaseManifest = resp
        .json()
        .await
        .map_err(|err| NodeError::Adapter(format!("invalid manifest JSON: {err}")))?;
    let triple = current_target_triple();
    let artifact = match_artifact(&manifest, triple).ok_or_else(|| {
        NodeError::Adapter(format!("no release artifact found for target {triple}"))
    })?;
    let exe = std::env::current_exe().map_err(|source| NodeError::Io {
        path: PathBuf::from("current_exe"),
        source,
    })?;
    download_and_stage_upgrade(
        &creds.hub_url,
        creds.node_token.as_str(),
        &format!("/v1/releases/download/{}", artifact.name),
        &artifact.sha256,
        &exe,
    )
    .await?;
    kickstart_background_service();
    Ok(artifact.version.clone())
}

fn kickstart_background_service() {
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("systemctl")
            .args(["--user", "try-restart", "gesang-node.service"])
            .status();
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            let plist = PathBuf::from(home).join("Library/LaunchAgents/dev.gesang.node.plist");
            if plist.is_file()
                && let Ok(output) = std::process::Command::new("id").arg("-u").output()
                && output.status.success()
            {
                let uid = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                if !uid.is_empty() {
                    let _ = std::process::Command::new("launchctl")
                        .args(["kickstart", "-k", &format!("gui/{uid}/dev.gesang.node")])
                        .status();
                }
            }
        }
    }
}

/// Prints a human-readable health table for `gesang-node doctor`.
pub async fn run_doctor(state_dir: &Path) -> Result<()> {
    println!("gesang-node doctor");
    println!("  target:  {}", current_target_triple());
    println!("  version: {}", current_node_version());

    let creds_path = state_dir.join("credentials.json");
    match load_credentials(state_dir) {
        Ok(creds) => {
            #[cfg(unix)]
            let mode_note = {
                use std::os::unix::fs::PermissionsExt as _;
                fs::metadata(&creds_path)
                    .map(|m| format!("{:o}", m.permissions().mode() & 0o777))
                    .unwrap_or_else(|_| "unknown".to_owned())
            };
            #[cfg(not(unix))]
            let mode_note = "n/a".to_owned();
            println!(
                "  credentials: ok (node={}, mode={})",
                creds.node_id, mode_note
            );

            let ver_url = format!("{}/v1/version", creds.hub_url.trim_end_matches('/'));
            let client = reqwest::Client::new();
            match client
                .get(&ver_url)
                .header(
                    AUTHORIZATION,
                    format!("Bearer {}", creds.node_token.as_str()),
                )
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => {
                    if let Ok(ver) = resp.json::<HubVersionResponse>().await {
                        println!(
                            "  hub: ok (server={}, latest_node={})",
                            ver.server_version,
                            ver.latest_node_version.as_deref().unwrap_or("none")
                        );
                    } else {
                        println!("  hub: reachable (invalid JSON version response)");
                    }
                }
                Ok(resp) => println!("  hub: HTTP {}", resp.status()),
                Err(err) => println!("  hub: unreachable ({err})"),
            }
        }
        Err(_) => {
            println!("  credentials: missing at {}", creds_path.display());
        }
    }

    for tool in ["orca", "claude"] {
        let found = std::process::Command::new(tool)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        println!(
            "  cli.{tool}: {}",
            if found { "available" } else { "not found" }
        );
    }
    Ok(())
}

fn match_artifact<'a>(
    manifest: &'a ReleaseManifest,
    triple: &str,
) -> Option<&'a ReleaseArtifactEntry> {
    if let Some(exact) = manifest
        .artifacts
        .iter()
        .find(|a| a.target.as_deref() == Some(triple))
    {
        return Some(exact);
    }
    if let Some(arch) = triple.split('-').next()
        && triple.contains("linux")
    {
        return manifest.artifacts.iter().find(|a| {
            a.target
                .as_deref()
                .is_some_and(|t| t.starts_with(arch) && t.contains("linux"))
        });
    }
    None
}

fn find_binary_in_dir(dir: &Path, name: &str) -> Option<PathBuf> {
    let direct = dir.join(name);
    if direct.is_file() {
        return Some(direct);
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let nested = path.join(name);
            if nested.is_file() {
                return Some(nested);
            }
        }
    }
    None
}

fn atomic_replace_binary(
    src: &Path,
    dest: &Path,
    exe_dir: &Path,
    label: &str,
    pid: u32,
) -> Result<()> {
    let staged = exe_dir.join(format!(".{label}.stage.{pid}"));
    let bytes = fs::read(src).map_err(|source| NodeError::Io {
        path: src.to_path_buf(),
        source,
    })?;
    let mut out = File::create(&staged).map_err(|source| NodeError::Io {
        path: staged.clone(),
        source,
    })?;
    out.write_all(&bytes).map_err(|source| NodeError::Io {
        path: staged.clone(),
        source,
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = out
            .metadata()
            .map_err(|source| NodeError::Io {
                path: staged.clone(),
                source,
            })?
            .permissions();
        perms.set_mode(0o755);
        out.set_permissions(perms).map_err(|source| NodeError::Io {
            path: staged.clone(),
            source,
        })?;
    }
    out.sync_all().map_err(|source| NodeError::Io {
        path: staged.clone(),
        source,
    })?;
    drop(out);

    fs::rename(&staged, dest).map_err(|source| NodeError::Io {
        path: dest.to_path_buf(),
        source,
    })?;
    Ok(())
}

/// Computes lowercase hex SHA-256 digest of `bytes`.
#[must_use]
pub fn compute_sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for b in digest {
        let _ = write!(hex, "{b:02x}");
    }
    hex
}
