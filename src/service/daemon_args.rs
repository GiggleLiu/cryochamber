//! Strict Clap-grammar validation and effective bind-override extraction for
//! `cryohub daemon` service command lines.

#[cfg(any(target_os = "macos", target_os = "linux", test))]
use std::path::{Path, PathBuf};

#[cfg(any(target_os = "macos", target_os = "linux", test))]
use super::fs::{same_config_dir_identity, same_executable_identity};

#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn is_valid_daemon_host_arg(val: &str) -> bool {
    !val.is_empty()
        && !val.starts_with('-')
        && !val.chars().any(|c| c.is_whitespace() || c.is_control())
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn is_valid_daemon_port_arg(val: &str) -> bool {
    !val.is_empty()
        && val.bytes().all(|b| b.is_ascii_digit())
        && val.parse::<u16>().is_ok_and(|p| p >= 1)
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ParsedDaemonArgs {
    pub(super) has_public: bool,
    pub(super) host_override: Option<String>,
    pub(super) port_override: Option<u16>,
}

/// Strictly parse `cryohub daemon` CLI arguments after `args[0]` (`exe`) and
/// `args[1]` (`"daemon"`), enforcing Clap's exact option grammar (no unknown
/// flags, no duplicate flags, no hyphen-prefixed values, valid non-zero port).
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn parse_daemon_args(args: &[String]) -> Option<ParsedDaemonArgs> {
    if args.len() < 2 || args[0].is_empty() || args[1] != "daemon" {
        return None;
    }
    let mut has_public = false;
    let mut host_override: Option<String> = None;
    let mut port_override: Option<u16> = None;
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--public" => {
                if has_public {
                    return None;
                }
                has_public = true;
                i += 1;
            }
            "--host" => {
                if host_override.is_some()
                    || i + 1 >= args.len()
                    || !is_valid_daemon_host_arg(&args[i + 1])
                {
                    return None;
                }
                host_override = Some(args[i + 1].clone());
                i += 2;
            }
            "--port" => {
                if port_override.is_some()
                    || i + 1 >= args.len()
                    || !is_valid_daemon_port_arg(&args[i + 1])
                {
                    return None;
                }
                port_override = args[i + 1].parse::<u16>().ok();
                i += 2;
            }
            s if s.starts_with("--host=") => {
                let val = &s["--host=".len()..];
                if host_override.is_some() || !is_valid_daemon_host_arg(val) {
                    return None;
                }
                host_override = Some(val.to_string());
                i += 1;
            }
            s if s.starts_with("--port=") => {
                let val = &s["--port=".len()..];
                if port_override.is_some() || !is_valid_daemon_port_arg(val) {
                    return None;
                }
                port_override = val.parse::<u16>().ok();
                i += 1;
            }
            _ => return None,
        }
    }
    Some(ParsedDaemonArgs {
        has_public,
        host_override,
        port_override,
    })
}

/// Verify that a service unit/plist pins an explicit, absolute `XDG_CONFIG_HOME`
/// resolving to the exact same `cryohub.toml` config directory as the invoking
/// CLI process.
///
/// Legacy definitions that omit `XDG_CONFIG_HOME` (and therefore inherit an
/// unknown systemd user-manager / launchd environment) OR specify a relative
/// `XDG_CONFIG_HOME` return `false` so callers conservatively treat their
/// effective bind address as uncertain.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn unit_config_env_matches_cli(unit_xdg: Option<&str>) -> bool {
    let Some(cli_root) = crate::hub::paths::resolved_config_root() else {
        return false;
    };
    let cli_cfg_dir = cli_root.join("cryo");
    unit_config_env_matches_dir(unit_xdg, &cli_cfg_dir)
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn unit_config_env_matches_dir(unit_xdg: Option<&str>, cli_cfg_dir: &Path) -> bool {
    if !cli_cfg_dir.is_absolute() {
        return false;
    }
    let Some(x) = unit_xdg.filter(|v| !v.is_empty()) else {
        return false;
    };
    let xdg_path = Path::new(x);
    if !xdg_path.is_absolute() {
        return false;
    }
    same_config_dir_identity(&xdg_path.join("cryo"), cli_cfg_dir)
}

/// Return `Some(exe_path)` when `args` is a valid `cryohub daemon ...` command
/// line whose absolute executable path has a different filesystem identity from
/// `expected_exe` (for example, migrating from `~/.cargo/bin/cryohub` to
/// `~/.local/bin/cryohub`) (Round 41 P2-1).
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn mismatched_daemon_executable(
    args: &[String],
    expected_exe: &Path,
) -> Option<PathBuf> {
    parse_daemon_args(args)?;
    let exe_path = Path::new(&args[0]);
    if exe_path.is_absolute() && !same_executable_identity(exe_path, expected_exe) {
        Some(exe_path.to_path_buf())
    } else {
        None
    }
}

/// Extract effective `--host` / `--port` overrides from a parsed `cryohub
/// daemon` argv vector AFTER verifying that `args[0]` is an absolute path
/// matching `expected_exe` (so unknown wrappers or unrelated binaries are
/// conservatively treated as having an uncertain bind address).
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn extract_daemon_bind_overrides(
    args: &[String],
    expected_exe: &Path,
) -> Option<(Option<String>, Option<u16>)> {
    let parsed = parse_daemon_args(args)?;
    let exe_path = Path::new(&args[0]);
    if !exe_path.is_absolute() || !same_executable_identity(exe_path, expected_exe) {
        return None;
    }
    Some((parsed.host_override, parsed.port_override))
}

/// Strictly validate a parsed `cryohub daemon` argv vector against BOTH the
/// verified `cryohub` executable identity (`expected_exe`) and Clap's exact
/// `cryohub daemon` CLI grammar before allowing a restored service to run or
/// auto-start while remote Serve may remain active.
///
/// - Returns `Some(None)` when `--public` is already present as a valid flag.
/// - Returns `Some(Some(patched_args))` with `"--public"` inserted immediately
///   after `"daemon"`.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn validate_and_ensure_daemon_public_args(
    args: &[String],
    expected_exe: &Path,
) -> Option<Option<Vec<String>>> {
    let parsed = parse_daemon_args(args)?;
    let exe_path = Path::new(&args[0]);
    if !exe_path.is_absolute() || !same_executable_identity(exe_path, expected_exe) {
        return None;
    }
    if parsed.has_public {
        Some(None)
    } else {
        let mut patched = Vec::with_capacity(args.len() + 1);
        patched.push(args[0].clone());
        patched.push(args[1].clone());
        patched.push("--public".to_string());
        patched.extend_from_slice(&args[2..]);
        Some(Some(patched))
    }
}
