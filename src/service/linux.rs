//! Linux `systemd --user` service lifecycle, policy-only drop-in validation,
//! structured `busctl` execution proof, provenance enforcement, and fail-closed
//! quarantine recovery.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

use super::daemon_args::{
    extract_daemon_bind_overrides, mismatched_daemon_executable, parse_daemon_args,
    unit_config_env_matches_cli, unit_config_env_matches_dir,
    validate_and_ensure_daemon_public_args,
};
use super::fs::{
    ensure_regular_or_absent, finalize_mutation_result, finalize_restore_result,
    honest_quarantine_backup_summary, is_dest_identity_mismatch,
    is_post_removal_finalization_error, partial_publish_mismatch,
    read_regular_file_bounded_no_follow, read_regular_file_bounded_no_follow_with_id,
    regular_file_identity, remove_regular_file_if_owned, same_config_dir_identity,
    same_existing_service_file_no_follow, same_service_path_location,
    write_file_atomic_checked_no_follow_with_mode, write_unique_quarantine_backup_with_fallback,
    ExpectedDestIdentity, FileIdentity, PinnedDirSnapshot,
};
use super::{
    collect_service_path_env, collect_xdg_env, is_shutdown_in_progress_error, list_installed_in,
    run_service_cmd, run_service_cmd_with_timeout, service_label,
    verify_restore_config_for_activation, InstalledDaemonConfig, InstalledService,
    InstalledServiceExecEnv, OpenRestoreConfigExpectation, ServiceInstallCleanError,
    ServiceInstallPartialError, ServiceInstallReceipt, ServiceRestorationViability,
    ServiceRestoreOutcome, ServiceShutdownInProgressError, SERVICE_CMD_TIMEOUT,
};

fn wrap_shutdown_err(err: anyhow::Error) -> anyhow::Error {
    if is_shutdown_in_progress_error(&err) {
        err
    } else {
        anyhow::Error::new(ServiceShutdownInProgressError(err))
    }
}

fn systemd_escape_specifiers(s: &str) -> String {
    s.replace('%', "%%")
}

fn systemd_quote_exec_arg(arg: &str) -> String {
    let escaped = arg
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('$', "$$")
        .replace('%', "%%");
    format!("\"{escaped}\"")
}

pub(crate) fn systemd_exec_start(exe: &str, args: &[&str]) -> String {
    std::iter::once(systemd_quote_exec_arg(exe))
        .chain(args.iter().map(|a| systemd_quote_exec_arg(a)))
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn systemd_environment_var(key: &str, value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    format!("Environment=\"{key}={escaped}\"")
}

pub(super) fn systemd_environment_path(path_env: &str) -> String {
    systemd_environment_var("PATH", path_env)
}

#[cfg(test)]
pub(super) fn systemd_unit_string(
    label_prefix: &str,
    exec_start: &str,
    dir: &str,
    path_env: &str,
    restart: &str,
    log: &str,
) -> String {
    systemd_unit_string_with_env(label_prefix, exec_start, dir, path_env, &[], restart, log)
}

pub(super) fn systemd_unit_string_with_env(
    label_prefix: &str,
    exec_start: &str,
    dir: &str,
    path_env: &str,
    extra_env: &[(&str, String)],
    restart: &str,
    log: &str,
) -> String {
    let dir = systemd_escape_specifiers(dir);
    let log = systemd_escape_specifiers(log);
    let mut env_lines = vec![systemd_environment_path(path_env)];
    for (key, value) in extra_env {
        env_lines.push(systemd_environment_var(key, value));
    }
    let environment = env_lines.join("\n");
    format!(
        "[Unit]\n\
         Description=Cryochamber {prefix} ({dir})\n\
         \n\
         [Service]\n\
         ExecStart={exec_start}\n\
         WorkingDirectory={dir}\n\
         {environment}\n\
         Restart={restart}\n\
         StandardOutput=append:{log}\n\
         StandardError=append:{log}\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        prefix = label_prefix,
        exec_start = exec_start,
        dir = dir,
        environment = environment,
        restart = restart,
        log = log,
    )
}

pub(super) fn systemd_user_unit_dir_for(
    xdg_config_home: Option<&str>,
    home: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(xdg) = xdg_config_home.filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(xdg).join("systemd/user"));
    }
    Ok(home
        .context("Cannot determine home directory")?
        .join(".config/systemd/user"))
}

pub(super) fn systemd_legacy_unit_dir_for(primary: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let legacy = home?.join(".config/systemd/user");
    (!same_config_dir_identity(&legacy, primary)).then_some(legacy)
}

fn systemd_user_unit_dir() -> Result<PathBuf> {
    let xdg = match std::env::var_os("XDG_CONFIG_HOME") {
        None => None,
        Some(raw) if raw.is_empty() => None,
        Some(raw) => Some(raw.into_string().map_err(|_| {
            anyhow::anyhow!(
                "XDG_CONFIG_HOME contains non-UTF-8 bytes; set a valid UTF-8 XDG_CONFIG_HOME path and retry"
            )
        })?),
    };
    let home = dirs::home_dir();
    let dir = systemd_user_unit_dir_for(xdg.as_deref(), home.as_deref())?;
    if dir.is_absolute() {
        Ok(dir)
    } else {
        Ok(std::env::current_dir()
            .context("Cannot resolve relative XDG_CONFIG_HOME against current directory")?
            .join(dir))
    }
}

fn find_existing_systemd_unit(label: &str) -> Result<Option<PathBuf>> {
    let primary = systemd_user_unit_dir()?;
    let primary_path = primary.join(format!("{label}.service"));
    if primary_path.exists() {
        return Ok(Some(primary_path));
    }
    let home = dirs::home_dir();
    if let Some(legacy_dir) = systemd_legacy_unit_dir_for(&primary, home.as_deref()) {
        let legacy_path = legacy_dir.join(format!("{label}.service"));
        if legacy_path.exists() {
            return Ok(Some(legacy_path));
        }
    }
    Ok(None)
}

/// Parsed representation of systemd's `TasksCurrent` property, explicitly
/// distinguishing an observed count (`Count(0)` vs `Count(n)`) from `[not set]`
/// (cgroup absent or accounting disabled) and missing/unparsed values.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum TasksCurrentState {
    #[default]
    Unknown,
    NotSet,
    Count(u64),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct SystemdUnitState {
    pub(super) load_state: String,
    pub(super) active_state: String,
    pub(super) unit_file_state: String,
    pub(super) fragment_path: Option<String>,
    pub(super) drop_in_paths: Vec<String>,
    pub(super) exec_start_lines: Vec<String>,
    pub(super) main_pid: u32,
    pub(super) control_group: Option<String>,
    /// Cgroup process count (`TasksCurrent`) reported by systemd.
    pub(super) tasks_current: TasksCurrentState,
    /// True when systemd reports `NeedDaemonReload=yes` (pending unit or
    /// drop-in changes on disk awaiting `daemon-reload`) (Round 31 P2-2).
    pub(super) need_daemon_reload: bool,
}

/// Explicit three-state service liveness separating affirmatively active units,
/// affirmatively stopped units, and uncertain units (e.g. `ActiveState=inactive`
/// with a lingering cgroup and `TasksCurrent=[not set]`, or unknown states) so
/// rollback never restarts an originally inactive/failed unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ServiceLiveness {
    Active,
    Stopped,
    Uncertain,
}

impl SystemdUnitState {
    /// True ONLY when systemd affirmatively reports a stopped unit with no
    /// live main process AND either an observed zero task count OR a torn-down
    /// cgroup (`ControlGroup=` empty alongside `TasksCurrent=[not set]`).
    ///
    /// If `ControlGroup` is still present and `TasksCurrent` is `[not set]` or
    /// `Unknown`, surviving child processes cannot be ruled out (`false`).
    pub(super) fn is_confirmed_stopped(&self) -> bool {
        if self.main_pid != 0 || !matches!(self.active_state.as_str(), "inactive" | "failed") {
            return false;
        }
        match self.tasks_current {
            TasksCurrentState::Count(0) => true,
            TasksCurrentState::NotSet => self.control_group.is_none(),
            TasksCurrentState::Count(_) | TasksCurrentState::Unknown => false,
        }
    }

    pub(super) fn liveness(&self) -> ServiceLiveness {
        if self.is_confirmed_stopped() {
            return ServiceLiveness::Stopped;
        }
        // Only affirmatively active/starting states (or a live MainPID when
        // ActiveState is not inactive/failed/deactivating) qualify as `Active`.
        // `deactivating` means systemd is actively shutting the unit down toward
        // inactivity — never classify it as `Active` so rollback cannot
        // resurrect an operator-initiated shutdown (Round 41 P2-5). Residual
        // child tasks (`TasksCurrent > 0`) on an `inactive` or `failed` unit
        // with `MainPID=0` also indicate incomplete shutdown -> `Uncertain`.
        if matches!(
            self.active_state.as_str(),
            "active" | "activating" | "reloading"
        ) || (self.main_pid > 0
            && !matches!(
                self.active_state.as_str(),
                "inactive" | "failed" | "deactivating"
            ))
        {
            ServiceLiveness::Active
        } else {
            ServiceLiveness::Uncertain
        }
    }

    pub(super) fn is_active_or_running(&self) -> bool {
        !self.is_confirmed_stopped()
    }

    pub(super) fn is_linked(&self) -> bool {
        matches!(self.unit_file_state.as_str(), "linked" | "linked-runtime")
    }

    pub(super) fn is_enabled(&self) -> bool {
        matches!(
            self.unit_file_state.as_str(),
            "enabled" | "enabled-runtime" | "linked" | "linked-runtime"
        )
    }

    /// True ONLY when systemd affirmatively reports the unit is NOT enabled or
    /// linked (fail-closed on unexpected/unknown `UnitFileState` values).
    pub(super) fn is_confirmed_disabled(&self) -> bool {
        if self.load_state == "not-found" {
            self.unit_file_state.is_empty() || self.unit_file_state == "disabled"
        } else {
            matches!(
                self.unit_file_state.as_str(),
                "disabled" | "static" | "masked" | "masked-runtime" | "indirect"
            )
        }
    }
}

pub(super) fn parse_systemd_show_props(output: &str) -> Result<SystemdUnitState> {
    let mut state = SystemdUnitState::default();
    let mut saw_load_state = false;
    let mut saw_active_state = false;
    let mut saw_unit_file_state = false;
    let mut saw_fragment_path = false;
    let mut saw_drop_in_paths = false;
    let mut saw_main_pid = false;
    let mut saw_control_group = false;
    let mut saw_tasks_current = false;
    let mut saw_need_daemon_reload = false;

    for line in output.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let v = v.trim();
        match k.trim() {
            "LoadState" => {
                saw_load_state = true;
                state.load_state = v.to_string();
            }
            "ActiveState" => {
                saw_active_state = true;
                state.active_state = v.to_string();
            }
            "UnitFileState" => {
                saw_unit_file_state = true;
                state.unit_file_state = v.to_string();
            }
            "FragmentPath" => {
                saw_fragment_path = true;
                state.fragment_path = (!v.is_empty()).then(|| v.to_string());
            }
            "DropInPaths" => {
                saw_drop_in_paths = true;
                state.drop_in_paths = parse_systemd_quoted_path_list(v)?;
            }
            "ExecStart" => {
                if !v.is_empty() {
                    state.exec_start_lines.push(v.to_string());
                }
            }
            "MainPID" => {
                saw_main_pid = true;
                state.main_pid = v
                    .parse::<u32>()
                    .with_context(|| format!("invalid MainPID '{v}' from systemctl show"))?;
            }
            "ControlGroup" => {
                saw_control_group = true;
                state.control_group = (!v.is_empty()).then(|| v.to_string());
            }
            "TasksCurrent" => {
                saw_tasks_current = true;
                if v == "[not set]" || v == "infinity" {
                    state.tasks_current = TasksCurrentState::NotSet;
                } else {
                    let count = v.parse::<u64>().with_context(|| {
                        format!("invalid TasksCurrent '{v}' from systemctl show")
                    })?;
                    state.tasks_current = if count == u64::MAX {
                        TasksCurrentState::NotSet
                    } else {
                        TasksCurrentState::Count(count)
                    };
                }
            }
            "NeedDaemonReload" => {
                saw_need_daemon_reload = true;
                state.need_daemon_reload = match v.to_ascii_lowercase().as_str() {
                    "yes" | "true" | "1" | "on" => true,
                    "no" | "false" | "0" | "off" => false,
                    _ => anyhow::bail!("invalid NeedDaemonReload '{v}' from systemctl show"),
                };
            }
            _ => {}
        }
    }

    if !saw_load_state || state.load_state.is_empty() {
        anyhow::bail!("systemctl --user show output missing LoadState");
    }
    if !saw_active_state || state.active_state.is_empty() {
        anyhow::bail!("systemctl --user show output missing ActiveState");
    }
    if !saw_unit_file_state {
        anyhow::bail!("systemctl --user show output missing UnitFileState");
    }
    if !saw_fragment_path {
        anyhow::bail!("systemctl --user show output missing FragmentPath");
    }
    if !saw_drop_in_paths {
        anyhow::bail!("systemctl --user show output missing DropInPaths");
    }
    if !saw_main_pid {
        anyhow::bail!("systemctl --user show output missing MainPID");
    }
    if !saw_control_group {
        anyhow::bail!("systemctl --user show output missing ControlGroup");
    }
    if !saw_tasks_current {
        anyhow::bail!("systemctl --user show output missing TasksCurrent");
    }
    if !saw_need_daemon_reload {
        anyhow::bail!("systemctl --user show output missing NeedDaemonReload");
    }

    Ok(state)
}

/// Decode systemd's space-separated, shell/C-quoted string-array output for
/// `DropInPaths=` (per systemd `bus-print-properties.c`) without splitting
/// paths that contain spaces (Round 34 P3-1).
pub(super) fn parse_systemd_quoted_path_list(raw: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0;

    fn decode_escape(bytes: &[u8], i: &mut usize, out_buf: &mut Vec<u8>) -> Result<()> {
        if *i >= bytes.len() {
            anyhow::bail!("dangling backslash escape in systemd DropInPaths");
        }
        let ch = bytes[*i];
        *i += 1;
        match ch {
            b'\\' => out_buf.push(b'\\'),
            b'"' => out_buf.push(b'"'),
            b'\'' => out_buf.push(b'\''),
            b'$' => out_buf.push(b'$'),
            b'`' => out_buf.push(b'`'),
            b' ' => out_buf.push(b' '),
            b's' => out_buf.push(b' '),
            b'a' => out_buf.push(0x07),
            b'b' => out_buf.push(0x08),
            b'f' => out_buf.push(0x0c),
            b'n' => out_buf.push(b'\n'),
            b'r' => out_buf.push(b'\r'),
            b't' => out_buf.push(b'\t'),
            b'v' => out_buf.push(0x0b),
            b'x' => {
                if *i + 2 > bytes.len() {
                    anyhow::bail!("incomplete hex escape in systemd DropInPaths");
                }
                let hex = std::str::from_utf8(&bytes[*i..*i + 2])
                    .context("non-UTF8 hex escape in systemd DropInPaths")?;
                let val = u8::from_str_radix(hex, 16).with_context(|| {
                    format!("invalid hex escape '\\x{hex}' in systemd DropInPaths")
                })?;
                out_buf.push(val);
                *i += 2;
            }
            b'0'..=b'3' => {
                if *i + 2 > bytes.len() {
                    anyhow::bail!("incomplete octal escape in systemd DropInPaths");
                }
                let oct = std::str::from_utf8(&bytes[*i - 1..*i + 2])
                    .context("non-UTF8 octal escape in systemd DropInPaths")?;
                let val = u8::from_str_radix(oct, 8).with_context(|| {
                    format!("invalid octal escape '\\{oct}' in systemd DropInPaths")
                })?;
                out_buf.push(val);
                *i += 2;
            }
            other => {
                anyhow::bail!(
                    "unsupported backslash escape '\\{}' in systemd DropInPaths",
                    other as char
                );
            }
        }
        Ok(())
    }

    while i < bytes.len() {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let mut cur = Vec::new();
        while i < bytes.len() && !matches!(bytes[i], b' ' | b'\t') {
            match bytes[i] {
                b'"' => {
                    i += 1;
                    let mut closed = false;
                    while i < bytes.len() {
                        match bytes[i] {
                            b'"' => {
                                i += 1;
                                closed = true;
                                break;
                            }
                            b'\\' => {
                                i += 1;
                                decode_escape(bytes, &mut i, &mut cur)?;
                            }
                            b => {
                                cur.push(b);
                                i += 1;
                            }
                        }
                    }
                    if !closed {
                        anyhow::bail!("unclosed double quote in systemd DropInPaths");
                    }
                }
                b'\'' => {
                    i += 1;
                    let mut closed = false;
                    while i < bytes.len() {
                        if bytes[i] == b'\'' {
                            i += 1;
                            closed = true;
                            break;
                        }
                        cur.push(bytes[i]);
                        i += 1;
                    }
                    if !closed {
                        anyhow::bail!("unclosed single quote in systemd DropInPaths");
                    }
                }
                b'\\' => {
                    i += 1;
                    decode_escape(bytes, &mut i, &mut cur)?;
                }
                b => {
                    cur.push(b);
                    i += 1;
                }
            }
        }
        let decoded = String::from_utf8(cur)
            .context("decoded systemd DropInPaths entry is not valid UTF-8")?;
        if !decoded.is_empty() {
            out.push(decoded);
        }
    }
    Ok(out)
}

fn systemd_unit_state_with_timeout(
    label: &str,
    timeout: std::time::Duration,
    abort_on_cancel: bool,
) -> Result<SystemdUnitState> {
    let mut cmd = std::process::Command::new("systemctl");
    cmd.args([
        "--user",
        "--no-pager",
        "show",
        "-p",
        "LoadState",
        "-p",
        "ActiveState",
        "-p",
        "UnitFileState",
        "-p",
        "FragmentPath",
        "-p",
        "DropInPaths",
        "-p",
        "MainPID",
        "-p",
        "ControlGroup",
        "-p",
        "TasksCurrent",
        "-p",
        "NeedDaemonReload",
        "-p",
        "ExecStart",
        label,
    ]);
    let hint = linux_busctl_fallback_hint_for_label(label);
    let out =
        run_service_cmd_with_timeout(&mut cmd, timeout, abort_on_cancel, "systemctl --user show")
            .with_context(|| {
            format!(
                "Failed to query systemd user manager (`systemctl --user show`) for {label}; {hint}"
            )
        })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!(
            "systemctl --user show failed for {label} (exit {:?}): {}; {hint}",
            out.status.code(),
            stderr.trim()
        );
    }
    parse_systemd_show_props(&String::from_utf8_lossy(&out.stdout))
}

fn systemd_unit_state(label: &str, abort_on_cancel: bool) -> Result<SystemdUnitState> {
    systemd_unit_state_with_timeout(label, SERVICE_CMD_TIMEOUT, abort_on_cancel)
}

fn path_exists_or_symlink(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e)
            .with_context(|| format!("failed to inspect systemd unit path '{}'", path.display())),
    }
}

fn existing_systemd_units(label: &str) -> Result<Vec<PathBuf>> {
    let primary = systemd_user_unit_dir()?;
    let mut candidates = vec![primary.join(format!("{label}.service"))];
    if let Some(legacy_dir) = systemd_legacy_unit_dir_for(&primary, dirs::home_dir().as_deref()) {
        candidates.push(legacy_dir.join(format!("{label}.service")));
    }
    let mut existing: Vec<PathBuf> = Vec::new();
    for path in candidates {
        if path_exists_or_symlink(&path)?
            && !existing
                .iter()
                .any(|e| e == &path || same_service_path_location(e, &path))
        {
            existing.push(path);
        }
    }
    Ok(existing)
}

fn ensure_no_linked_or_symlinked_systemd_unit(
    label: &str,
    state: &SystemdUnitState,
    paths: &[PathBuf],
) -> Result<()> {
    if state.is_linked() {
        anyhow::bail!(
            "Systemd unit {label} is currently '{}' (linked unit); Cryochamber refuses to \
             overwrite or restore linked unit files automatically. Disable/unlink it first \
             (`systemctl --user disable {label}`) and retry.",
            state.unit_file_state
        );
    }
    for path in paths {
        ensure_regular_or_absent(path, "Systemd unit file")?;
    }
    if let Some(ref fp) = state.fragment_path {
        ensure_regular_or_absent(Path::new(fp), "Loaded systemd unit FragmentPath")?;
    }
    Ok(())
}

/// Strictly parse a single systemd `ExecStart=` right-hand side into its real
/// argv vector (quote-aware, rejecting command prefixes, line continuations,
/// unescaped `$`/`%` variable or specifier expansions, and unclosed quotes).
fn parse_systemd_exec_start_args(rhs: &str) -> Option<Vec<String>> {
    let trimmed = rhs.trim_matches([' ', '\t']);
    if trimmed.is_empty() || trimmed.ends_with('\\') {
        return None;
    }
    let first = trimmed.chars().next()?;
    if matches!(first, '-' | '@' | ':' | '+' | '!') {
        return None;
    }

    let mut args = Vec::new();
    let mut chars = trimmed.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch == ' ' || ch == '\t' {
            chars.next();
            continue;
        }
        let mut word = String::new();
        if ch == '"' || ch == '\'' {
            let quote = chars.next()?;
            let mut closed = false;
            while let Some(c) = chars.next() {
                if c == quote {
                    closed = true;
                    break;
                }
                match c {
                    '\\' => {
                        let esc = chars.next()?;
                        match esc {
                            '\\' | '"' | '\'' => word.push(esc),
                            _ => return None,
                        }
                    }
                    '$' => {
                        if chars.peek() == Some(&'$') {
                            chars.next();
                            word.push('$');
                        } else {
                            return None;
                        }
                    }
                    '%' => {
                        if chars.peek() == Some(&'%') {
                            chars.next();
                            word.push('%');
                        } else {
                            return None;
                        }
                    }
                    _ => word.push(c),
                }
            }
            if !closed {
                return None;
            }
            if let Some(&next) = chars.peek() {
                if next != ' ' && next != '\t' {
                    return None;
                }
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c == ' ' || c == '\t' {
                    break;
                }
                chars.next();
                match c {
                    '"' | '\'' | '\\' | ';' => return None,
                    '$' => {
                        if chars.peek() == Some(&'$') {
                            chars.next();
                            word.push('$');
                        } else {
                            return None;
                        }
                    }
                    '%' => {
                        if chars.peek() == Some(&'%') {
                            chars.next();
                            word.push('%');
                        } else {
                            return None;
                        }
                    }
                    _ => word.push(c),
                }
            }
        }
        args.push(word);
    }

    if args.first().is_none_or(|exe| !exe.starts_with('/')) {
        return None;
    }
    Some(args)
}

/// Strictly tokenize a systemd `Environment=` value into `KEY=VALUE` pairs,
/// rejecting unknown `%` specifiers, unclosed quotes, or unsupported escapes.
fn parse_systemd_env_assignments(rhs: &str) -> Option<Vec<(String, String)>> {
    let mut pairs = Vec::new();
    let mut chars = rhs.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch == ' ' || ch == '\t' {
            chars.next();
            continue;
        }
        let mut word = String::new();
        if ch == '"' || ch == '\'' {
            let quote = chars.next()?;
            let mut closed = false;
            while let Some(c) = chars.next() {
                if c == quote {
                    closed = true;
                    break;
                }
                match c {
                    '\\' => {
                        let esc = chars.next()?;
                        match esc {
                            '\\' | '"' | '\'' => word.push(esc),
                            _ => return None,
                        }
                    }
                    '%' => {
                        if chars.peek() == Some(&'%') {
                            chars.next();
                            word.push('%');
                        } else {
                            return None;
                        }
                    }
                    _ => word.push(c),
                }
            }
            if !closed {
                return None;
            }
            if let Some(&next) = chars.peek() {
                if next != ' ' && next != '\t' {
                    return None;
                }
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c == ' ' || c == '\t' {
                    break;
                }
                chars.next();
                match c {
                    '"' | '\'' | '\\' => return None,
                    '%' => {
                        if chars.peek() == Some(&'%') {
                            chars.next();
                            word.push('%');
                        } else {
                            return None;
                        }
                    }
                    _ => word.push(c),
                }
            }
        }
        let (k, v) = word.split_once('=')?;
        if k.is_empty() {
            return None;
        }
        pairs.push((k.to_string(), v.to_string()));
    }
    Some(pairs)
}

fn is_disallowed_systemd_exec_hook_directive(key: &str) -> bool {
    matches!(
        key,
        "ExecStartPre"
            | "ExecStartPost"
            | "ExecCondition"
            | "ExecReload"
            | "ExecStop"
            | "ExecStopPost"
    )
}

fn is_disallowed_systemd_sandbox_or_cred_directive(key: &str) -> bool {
    matches!(
        key,
        "RootDirectory"
            | "RootImage"
            | "RootVerity"
            | "RootHash"
            | "RootHashSignature"
            | "RootImageOptions"
            | "DynamicUser"
            | "LoadCredential"
            | "LoadCredentialEncrypted"
            | "SetCredential"
            | "SetCredentialEncrypted"
            | "ImportCredential"
            | "BindPaths"
            | "BindReadOnlyPaths"
            | "TemporaryFileSystem"
            | "MountImages"
            | "ExtensionImages"
            | "ExtensionDirectories"
            | "InaccessiblePaths"
            | "InaccessibleDirectories"
            | "ReadOnlyPaths"
            | "ReadOnlyDirectories"
            | "ReadWritePaths"
            | "ReadWriteDirectories"
            | "ExecPaths"
            | "NoExecPaths"
            | "ExecSearchPath"
            | "PrivateTmp"
            | "PrivateUsers"
            | "PrivateNetwork"
            | "ProtectHome"
            | "ProtectSystem"
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ConfigEnvMatchMode<'a> {
    None,
    AllowLegacyUnpinned { expected_dir: Option<&'a Path> },
    RequirePinned { expected_dir: Option<&'a Path> },
}

pub(super) fn extract_systemd_unit_exec_start_args_inner(
    bytes: &[u8],
    config_env_mode: ConfigEnvMatchMode<'_>,
) -> Option<Vec<String>> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut in_service = false;
    let mut prev_continued = false;
    let mut found: Option<Vec<String>> = None;
    let mut unit_xdg: Option<String> = None;
    let mut unit_home: Option<String> = None;

    for line in text.split_inclusive('\n') {
        let no_eol = line.trim_end_matches(['\r', '\n']);
        let trimmed = no_eol.trim();
        let is_comment = trimmed.starts_with('#') || trimmed.starts_with(';');
        if prev_continued {
            if !is_comment {
                prev_continued = no_eol.ends_with('\\');
            }
            continue;
        }
        if trimmed.is_empty() || is_comment {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_service = trimmed == "[Service]";
            continue;
        }
        if let Some((key, rhs)) = no_eol.split_once('=') {
            let k = key.trim();
            if k == "ExecStart" {
                if !in_service || found.is_some() || no_eol.ends_with('\\') {
                    return None;
                }
                found = Some(parse_systemd_exec_start_args(rhs)?);
                continue;
            }
            if in_service {
                if matches!(
                    k,
                    "EnvironmentFile" | "UnsetEnvironment" | "PassEnvironment"
                ) || is_disallowed_systemd_exec_hook_directive(k)
                    || is_disallowed_systemd_sandbox_or_cred_directive(k)
                {
                    return None;
                }
                if k == "Environment" {
                    if no_eol.ends_with('\\') {
                        return None;
                    }
                    if rhs.trim().is_empty() {
                        unit_xdg = None;
                        unit_home = None;
                    } else {
                        let pairs = parse_systemd_env_assignments(rhs)?;
                        for (ek, ev) in pairs {
                            if ek == "XDG_CONFIG_HOME" {
                                unit_xdg = Some(ev);
                            } else if ek == "HOME" {
                                unit_home = Some(ev);
                            }
                        }
                    }
                }
            }
        }
        prev_continued = no_eol.ends_with('\\');
    }

    match config_env_mode {
        ConfigEnvMatchMode::None => {}
        ConfigEnvMatchMode::AllowLegacyUnpinned { expected_dir } => {
            if unit_home.is_some() {
                return None;
            }
            if let Some(xdg) = unit_xdg.as_deref() {
                if !unit_config_env_matches_cli(Some(xdg))
                    || expected_dir.is_some_and(|dir| !unit_config_env_matches_dir(Some(xdg), dir))
                {
                    return None;
                }
            }
        }
        ConfigEnvMatchMode::RequirePinned { expected_dir } => {
            if unit_home.is_some()
                || !unit_config_env_matches_cli(unit_xdg.as_deref())
                || expected_dir
                    .is_some_and(|dir| !unit_config_env_matches_dir(unit_xdg.as_deref(), dir))
            {
                return None;
            }
        }
    }
    found
}

/// Execution-hook, credential/sandbox, and complete `Environment=` directives
/// declared inside a `[Service]` unit file so manager-loaded D-Bus
/// `Properties.GetAll` snapshots can be verified strictly against the unit
/// file on disk (Round 28 P1-1, Round 29 P1-1/P1-2).
struct SystemdUnitEffectiveSpec {
    parse_ok: bool,
    has_env_file: bool,
    has_unset_env: bool,
    has_pass_env: bool,
    has_extra_exec_hooks: bool,
    has_sandbox_or_cred_overrides: bool,
    working_directory: Option<String>,
    environment_map: std::collections::BTreeMap<String, String>,
}

fn parse_systemd_working_directory(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.starts_with('-') || raw.starts_with('~') {
        return None;
    }
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '%' {
            if chars.next() != Some('%') {
                // Reject unescaped systemd specifiers (e.g. `%h`, `%t`).
                return None;
            }
            out.push('%');
        } else {
            out.push(c);
        }
    }
    if !Path::new(&out).is_absolute() {
        return None;
    }
    Some(out)
}

fn extract_systemd_unit_effective_spec(bytes: &[u8]) -> SystemdUnitEffectiveSpec {
    let mut spec = SystemdUnitEffectiveSpec {
        parse_ok: true,
        has_env_file: false,
        has_unset_env: false,
        has_pass_env: false,
        has_extra_exec_hooks: false,
        has_sandbox_or_cred_overrides: false,
        working_directory: None,
        environment_map: std::collections::BTreeMap::new(),
    };
    let Ok(text) = std::str::from_utf8(bytes) else {
        spec.parse_ok = false;
        return spec;
    };
    let mut in_service = false;
    let mut prev_continued = false;

    for line in text.split_inclusive('\n') {
        let no_eol = line.trim_end_matches(['\r', '\n']);
        let trimmed = no_eol.trim();
        let is_comment = trimmed.starts_with('#') || trimmed.starts_with(';');
        if prev_continued {
            if !is_comment {
                prev_continued = no_eol.ends_with('\\');
            }
            continue;
        }
        if trimmed.is_empty() || is_comment {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_service = trimmed == "[Service]";
            continue;
        }
        if in_service {
            if let Some((key, rhs)) = no_eol.split_once('=') {
                let k = key.trim();
                if k == "EnvironmentFile" {
                    spec.has_env_file = true;
                } else if k == "UnsetEnvironment" {
                    spec.has_unset_env = true;
                } else if k == "PassEnvironment" {
                    spec.has_pass_env = true;
                } else if is_disallowed_systemd_exec_hook_directive(k) {
                    spec.has_extra_exec_hooks = true;
                } else if is_disallowed_systemd_sandbox_or_cred_directive(k) {
                    spec.has_sandbox_or_cred_overrides = true;
                } else if k == "WorkingDirectory" {
                    if no_eol.ends_with('\\') {
                        spec.parse_ok = false;
                        return spec;
                    }
                    let trimmed_rhs = rhs.trim();
                    if trimmed_rhs.is_empty() {
                        spec.working_directory = None;
                    } else if let Some(wd) = parse_systemd_working_directory(trimmed_rhs) {
                        spec.working_directory = Some(wd);
                    } else {
                        spec.parse_ok = false;
                        return spec;
                    }
                } else if k == "Environment" {
                    if no_eol.ends_with('\\') {
                        spec.parse_ok = false;
                        return spec;
                    }
                    if rhs.trim().is_empty() {
                        spec.environment_map.clear();
                    } else if let Some(pairs) = parse_systemd_env_assignments(rhs) {
                        for (ek, ev) in pairs {
                            spec.environment_map.insert(ek, ev);
                        }
                    } else {
                        spec.parse_ok = false;
                        return spec;
                    }
                }
            }
        }
        prev_continued = no_eol.ends_with('\\');
    }
    spec
}

/// Extract the single `[Service]` `ExecStart=` argv from raw systemd unit bytes,
/// requiring `XDG_CONFIG_HOME` to match the active CLI config root (for
/// open-mode restoration where `cryohub.toml` identity must be proven).
fn extract_systemd_unit_exec_start_args(bytes: &[u8]) -> Option<Vec<String>> {
    extract_systemd_unit_exec_start_args_inner(
        bytes,
        ConfigEnvMatchMode::RequirePinned { expected_dir: None },
    )
}

/// Extract the single `[Service]` `ExecStart=` argv without requiring an
/// explicit `XDG_CONFIG_HOME=` line, supporting legacy/main-format units
/// during standalone rollback restart (Round 23 P2-1).
fn extract_systemd_unit_exec_start_args_standalone(bytes: &[u8]) -> Option<Vec<String>> {
    extract_systemd_unit_exec_start_args_inner(bytes, ConfigEnvMatchMode::None)
}

fn patch_systemd_unit_force_public_with_args(
    bytes: &[u8],
    expected_exe: &Path,
) -> Option<(Vec<u8>, Vec<String>)> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut in_service = false;
    let mut prev_continued = false;
    let mut saw_exec = false;
    let mut changed = false;
    let mut expected_args: Option<Vec<String>> = None;
    let mut out = String::with_capacity(text.len() + 32);

    for line in text.split_inclusive('\n') {
        let no_eol = line.trim_end_matches(['\r', '\n']);
        let ending = &line[no_eol.len()..];
        let trimmed = no_eol.trim();
        let is_comment = trimmed.starts_with('#') || trimmed.starts_with(';');

        if prev_continued {
            if !is_comment {
                prev_continued = no_eol.ends_with('\\');
            }
            out.push_str(line);
            continue;
        }

        if trimmed.is_empty() || is_comment {
            out.push_str(line);
            continue;
        }

        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_service = trimmed == "[Service]";
            out.push_str(line);
            continue;
        }

        if let Some((key, rhs)) = no_eol.split_once('=') {
            let k = key.trim();
            if in_service
                && (matches!(
                    k,
                    "EnvironmentFile" | "UnsetEnvironment" | "PassEnvironment"
                ) || is_disallowed_systemd_exec_hook_directive(k)
                    || is_disallowed_systemd_sandbox_or_cred_directive(k))
            {
                return None;
            }
            if k == "ExecStart" {
                if !in_service || saw_exec || no_eol.ends_with('\\') {
                    return None;
                }
                saw_exec = true;
                let parsed = parse_systemd_exec_start_args(rhs)?;
                match validate_and_ensure_daemon_public_args(&parsed, expected_exe)? {
                    None => {
                        expected_args = Some(parsed);
                        out.push_str(line);
                    }
                    Some(new_args) => {
                        let arg_refs: Vec<&str> =
                            new_args[1..].iter().map(String::as_str).collect();
                        let rendered = systemd_exec_start(&new_args[0], &arg_refs);
                        out.push_str("ExecStart=");
                        out.push_str(&rendered);
                        out.push_str(ending);
                        changed = true;
                        expected_args = Some(new_args);
                    }
                }
                continue;
            }
        }

        prev_continued = no_eol.ends_with('\\');
        out.push_str(line);
    }

    if !saw_exec {
        return None;
    }
    let expected = expected_args?;
    if changed {
        Some((out.into_bytes(), expected))
    } else {
        Some((bytes.to_vec(), expected))
    }
}

#[cfg(test)]
pub(super) fn patch_systemd_unit_force_public(
    bytes: &[u8],
    expected_exe: &Path,
) -> Option<Vec<u8>> {
    patch_systemd_unit_force_public_with_args(bytes, expected_exe).map(|(b, _)| b)
}

fn systemd_dbus_unit_object_path(label: &str) -> String {
    let unit_name = format!("{label}.service");
    let mut escaped = String::with_capacity(unit_name.len() + 16);
    for (idx, &b) in unit_name.as_bytes().iter().enumerate() {
        let ok = if idx == 0 {
            b.is_ascii_alphabetic()
        } else {
            b.is_ascii_alphanumeric()
        };
        if ok {
            escaped.push(b as char);
        } else {
            escaped.push_str(&format!("_{b:02x}"));
        }
    }
    format!("/org/freedesktop/systemd1/unit/{escaped}")
}

type SystemdExecStartExEntry = (String, Vec<String>, Vec<String>);

fn parse_busctl_exec_start_ex_value(
    val: &serde_json::Value,
) -> Result<Vec<SystemdExecStartExEntry>> {
    let entries = val
        .get("data")
        .and_then(|d| d.as_array())
        .context("busctl ExecStartEx JSON missing `data` array")?;
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let tuple = entry
            .as_array()
            .context("busctl ExecStartEx entry is not a tuple array")?;
        if tuple.len() < 3 {
            anyhow::bail!("busctl ExecStartEx tuple has fewer than 3 fields");
        }
        let path = tuple[0]
            .as_str()
            .context("busctl ExecStartEx path is not a string")?
            .to_string();
        let argv_arr = tuple[1]
            .as_array()
            .context("busctl ExecStartEx argv is not an array")?;
        let mut argv = Vec::with_capacity(argv_arr.len());
        for arg in argv_arr {
            argv.push(
                arg.as_str()
                    .context("busctl ExecStartEx argv element is not a string")?
                    .to_string(),
            );
        }
        let flags_arr = tuple[2]
            .as_array()
            .context("busctl ExecStartEx flags is not an array")?;
        let mut flags = Vec::with_capacity(flags_arr.len());
        for flag in flags_arr {
            flags.push(
                flag.as_str()
                    .context("busctl ExecStartEx flag element is not a string")?
                    .to_string(),
            );
        }
        out.push((path, argv, flags));
    }
    Ok(out)
}

struct SystemdBusctlServiceProps {
    exec_start_ex: Vec<SystemdExecStartExEntry>,
    working_directory: Option<String>,
    environment: Vec<String>,
    environment_files: Vec<(String, bool)>,
    unset_environment: Vec<String>,
    pass_environment: Vec<String>,
    non_empty_exec_hooks: Vec<String>,
    unexpected_sandbox_or_cred: Vec<String>,
}

fn parse_busctl_string_array_value(
    val: &serde_json::Value,
    prop_name: &str,
) -> Result<Vec<String>> {
    let arr = val
        .get("data")
        .and_then(|d| d.as_array())
        .with_context(|| format!("busctl {prop_name} JSON missing `data` array"))?;
    let mut out = Vec::with_capacity(arr.len());
    for elem in arr {
        out.push(
            elem.as_str()
                .with_context(|| format!("busctl {prop_name} element is not a string"))?
                .to_string(),
        );
    }
    Ok(out)
}

fn parse_busctl_environment_files_value(val: &serde_json::Value) -> Result<Vec<(String, bool)>> {
    let arr = val
        .get("data")
        .and_then(|d| d.as_array())
        .context("busctl EnvironmentFiles JSON missing `data` array")?;
    let mut out = Vec::with_capacity(arr.len());
    for elem in arr {
        let tuple = elem
            .as_array()
            .context("busctl EnvironmentFiles entry is not a tuple array")?;
        if tuple.len() < 2 {
            anyhow::bail!("busctl EnvironmentFiles tuple has fewer than 2 fields");
        }
        let path = tuple[0]
            .as_str()
            .context("busctl EnvironmentFiles path is not a string")?
            .to_string();
        let ignore_missing = tuple[1]
            .as_bool()
            .context("busctl EnvironmentFiles flag is not a bool")?;
        out.push((path, ignore_missing));
    }
    Ok(out)
}

/// Strictly parse ONE atomic `org.freedesktop.DBus.Properties.GetAll` response
/// for `org.freedesktop.systemd1.Service` (Round 29 P1-1, P1-2).
fn parse_busctl_service_props(output: &[u8]) -> Result<SystemdBusctlServiceProps> {
    let val: serde_json::Value =
        serde_json::from_slice(output).context("failed to parse busctl Properties.GetAll JSON")?;
    if val.get("type").and_then(|v| v.as_str()) != Some("a{sv}") {
        anyhow::bail!(
            "busctl Properties.GetAll JSON unexpected type {:?} (expected \"a{{sv}}\")",
            val.get("type")
        );
    }
    let data = val
        .get("data")
        .and_then(|d| d.as_array())
        .context("busctl Properties.GetAll JSON missing `data` array")?;
    if data.len() != 1 {
        anyhow::bail!(
            "busctl Properties.GetAll JSON returned {} entries (expected 1 property dictionary)",
            data.len()
        );
    }
    let map = data[0]
        .as_object()
        .context("busctl Properties.GetAll JSON data[0] is not an object")?;
    let req = |name: &str| -> Result<&serde_json::Value> {
        map.get(name)
            .with_context(|| format!("busctl Properties.GetAll missing required property '{name}'"))
    };

    let exec_start_ex = parse_busctl_exec_start_ex_value(req("ExecStartEx")?)?;
    let environment = parse_busctl_string_array_value(req("Environment")?, "Environment")?;
    let environment_files = parse_busctl_environment_files_value(req("EnvironmentFiles")?)?;
    let unset_environment =
        parse_busctl_string_array_value(req("UnsetEnvironment")?, "UnsetEnvironment")?;
    let pass_environment =
        parse_busctl_string_array_value(req("PassEnvironment")?, "PassEnvironment")?;

    // Check every secondary execution hook in the atomic snapshot so stale
    // drop-ins with `ExecStartPre`/`ExecStartPost`/`ExecCondition`/`ExecReload`/
    // `ExecStop`/`ExecStopPost` cannot survive after the drop-in file on disk
    // becomes harmless (Round 29 P1-2).
    let mut non_empty_exec_hooks = Vec::new();
    for hook in [
        "ExecStartPre",
        "ExecStartPost",
        "ExecCondition",
        "ExecReload",
        "ExecStop",
        "ExecStopPost",
    ] {
        let arr = req(hook)?
            .get("data")
            .and_then(|d| d.as_array())
            .with_context(|| format!("busctl {hook} JSON missing `data` array"))?;
        if !arr.is_empty() {
            non_empty_exec_hooks.push(hook.to_string());
        }
    }
    for hook_ex in [
        "ExecStartPreEx",
        "ExecStartPostEx",
        "ExecConditionEx",
        "ExecReloadEx",
        "ExecStopEx",
        "ExecStopPostEx",
    ] {
        if let Some(v) = map.get(hook_ex) {
            let arr = v
                .get("data")
                .and_then(|d| d.as_array())
                .with_context(|| format!("busctl {hook_ex} JSON missing `data` array"))?;
            if !arr.is_empty() {
                non_empty_exec_hooks.push(hook_ex.to_string());
            }
        }
    }

    let mut unexpected_sandbox_or_cred = Vec::new();
    for str_prop in [
        "RootDirectory",
        "RootImage",
        "RootVerity",
        "RootHashPath",
        "RootHashSignaturePath",
    ] {
        if let Some(v) = map.get(str_prop) {
            let s = v
                .get("data")
                .and_then(|d| d.as_str())
                .with_context(|| format!("busctl {str_prop} JSON missing string `data`"))?;
            if !s.is_empty() {
                unexpected_sandbox_or_cred.push(format!("{str_prop}={s}"));
            }
        }
    }
    for default_no_prop in ["ProtectHome", "ProtectSystem"] {
        if let Some(v) = map.get(default_no_prop) {
            let s = v
                .get("data")
                .and_then(|d| d.as_str())
                .with_context(|| format!("busctl {default_no_prop} JSON missing string `data`"))?;
            if !s.is_empty() && s != "no" {
                unexpected_sandbox_or_cred.push(format!("{default_no_prop}={s}"));
            }
        }
    }
    for bool_prop in [
        "DynamicUser",
        "PrivateTmp",
        "PrivateUsers",
        "PrivateNetwork",
    ] {
        if let Some(v) = map.get(bool_prop) {
            let b = v
                .get("data")
                .and_then(|d| d.as_bool())
                .with_context(|| format!("busctl {bool_prop} JSON missing bool `data`"))?;
            if b {
                unexpected_sandbox_or_cred.push(format!("{bool_prop}=true"));
            }
        }
    }
    for arr_prop in [
        "LoadCredential",
        "LoadCredentialEncrypted",
        "SetCredential",
        "SetCredentialEncrypted",
        "ImportCredential",
        "BindPaths",
        "BindReadOnlyPaths",
        "TemporaryFileSystem",
        "MountImages",
        "ExtensionImages",
        "ExtensionDirectories",
        "RootImageOptions",
        "RootHash",
        "RootHashSignature",
        "InaccessiblePaths",
        "ReadOnlyPaths",
        "ReadWritePaths",
        "ExecPaths",
        "NoExecPaths",
        "ExecSearchPath",
    ] {
        if let Some(v) = map.get(arr_prop) {
            let arr = v
                .get("data")
                .and_then(|d| d.as_array())
                .with_context(|| format!("busctl {arr_prop} JSON missing `data` array"))?;
            if !arr.is_empty() {
                unexpected_sandbox_or_cred.push(arr_prop.to_string());
            }
        }
    }

    let working_directory = match map.get("WorkingDirectory") {
        Some(v) => Some(
            v.get("data")
                .and_then(|d| d.as_str())
                .context("busctl WorkingDirectory JSON missing string `data`")?
                .to_string(),
        ),
        None => None,
    };

    Ok(SystemdBusctlServiceProps {
        exec_start_ex,
        working_directory,
        environment,
        environment_files,
        unset_environment,
        pass_environment,
        non_empty_exec_hooks,
        unexpected_sandbox_or_cred,
    })
}

/// Query the running `systemd --user` manager's authoritative `Environment`
/// string-array property via `busctl --json=short` to establish the effective
/// configuration directory inherited by a legacy `main`-format unit that omits
/// `XDG_CONFIG_HOME=` (Round 53 P2-8).
fn query_systemd_manager_env(
    abort_on_cancel: bool,
) -> Result<std::collections::BTreeMap<String, String>> {
    let mut cmd = std::process::Command::new("busctl");
    cmd.args([
        "--user",
        "--json=short",
        "get-property",
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
        "Environment",
    ]);
    let out = run_service_cmd(
        &mut cmd,
        abort_on_cancel,
        "busctl --user get-property org.freedesktop.systemd1.Manager Environment",
    )?;
    if !out.status.success() {
        anyhow::bail!(
            "failed to query systemd --user Manager.Environment (exit {:?}): {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let val: serde_json::Value = serde_json::from_slice(&out.stdout)
        .context("systemd --user Manager.Environment returned malformed JSON")?;
    if val.get("type").and_then(|t| t.as_str()) != Some("as") {
        anyhow::bail!("systemd --user Manager.Environment returned unexpected D-Bus type");
    }
    let arr = val
        .get("data")
        .and_then(|d| d.as_array())
        .context("systemd --user Manager.Environment JSON missing array data")?;
    let mut map = std::collections::BTreeMap::new();
    for item in arr {
        let entry = item
            .as_str()
            .context("systemd --user Manager.Environment contains non-string entry")?;
        let Some((k, v)) = entry.split_once('=') else {
            anyhow::bail!("systemd --user Manager.Environment contains malformed entry '{entry}'");
        };
        if k.is_empty() {
            anyhow::bail!("systemd --user Manager.Environment contains empty-key entry");
        }
        map.insert(k.to_string(), v.to_string());
    }
    Ok(map)
}

/// Validate effective `XDG_CONFIG_HOME`, `XDG_STATE_HOME`, and `XDG_DATA_HOME`
/// independently against explicit unit environment entries and (when omitted)
/// `systemd --user` `Manager.Environment` so fully legacy OR partially-pinned
/// units inheriting relative XDG paths never pass snapshot, viability, or
/// forced-public/open restoration (Round 67 P2-16, Round 68 P2-23).
fn validate_systemd_xdg_env_from_map(
    unit_env: &std::collections::BTreeMap<String, String>,
    mgr_env: Option<&std::collections::BTreeMap<String, String>>,
) -> Result<()> {
    for key in ["XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_DATA_HOME"] {
        let effective = match unit_env.get(key) {
            Some(v) => Some(v.as_str()),
            None => mgr_env.and_then(|m| m.get(key)).map(String::as_str),
        };
        if let Some(val) = effective.filter(|s| !s.is_empty()) {
            if !Path::new(val).is_absolute() {
                anyhow::bail!(
                    "effective systemd service {key} ('{val}') is a relative path; \
                     fix manager environment or reinstall service with explicit absolute XDG paths"
                );
            }
        }
    }
    Ok(())
}

fn validate_systemd_xdg_state_and_data_from_map(
    unit_env: &std::collections::BTreeMap<String, String>,
    mgr_env: Option<&std::collections::BTreeMap<String, String>>,
) -> Result<()> {
    validate_systemd_xdg_env_from_map(unit_env, mgr_env)
}

/// Establish `systemd --user`'s inherited configuration directory (and any
/// omitted `XDG_STATE_HOME`/`XDG_DATA_HOME`) for a legacy `main`-format unit
/// omitting `XDG_CONFIG_HOME=` and verify it resolves to the CLI's verified
/// configuration directory without relative XDG paths (Round 53 P2-8, Round 67
/// P2-16).
fn verify_systemd_legacy_inherited_config_root(
    expected_dir: Option<&Path>,
    unit_env: &std::collections::BTreeMap<String, String>,
    abort_on_cancel: bool,
) -> Result<()> {
    let cli_root = crate::hub::paths::resolved_config_root().ok_or_else(|| {
        anyhow::anyhow!("cannot determine CLI configuration root for legacy systemd verification")
    })?;
    let mgr_env = query_systemd_manager_env(abort_on_cancel)?;
    validate_systemd_xdg_state_and_data_from_map(unit_env, Some(&mgr_env))?;
    let inherited_root = if let Some(xdg) = mgr_env.get("XDG_CONFIG_HOME").filter(|v| !v.is_empty())
    {
        let p = PathBuf::from(xdg);
        if !p.is_absolute() {
            anyhow::bail!(
                "systemd --user Manager.Environment sets relative XDG_CONFIG_HOME='{xdg}'; \
                 cannot verify inherited configuration directory for legacy unit"
            );
        }
        p
    } else if let Some(home) = mgr_env.get("HOME").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(home);
        if !p.is_absolute() {
            anyhow::bail!(
                "systemd --user Manager.Environment sets relative HOME='{home}'; \
                 cannot verify inherited configuration directory for legacy unit"
            );
        }
        p.join(".config")
    } else {
        anyhow::bail!(
            "systemd --user Manager.Environment defines neither XDG_CONFIG_HOME nor HOME; \
             cannot verify inherited configuration directory for legacy unit"
        );
    };
    let inherited_cryo = inherited_root.join("cryo");
    if !same_config_dir_identity(&inherited_cryo, &cli_root.join("cryo")) {
        anyhow::bail!(
            "systemd --user Manager.Environment inherits config root '{}' instead of CLI config root '{}'; \
             refusing legacy unpinned unit reactivation",
            inherited_root.display(),
            cli_root.display()
        );
    }
    if let Some(exp_dir) = expected_dir {
        if !same_config_dir_identity(&inherited_cryo, exp_dir) {
            anyhow::bail!(
                "systemd --user Manager.Environment inherits config dir '{}' instead of pinned restore config dir '{}'; \
                 refusing legacy unpinned unit reactivation",
                inherited_cryo.display(),
                exp_dir.display()
            );
        }
    }
    Ok(())
}

fn verify_loaded_systemd_service_props(
    props: &SystemdBusctlServiceProps,
    expected_bytes: &[u8],
    config_env_mode: ConfigEnvMatchMode<'_>,
    abort_on_cancel: bool,
) -> Result<()> {
    let unit_spec = extract_systemd_unit_effective_spec(expected_bytes);
    if !unit_spec.parse_ok {
        anyhow::bail!(
            "unit file environment directives could not be strictly parsed to verify manager-loaded service properties"
        );
    }
    if unit_spec.has_extra_exec_hooks || !props.non_empty_exec_hooks.is_empty() {
        anyhow::bail!(
            "systemd loaded unexpected execution hook(s) ({:?}); refusing unverified hooks",
            props.non_empty_exec_hooks
        );
    }
    if unit_spec.has_sandbox_or_cred_overrides || !props.unexpected_sandbox_or_cred.is_empty() {
        anyhow::bail!(
            "systemd loaded unexpected sandbox/credential override(s) ({:?}); refusing unverified service state",
            props.unexpected_sandbox_or_cred
        );
    }
    if unit_spec.has_env_file || !props.environment_files.is_empty() {
        anyhow::bail!(
            "systemd loaded unexpected EnvironmentFiles ({:?}); refusing unprovable environment",
            props.environment_files
        );
    }
    if unit_spec.has_unset_env || !props.unset_environment.is_empty() {
        anyhow::bail!(
            "systemd loaded unexpected UnsetEnvironment ({:?}); refusing unprovable environment",
            props.unset_environment
        );
    }
    if unit_spec.has_pass_env || !props.pass_environment.is_empty() {
        anyhow::bail!(
            "systemd loaded unexpected PassEnvironment ({:?}); refusing unprovable environment",
            props.pass_environment
        );
    }

    let mut loaded_env_map = std::collections::BTreeMap::new();
    for entry in &props.environment {
        let Some((k, v)) = entry.split_once('=') else {
            anyhow::bail!(
                "systemd loaded malformed Environment entry '{entry}'; refusing unprovable environment"
            );
        };
        if k.is_empty() {
            anyhow::bail!(
                "systemd loaded empty-key Environment entry '{entry}'; refusing unprovable environment"
            );
        }
        loaded_env_map.insert(k.to_string(), v.to_string());
    }

    if loaded_env_map != unit_spec.environment_map {
        anyhow::bail!(
            "systemd manager-loaded Environment keys {:?} / values differ from unit file declaration {:?}",
            loaded_env_map.keys().collect::<Vec<_>>(),
            unit_spec.environment_map.keys().collect::<Vec<_>>()
        );
    }

    if let Some(ref loaded_wd) = props.working_directory {
        let expected_wd = unit_spec.working_directory.as_deref().unwrap_or("");
        let wd_matches = loaded_wd == expected_wd
            || (!loaded_wd.is_empty()
                && !expected_wd.is_empty()
                && same_config_dir_identity(Path::new(loaded_wd), Path::new(expected_wd)));
        if !wd_matches {
            anyhow::bail!(
                "systemd manager-loaded WorkingDirectory ('{loaded_wd}') differs from unit file declaration ({:?})",
                unit_spec.working_directory
            );
        }
    }

    match config_env_mode {
        ConfigEnvMatchMode::None => {
            // Forced-public restoration and generic unit verification MUST
            // still validate every explicit AND omitted-inherited XDG path
            // (`XDG_CONFIG_HOME`, `XDG_STATE_HOME`, `XDG_DATA_HOME`)
            // independently (Round 68 P2-23).
            validate_systemd_xdg_env_from_map(&loaded_env_map, None)?;
            if !loaded_env_map.contains_key("XDG_CONFIG_HOME")
                || !loaded_env_map.contains_key("XDG_STATE_HOME")
                || !loaded_env_map.contains_key("XDG_DATA_HOME")
            {
                let mgr_env = query_systemd_manager_env(abort_on_cancel)?;
                validate_systemd_xdg_env_from_map(&loaded_env_map, Some(&mgr_env))?;
            }
        }
        ConfigEnvMatchMode::AllowLegacyUnpinned { expected_dir }
        | ConfigEnvMatchMode::RequirePinned { expected_dir } => {
            if loaded_env_map.contains_key("HOME") {
                anyhow::bail!(
                    "systemd loaded unexpected HOME environment override; refusing unprovable configuration environment"
                );
            }
            let loaded_xdg = loaded_env_map.get("XDG_CONFIG_HOME").map(String::as_str);
            validate_systemd_xdg_env_from_map(&loaded_env_map, None)?;
            if matches!(
                config_env_mode,
                ConfigEnvMatchMode::AllowLegacyUnpinned { .. }
            ) && loaded_xdg.is_none()
            {
                verify_systemd_legacy_inherited_config_root(
                    expected_dir,
                    &loaded_env_map,
                    abort_on_cancel,
                )?;
            } else {
                if !unit_config_env_matches_cli(loaded_xdg)
                    || expected_dir.is_some_and(|dir| !unit_config_env_matches_dir(loaded_xdg, dir))
                {
                    anyhow::bail!(
                        "systemd manager-loaded XDG_CONFIG_HOME ({loaded_xdg:?}) does not match verified Cryohub config root"
                    );
                }
                // Even when `XDG_CONFIG_HOME` IS pinned, a partially-pinned
                // unit omitting `XDG_STATE_HOME` or `XDG_DATA_HOME` still
                // inherits them from `Manager.Environment` (Round 68 P2-23).
                if !loaded_env_map.contains_key("XDG_STATE_HOME")
                    || !loaded_env_map.contains_key("XDG_DATA_HOME")
                {
                    let mgr_env = query_systemd_manager_env(abort_on_cancel)?;
                    validate_systemd_xdg_env_from_map(&loaded_env_map, Some(&mgr_env))?;
                }
            }
        }
    }
    Ok(())
}

enum BusctlExecQuery {
    Structured(SystemdBusctlServiceProps),
    ToolNotFound,
}

fn remaining_systemd_cmd_timeout(
    deadline: Option<std::time::Instant>,
    action: &str,
) -> Result<std::time::Duration> {
    match deadline {
        None => Ok(SERVICE_CMD_TIMEOUT),
        Some(dl) => {
            let now = std::time::Instant::now();
            if now >= dl {
                anyhow::bail!("timed out before running {action} within convergence deadline");
            }
            Ok(dl.saturating_duration_since(now).min(SERVICE_CMD_TIMEOUT))
        }
    }
}

/// Query the running `systemd --user` manager's authoritative `UnitPath`
/// string-array property via `busctl --json=short` with an explicit timeout
/// (Round 34 P2-2, Round 57 P2-9).
fn query_systemd_manager_unit_paths_with_timeout(
    timeout: std::time::Duration,
    abort_on_cancel: bool,
) -> Result<Option<Vec<PathBuf>>> {
    let mut cmd = std::process::Command::new("busctl");
    cmd.args([
        "--user",
        "--json=short",
        "get-property",
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
        "UnitPath",
    ]);
    let out = match run_service_cmd_with_timeout(
        &mut cmd,
        timeout,
        abort_on_cancel,
        "busctl --user get-property org.freedesktop.systemd1.Manager UnitPath",
    ) {
        Ok(out) if out.status.success() => out,
        Ok(_) => return Ok(None),
        Err(err) => {
            let not_found = err.chain().any(|cause| {
                cause
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io_e| io_e.kind() == std::io::ErrorKind::NotFound)
            });
            if not_found {
                return Ok(None);
            }
            return Err(err);
        }
    };
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
        return Ok(None);
    };
    if val.get("type").and_then(|v| v.as_str()) != Some("as") {
        return Ok(None);
    }
    let Ok(raw_paths) = parse_busctl_string_array_value(&val, "UnitPath") else {
        return Ok(None);
    };
    let mut paths: Vec<PathBuf> = Vec::new();
    for raw in raw_paths {
        let p = PathBuf::from(raw);
        if p.is_absolute()
            && !paths
                .iter()
                .any(|existing| existing == &p || same_config_dir_identity(existing, &p))
        {
            paths.push(p);
        }
    }
    Ok(Some(paths))
}

fn query_systemd_manager_unit_paths(abort_on_cancel: bool) -> Result<Option<Vec<PathBuf>>> {
    query_systemd_manager_unit_paths_with_timeout(SERVICE_CMD_TIMEOUT, abort_on_cancel)
}

/// Compute the user systemd unit search paths from environment variables,
/// matching `systemd-analyze --user unit-paths` / upstream systemd
/// `path-lookup.c` (Round 33 P2-3, Round 34 P2-2):
/// - Always retains `/usr/local/share/systemd/user` and
///   `/usr/share/systemd/user` alongside custom `XDG_DATA_DIRS`.
/// - Honors `SYSTEMD_UNIT_PATH`: unset uses defaults, empty `""` yields empty,
///   trailing `:` appends defaults, internal/leading empty segments are skipped,
///   and relative paths resolve against the current working directory.
pub(super) fn systemd_unit_paths_from_env() -> Vec<PathBuf> {
    let mut standard_bases: Vec<PathBuf> = Vec::new();
    let home = dirs::home_dir();
    let cwd = std::env::current_dir().ok();
    let resolve_dir = |raw: &str| -> Option<PathBuf> {
        let p = PathBuf::from(raw);
        if p.is_absolute() {
            Some(p)
        } else {
            cwd.as_ref().map(|c| c.join(p))
        }
    };

    // Match systemd 252 `path-lookup.c` / `systemd-analyze --user unit-paths`
    // exactly for unset vs empty vs relative XDG variables (Round 35 P3-2,
    // Round 36 P3-3):
    let cfg_root = match std::env::var("XDG_CONFIG_HOME") {
        Ok(v) if !v.is_empty() => resolve_dir(&v),
        Ok(_) => Some(PathBuf::from("/")),
        Err(_) => home.as_ref().map(|h| h.join(".config")),
    };
    let runtime_root = match std::env::var("XDG_RUNTIME_DIR") {
        Ok(v) if !v.is_empty() => resolve_dir(&v),
        Ok(_) => Some(PathBuf::from("/")),
        Err(_) => None,
    };

    if let Some(ref cfg) = cfg_root {
        standard_bases.push(cfg.join("systemd/user.control"));
    }
    if let Some(ref rt) = runtime_root {
        standard_bases.push(rt.join("systemd/user.control"));
        standard_bases.push(rt.join("systemd/transient"));
        standard_bases.push(rt.join("systemd/generator.early"));
    }
    if let Some(ref cfg) = cfg_root {
        standard_bases.push(cfg.join("systemd/user"));
    }
    match std::env::var("XDG_CONFIG_DIRS") {
        Ok(cfg_dirs) => {
            // Explicitly set (including empty `""`): do NOT inject `/etc/xdg/systemd/user`.
            for raw in cfg_dirs.split(':') {
                if !raw.is_empty() {
                    if let Some(dir) = resolve_dir(raw) {
                        standard_bases.push(dir.join("systemd/user"));
                    }
                }
            }
        }
        Err(_) => {
            standard_bases.push(PathBuf::from("/etc/xdg/systemd/user"));
        }
    }
    standard_bases.push(PathBuf::from("/etc/systemd/user"));
    if let Some(ref rt) = runtime_root {
        standard_bases.push(rt.join("systemd/user"));
    }
    standard_bases.push(PathBuf::from("/run/systemd/user"));
    if let Some(ref rt) = runtime_root {
        standard_bases.push(rt.join("systemd/generator"));
    }
    match std::env::var("XDG_DATA_HOME") {
        Ok(v) if !v.is_empty() => {
            if let Some(dir) = resolve_dir(&v) {
                standard_bases.push(dir.join("systemd/user"));
            }
        }
        Ok(_) => {
            // Verified against systemd 252 (`systemd-analyze --user unit-paths`):
            // explicitly empty `XDG_DATA_HOME=""` includes `/systemd/user`
            // immediately after `/run/systemd/user` (Round 37 P3-2).
            standard_bases.push(PathBuf::from("/systemd/user"));
        }
        Err(_) => {
            if let Some(ref h) = home {
                standard_bases.push(h.join(".local/share/systemd/user"));
            }
        }
    }
    match std::env::var("XDG_DATA_DIRS") {
        Ok(data_dirs) => {
            for raw in data_dirs.split(':') {
                if !raw.is_empty() {
                    if let Some(dir) = resolve_dir(raw) {
                        standard_bases.push(dir.join("systemd/user"));
                    }
                }
            }
            // When `XDG_DATA_DIRS` is set (including empty `""`), systemd
            // appends vendor lib/share dirs in this exact order.
            standard_bases.push(PathBuf::from("/usr/local/lib/systemd/user"));
            standard_bases.push(PathBuf::from("/usr/local/share/systemd/user"));
            standard_bases.push(PathBuf::from("/usr/lib/systemd/user"));
            standard_bases.push(PathBuf::from("/usr/share/systemd/user"));
            standard_bases.push(PathBuf::from("/lib/systemd/user"));
        }
        Err(_) => {
            // When `XDG_DATA_DIRS` is unset, systemd defaults XDG_DATA_DIRS to
            // `/usr/local/share:/usr/share` BEFORE the vendor lib directories.
            standard_bases.push(PathBuf::from("/usr/local/share/systemd/user"));
            standard_bases.push(PathBuf::from("/usr/share/systemd/user"));
            standard_bases.push(PathBuf::from("/usr/local/lib/systemd/user"));
            standard_bases.push(PathBuf::from("/usr/lib/systemd/user"));
            standard_bases.push(PathBuf::from("/lib/systemd/user"));
        }
    }
    if let Some(ref rt) = runtime_root {
        standard_bases.push(rt.join("systemd/generator.late"));
    }

    let mut search_bases: Vec<PathBuf> = Vec::new();
    let mut push_base = |dir: PathBuf| {
        if !dir.is_absolute() {
            return;
        }
        if search_bases
            .iter()
            .any(|existing| existing == &dir || same_config_dir_identity(existing, &dir))
        {
            return;
        }
        search_bases.push(dir);
    };

    match std::env::var("SYSTEMD_UNIT_PATH") {
        Ok(unit_path_env) => {
            if !unit_path_env.is_empty() {
                let append_defaults = unit_path_env.ends_with(':');
                for raw in unit_path_env.split(':') {
                    if raw.is_empty() {
                        continue;
                    }
                    if let Some(dir) = resolve_dir(raw) {
                        push_base(dir);
                    }
                }
                if append_defaults {
                    for std_dir in standard_bases {
                        push_base(std_dir);
                    }
                }
            }
        }
        Err(_) => {
            for std_dir in standard_bases {
                push_base(std_dir);
            }
        }
    }
    search_bases
}

/// Discover effective on-disk systemd user drop-in `.conf` files that apply to
/// `label` (even before `daemon-reload` updates systemd's reported `DropInPaths`),
/// preferring the running manager's structured `UnitPath` D-Bus property and
/// falling back to [`systemd_unit_paths_from_env`] when unavailable.
///
/// Resolves same-name drop-in shadowing and `/dev/null` masking using systemd's
/// exact two-phase precedence order (verified with `systemd-analyze --user verify`):
/// 1. Unit-specific (`<label>.service.d`) and hierarchical dash-prefix
///    (`<longest-prefix>-.service.d` down to `<shortest-prefix>-.service.d`)
///    directories across `search_bases` in search-path order.
/// 2. Type-wide `service.d` directories across `search_bases` in search-path order.
///
/// (Round 31 P2-2, Round 32 P2-8, Round 33 P2-3, Round 34 P2-2, Round 35 P3-3).
#[cfg(test)]
pub(super) fn discover_on_disk_systemd_dropins(label: &str) -> Result<Vec<String>> {
    let manager_paths = query_systemd_manager_unit_paths(true)?;
    discover_on_disk_systemd_dropins_with_manager_paths(label, manager_paths.as_deref())
}

fn discover_on_disk_systemd_dropins_with_manager_paths(
    label: &str,
    manager_paths: Option<&[PathBuf]>,
) -> Result<Vec<String>> {
    let search_bases = match manager_paths {
        Some(paths) => paths.to_vec(),
        None => systemd_unit_paths_from_env(),
    };

    // Phase 1 subdirectories: exact unit name, then longest-to-shortest dash prefixes.
    let mut unit_subdirs = vec![format!("{label}.service.d")];
    for (idx, ch) in label.char_indices().rev() {
        if ch == '-' && idx > 0 {
            unit_subdirs.push(format!("{}-.service.d", &label[..idx]));
        }
    }

    let mut ordered_dirs = Vec::with_capacity(search_bases.len() * (unit_subdirs.len() + 1));
    for base in &search_bases {
        for sub in &unit_subdirs {
            ordered_dirs.push(base.join(sub));
        }
    }
    for base in &search_bases {
        ordered_dirs.push(base.join("service.d"));
    }

    // First-seen basename in `ordered_dirs` wins; a symlink to `/dev/null`
    // masks shadowed lower-priority files of the same name.
    let mut effective: std::collections::BTreeMap<String, Option<String>> =
        std::collections::BTreeMap::new();
    for dir in ordered_dirs {
        let meta = match std::fs::symlink_metadata(&dir) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                anyhow::bail!(
                    "failed to inspect systemd drop-in directory '{}': {e}",
                    dir.display()
                );
            }
        };
        if meta.file_type().is_symlink() {
            anyhow::bail!(
                "systemd drop-in directory '{}' is a symlink; refusing unverified drop-in configuration",
                dir.display()
            );
        }
        if !meta.file_type().is_dir() {
            anyhow::bail!(
                "systemd drop-in path '{}' is not a directory; refusing unverified drop-in configuration",
                dir.display()
            );
        }
        let entries = std::fs::read_dir(&dir).with_context(|| {
            format!(
                "failed to enumerate systemd drop-in directory '{}'",
                dir.display()
            )
        })?;
        for entry_res in entries {
            let entry = entry_res.with_context(|| {
                format!(
                    "failed to read entry in systemd drop-in directory '{}'",
                    dir.display()
                )
            })?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("conf") {
                continue;
            }
            let Some(file_name) = entry.file_name().to_str().map(String::from) else {
                anyhow::bail!(
                    "systemd drop-in filename '{}' is not valid UTF-8; refusing unverified drop-in configuration",
                    path.display()
                );
            };
            if effective.contains_key(&file_name) {
                continue;
            }
            let is_dev_null_mask = std::fs::symlink_metadata(&path)
                .ok()
                .is_some_and(|m| m.file_type().is_symlink())
                && std::fs::read_link(&path)
                    .ok()
                    .is_some_and(|target| target == Path::new("/dev/null"));
            if is_dev_null_mask {
                effective.insert(file_name, None);
            } else {
                effective.insert(file_name, Some(path.display().to_string()));
            }
        }
    }
    Ok(effective.into_values().flatten().collect())
}

fn linux_busctl_fallback_hint(label_prefix: &str) -> &'static str {
    match label_prefix {
        "hub" => {
            "run `CRYO_NO_SERVICE=1 cryohub start --foreground` instead (and retrieve your login token with `cryohub token owner`)"
        }
        "daemon" => {
            "set `CRYO_NO_SERVICE=1` when running `cryo start` to launch a background process without systemd"
        }
        _ => "run the service in the foreground or under your own supervisor instead",
    }
}

fn linux_busctl_fallback_hint_for_label(label: &str) -> &'static str {
    let prefix = label
        .strip_prefix("com.cryo.")
        .and_then(|rest| rest.split('.').next())
        .unwrap_or("");
    linux_busctl_fallback_hint(prefix)
}

/// Preflight that `busctl` is installed, supports `--json=short`, can reach
/// the user systemd D-Bus manager, AND (when an existing unit is already
/// loaded) actually supports `Properties.GetAll` with the required service
/// property schema BEFORE mutating an existing installation (Round 30 P2-1/P3-2,
/// Round 31 P2-1, Round 34 P3-4).
fn preflight_systemd_busctl_capability(
    label_prefix: &str,
    label: &str,
    existing_loaded: bool,
    abort_on_cancel: bool,
) -> Result<()> {
    let fallback_hint = linux_busctl_fallback_hint(label_prefix);
    let mut cmd = std::process::Command::new("busctl");
    cmd.args([
        "--user",
        "--json=short",
        "call",
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.DBus.Peer",
        "Ping",
    ]);
    match run_service_cmd(
        &mut cmd,
        abort_on_cancel,
        "busctl --user --json=short preflight",
    ) {
        Ok(out) if out.status.success() => {}
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            anyhow::bail!(
                "`busctl --user --json=short` preflight failed (exit {:?}: {stderr}); \
                 Linux service installation requires `systemd --user` and `busctl` with structured JSON D-Bus support \
                 (or {fallback_hint})",
                out.status.code()
            )
        }
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
        {
            anyhow::bail!(
                "`busctl` is unavailable to verify structured systemd service properties; \
                 refusing to install or mutate systemd units without `busctl --json=short` \
                 ({fallback_hint})"
            )
        }
        Err(e) => {
            return Err(e.context(format!(
                "failed to preflight `busctl --user --json=short` before mutating systemd unit ({fallback_hint})"
            )));
        }
    }
    if existing_loaded {
        match query_systemd_service_props(label, abort_on_cancel).with_context(|| {
            format!(
                "failed to verify structured systemd service properties via `busctl --user --json=short` ({fallback_hint})"
            )
        })? {
            BusctlExecQuery::Structured(_) => {}
            BusctlExecQuery::ToolNotFound => {
                anyhow::bail!(
                    "`busctl` is unavailable to verify structured systemd service properties; \
                     refusing to mutate existing systemd unit without `busctl --json=short` \
                     ({fallback_hint})"
                );
            }
        }
    }
    Ok(())
}

fn query_systemd_service_props_with_timeout(
    label: &str,
    timeout: std::time::Duration,
    abort_on_cancel: bool,
) -> Result<BusctlExecQuery> {
    let obj_path = systemd_dbus_unit_object_path(label);
    let mut cmd = std::process::Command::new("busctl");
    // Retrieve all Service properties in ONE atomic D-Bus `Properties.GetAll`
    // RPC rather than `busctl get-property` (which executes separate sequential
    // `Properties.Get` calls that can straddle a concurrent reload) (Round 29 P1-1).
    cmd.args([
        "--user",
        "--json=short",
        "call",
        "org.freedesktop.systemd1",
        &obj_path,
        "org.freedesktop.DBus.Properties",
        "GetAll",
        "s",
        "org.freedesktop.systemd1.Service",
    ]);
    match run_service_cmd_with_timeout(
        &mut cmd,
        timeout,
        abort_on_cancel,
        "busctl --user call org.freedesktop.DBus.Properties GetAll org.freedesktop.systemd1.Service",
    ) {
        Ok(out) => {
            if !out.status.success() {
                anyhow::bail!(
                    "busctl Properties.GetAll failed for {label} (exit {:?}): {}",
                    out.status.code(),
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            Ok(BusctlExecQuery::Structured(parse_busctl_service_props(
                &out.stdout,
            )?))
        }
        Err(err) => {
            let not_found = err.chain().any(|cause| {
                cause
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io_e| io_e.kind() == std::io::ErrorKind::NotFound)
            });
            if not_found {
                Ok(BusctlExecQuery::ToolNotFound)
            } else {
                Err(err)
            }
        }
    }
}

fn query_systemd_service_props(label: &str, abort_on_cancel: bool) -> Result<BusctlExecQuery> {
    query_systemd_service_props_with_timeout(label, SERVICE_CMD_TIMEOUT, abort_on_cancel)
}

type RestoredUnitFile = (PathBuf, Vec<u8>, Option<Vec<String>>, Option<u32>);

/// Strict allowlist of demonstrably execution- and containment-inert systemd
/// drop-in policy directives (timeouts, OOM/resource limits, and logging
/// metadata) commonly shipped by Linux distributions such as Fedora's
/// `service.d/10-timeout-abort.conf` (`TimeoutStopFailureMode=abort`).
const HARMLESS_SYSTEMD_POLICY_DROPIN_KEYS: &[&str] = &[
    // Timeouts & watchdog (including Fedora's TimeoutStopFailureMode=abort)
    "TimeoutStartSec",
    "TimeoutStopSec",
    "TimeoutAbortSec",
    "TimeoutSec",
    "TimeoutStopFailureMode",
    "WatchdogSec",
    "RuntimeMaxSec",
    // Resource, OOM, cgroup accounting
    "OOMPolicy",
    "OOMScoreAdjust",
    "MemoryAccounting",
    "MemoryHigh",
    "MemoryMax",
    "MemorySwapMax",
    "CPUAccounting",
    "CPUQuota",
    "CPUWeight",
    "IOAccounting",
    "IOWeight",
    "TasksAccounting",
    "TasksMax",
    "LimitNOFILE",
    "LimitNPROC",
    "LimitCORE",
    "LimitAS",
    "LimitMEMLOCK",
    "Slice",
    "ManagedOOMSwap",
    "ManagedOOMMemoryPressure",
    "ManagedOOMMemoryPressureLimit",
    "ManagedOOMPreference",
    "DefaultMemoryMin",
    "DefaultMemoryLow",
    // Logging metadata
    "SyslogIdentifier",
    "LogLevelMax",
    "LogRateLimitIntervalSec",
    "LogRateLimitBurst",
];

pub(super) fn verify_harmless_policy_only_systemd_dropins(drop_in_paths: &[String]) -> Result<()> {
    for raw_path in drop_in_paths {
        let p = Path::new(raw_path);
        let Some((bytes, _)) = read_regular_file_bounded_no_follow(p, "active systemd drop-in")
            .with_context(|| {
                format!(
                    "cannot inspect active systemd drop-in '{}' to verify it is policy-only",
                    p.display()
                )
            })?
        else {
            anyhow::bail!(
                "active systemd drop-in '{}' disappeared before verification",
                p.display()
            );
        };
        if bytes.len() > 64 * 1024 {
            anyhow::bail!(
                "active systemd drop-in '{}' exceeds 64 KiB safety limit; refusing unverified drop-in",
                p.display()
            );
        }
        let text = String::from_utf8(bytes).with_context(|| {
            format!(
                "cannot read active systemd drop-in '{}' as UTF-8",
                p.display()
            )
        })?;
        let mut current_section: Option<String> = None;
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
                continue;
            }
            if trimmed.ends_with('\\') {
                anyhow::bail!(
                    "active systemd drop-in '{}' uses line continuation; refusing unverified drop-in",
                    p.display()
                );
            }
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                current_section = Some(trimmed.to_string());
                continue;
            }
            let Some((key, val)) = trimmed.split_once('=') else {
                anyhow::bail!(
                    "active systemd drop-in '{}' contains unparseable line; refusing unverified drop-in",
                    p.display()
                );
            };
            let key = key.trim();
            let val = val.trim();
            let section_ok = matches!(
                current_section.as_deref(),
                Some("[Service]") | Some("[Unit]")
            );
            if !section_ok || !HARMLESS_SYSTEMD_POLICY_DROPIN_KEYS.contains(&key) {
                anyhow::bail!(
                    "active systemd drop-in '{}' sets non-policy directive '{key}' (section {}); refusing unverified drop-in override",
                    p.display(),
                    current_section.as_deref().unwrap_or("<none>")
                );
            }
            if key == "TimeoutStopFailureMode" && !matches!(val, "terminate" | "abort" | "kill") {
                anyhow::bail!(
                    "active systemd drop-in '{}' sets unsupported TimeoutStopFailureMode='{val}'; refusing unverified drop-in",
                    p.display()
                );
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn verify_effective_systemd_command(
    label: &str,
    state: &SystemdUnitState,
    expected_path: &Path,
    expected_bytes: &[u8],
    expected_args: &[String],
    require_structured_exec_proof: bool,
    require_cli_config_env: bool,
    abort_on_cancel: bool,
) -> Result<SystemdUnitState> {
    verify_effective_systemd_command_with_mode(
        label,
        state,
        expected_path,
        expected_bytes,
        expected_args,
        require_structured_exec_proof,
        if require_cli_config_env {
            ConfigEnvMatchMode::RequirePinned { expected_dir: None }
        } else {
            ConfigEnvMatchMode::None
        },
        abort_on_cancel,
    )
}

#[allow(clippy::too_many_arguments)]
fn verify_effective_systemd_command_with_mode(
    label: &str,
    state: &SystemdUnitState,
    expected_path: &Path,
    expected_bytes: &[u8],
    expected_args: &[String],
    require_structured_exec_proof: bool,
    config_env_mode: ConfigEnvMatchMode<'_>,
    abort_on_cancel: bool,
) -> Result<SystemdUnitState> {
    verify_effective_systemd_command_with_mode_and_deadline(
        label,
        state,
        expected_path,
        expected_bytes,
        expected_args,
        require_structured_exec_proof,
        config_env_mode,
        None,
        abort_on_cancel,
    )
}

#[allow(clippy::too_many_arguments)]
fn verify_effective_systemd_command_with_mode_and_deadline(
    label: &str,
    state: &SystemdUnitState,
    expected_path: &Path,
    expected_bytes: &[u8],
    expected_args: &[String],
    require_structured_exec_proof: bool,
    config_env_mode: ConfigEnvMatchMode<'_>,
    deadline: Option<std::time::Instant>,
    abort_on_cancel: bool,
) -> Result<SystemdUnitState> {
    // Track any `ActiveState=deactivating` observation (either on entry or
    // during the post-`busctl` refresh) so ANY subsequent fallible check
    // (`NeedDaemonReload=yes`, `LoadState`, drop-in error, etc.) preserves the
    // shutdown marker across error returns (Round 47 P2-1).
    let mut saw_deactivating = state.active_state == "deactivating";
    let res: Result<SystemdUnitState> = (|| {
        if state.load_state != "loaded" {
            anyhow::bail!(
                "reloaded unit LoadState is '{}' instead of 'loaded'",
                state.load_state
            );
        }
        if state.need_daemon_reload {
            anyhow::bail!(
                "systemd reports NeedDaemonReload=yes for {label} during command verification \
                 (pending unit or drop-in changes on disk awaiting reload)"
            );
        }
        verify_harmless_policy_only_systemd_dropins(&state.drop_in_paths)?;
        let Some(ref fp) = state.fragment_path else {
            anyhow::bail!("reloaded unit reported no FragmentPath");
        };
        let fp_path = Path::new(fp);
        if !same_existing_service_file_no_follow(fp_path, expected_path) {
            anyhow::bail!(
                "systemd --user loaded '{}' instead of expected '{}'; align XDG_CONFIG_HOME with your systemd user manager and retry",
                fp,
                expected_path.display()
            );
        }
        let Some((on_disk, _)) =
            read_regular_file_bounded_no_follow(fp_path, "loaded systemd FragmentPath")?
        else {
            anyhow::bail!(
                "loaded systemd unit file '{}' disappeared after reload",
                fp_path.display()
            );
        };
        if on_disk != expected_bytes {
            anyhow::bail!(
                "loaded systemd unit file '{}' changed on disk after reload",
                fp_path.display()
            );
        }

        let fallback_hint = linux_busctl_fallback_hint_for_label(label);
        let props_timeout = remaining_systemd_cmd_timeout(deadline, "busctl Properties.GetAll")?;
        match query_systemd_service_props_with_timeout(label, props_timeout, abort_on_cancel)
            .with_context(|| {
                format!(
                    "failed to verify structured systemd service properties via `busctl --user --json=short` ({fallback_hint})"
                )
            })? {
            BusctlExecQuery::Structured(props) => {
                if props.exec_start_ex.len() != 1 {
                    anyhow::bail!(
                        "systemd ExecStartEx reported {} entries (expected exactly 1)",
                        props.exec_start_ex.len()
                    );
                }
                let (eff_path, eff_argv, eff_flags) = &props.exec_start_ex[0];
                if !eff_flags.is_empty() {
                    anyhow::bail!(
                        "systemd ExecStartEx reported unexpected execution flags ({})",
                        eff_flags.join(", ")
                    );
                }
                if eff_path != &expected_args[0] || eff_argv.as_slice() != expected_args {
                    anyhow::bail!(
                        "effective systemd ExecStartEx argv ({eff_argv:?}) did not match expected command ({expected_args:?})"
                    );
                }
                // Verify atomic manager-loaded execution hooks, sandbox/credential
                // directives, and complete `Environment` against the unit file on
                // disk (Round 28 P1-1, Round 29 P1-1/P1-2).
                verify_loaded_systemd_service_props(
                    &props,
                    expected_bytes,
                    config_env_mode,
                    abort_on_cancel,
                )?;
            }
            BusctlExecQuery::ToolNotFound => {
                let _ = require_structured_exec_proof;
                anyhow::bail!(
                    "`busctl` is unavailable to verify exact structured systemd ExecStartEx and environment properties; \
                     refusing to rely on space-flattened `systemctl show` output ({fallback_hint})"
                );
            }
        }

        // Refresh manager provenance and drop-in membership AFTER the blocking
        // `busctl` query so a newly created drop-in + daemon-reload arriving during
        // `busctl` (while ExecStartEx stays unchanged) can never slip through to
        // `enable`, `start`, or `restart` (Round 20 P1-1).
        let refresh_timeout = remaining_systemd_cmd_timeout(deadline, "systemctl --user show")?;
        let post_busctl_state =
            systemd_unit_state_with_timeout(label, refresh_timeout, abort_on_cancel).with_context(
                || format!("failed to refresh systemd state for {label} after busctl"),
            )?;
        if post_busctl_state.active_state == "deactivating" {
            saw_deactivating = true;
        }
        if post_busctl_state.load_state != "loaded" {
            anyhow::bail!(
                "systemd unit {label} LoadState changed to '{}' during command verification",
                post_busctl_state.load_state
            );
        }
        if post_busctl_state.fragment_path != state.fragment_path {
            anyhow::bail!(
                "systemd unit {label} FragmentPath changed during command verification (from {:?} to {:?})",
                state.fragment_path,
                post_busctl_state.fragment_path
            );
        }
        if post_busctl_state.drop_in_paths != state.drop_in_paths {
            anyhow::bail!(
                "systemd unit {label} DropInPaths changed during command verification (from {:?} to {:?}); refusing unverified drop-in",
                state.drop_in_paths,
                post_busctl_state.drop_in_paths
            );
        }
        if post_busctl_state.need_daemon_reload {
            anyhow::bail!(
                "systemd reports NeedDaemonReload=yes for {label} after command verification \
                 (pending unit or drop-in changes appeared during verification)"
            );
        }
        verify_harmless_policy_only_systemd_dropins(&post_busctl_state.drop_in_paths)?;
        Ok(post_busctl_state)
    })();
    res.map_err(|e| {
        if saw_deactivating {
            wrap_shutdown_err(e)
        } else {
            e
        }
    })
}

type RestoredSystemdUnit = (PathBuf, Vec<u8>, Option<Vec<String>>);

pub(super) fn verify_effective_systemd_public_auth(
    label: &str,
    state: &SystemdUnitState,
    restored_files: &[RestoredSystemdUnit],
    abort_on_cancel: bool,
) -> Result<SystemdUnitState> {
    let saw_deactivating = state.active_state == "deactivating";
    let res: Result<SystemdUnitState> = (|| {
        let Some(ref fp) = state.fragment_path else {
            anyhow::bail!("reloaded unit reported no FragmentPath");
        };
        let Some((path, bytes, Some(expected_args))) = restored_files
            .iter()
            .find(|(p, _, _)| same_existing_service_file_no_follow(Path::new(fp), p))
        else {
            anyhow::bail!(
                "reloaded unit FragmentPath '{}' does not match any verified restored unit file",
                fp
            );
        };
        verify_effective_systemd_command(
            label,
            state,
            path,
            bytes,
            expected_args,
            true,
            false,
            abort_on_cancel,
        )
    })();
    res.map_err(|e| {
        if saw_deactivating {
            wrap_shutdown_err(e)
        } else {
            e
        }
    })
}

/// Verify effective execution state after restoring a service in open mode
/// (`force_public = false`) so a newly introduced environment/command drop-in,
/// altered `ExecStart`, stale loaded environment, or missing structured
/// execution proof cannot activate or enable an unprobed binding.
#[allow(clippy::too_many_arguments)]
fn verify_effective_systemd_open_restore(
    label: &str,
    state: &SystemdUnitState,
    restored_files: &[RestoredSystemdUnit],
    had_unverified_drop_ins: bool,
    desired_unit_file_state: &str,
    will_restart: bool,
    allow_legacy_unpinned_xdg: bool,
    expected_cfg_dir: Option<&Path>,
    abort_on_cancel: bool,
) -> Result<SystemdUnitState> {
    let saw_deactivating = state.active_state == "deactivating";
    let res: Result<SystemdUnitState> = (|| {
        if !had_unverified_drop_ins {
            verify_harmless_policy_only_systemd_dropins(&state.drop_in_paths)?;
        }
        let can_execute =
            will_restart || matches!(desired_unit_file_state, "enabled" | "enabled-runtime");
        let Some(ref fp) = state.fragment_path else {
            if can_execute {
                anyhow::bail!("reloaded unit reported no FragmentPath before open-mode activation");
            }
            return Ok(state.clone());
        };
        let Some((path, bytes, expected_args)) = restored_files
            .iter()
            .find(|(p, _, _)| same_existing_service_file_no_follow(Path::new(fp), p))
        else {
            anyhow::bail!(
                "reloaded unit FragmentPath '{}' does not match any verified restored unit file",
                fp
            );
        };
        let Some((on_disk, _)) =
            read_regular_file_bounded_no_follow(Path::new(fp), "loaded systemd FragmentPath")?
        else {
            anyhow::bail!("loaded systemd unit file '{fp}' disappeared after reload");
        };
        if on_disk != *bytes {
            anyhow::bail!("loaded systemd unit file '{fp}' changed on disk after reload");
        }
        if can_execute {
            let Some(args) = expected_args else {
                anyhow::bail!(
                    "restored open-mode unit '{}' ExecStart/environment could not be strictly parsed to prove effective command",
                    path.display()
                );
            };
            return verify_effective_systemd_command_with_mode(
                label,
                state,
                path,
                bytes,
                args,
                true,
                if allow_legacy_unpinned_xdg {
                    ConfigEnvMatchMode::AllowLegacyUnpinned {
                        expected_dir: expected_cfg_dir,
                    }
                } else {
                    ConfigEnvMatchMode::RequirePinned {
                        expected_dir: expected_cfg_dir,
                    }
                },
                abort_on_cancel,
            );
        }
        Ok(state.clone())
    })();
    res.map_err(|e| {
        if saw_deactivating {
            wrap_shutdown_err(e)
        } else {
            e
        }
    })
}

fn systemd_tracks_unmanaged_external_unit(state: &SystemdUnitState) -> bool {
    state.load_state != "not-found"
        || state.fragment_path.is_some()
        || state.is_active_or_running()
        || state.is_enabled()
        || !state.unit_file_state.is_empty()
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SystemdProvenance {
    InactiveUnowned,
    Owned,
    Foreign(String),
}

/// Unified, non-following provenance classifier used before EVERY mutating
/// systemd operation (snapshot, install, install rollback, restore, quarantine,
/// restart, uninstall).
fn classify_systemd_provenance(
    state: &SystemdUnitState,
    allowed_paths: &[PathBuf],
) -> SystemdProvenance {
    if let Some(ref fp) = state.fragment_path {
        let fp_path = Path::new(fp);
        if allowed_paths
            .iter()
            .any(|p| same_existing_service_file_no_follow(fp_path, p))
        {
            SystemdProvenance::Owned
        } else {
            SystemdProvenance::Foreign(fp.clone())
        }
    } else if state.is_active_or_running() || state.is_enabled() {
        SystemdProvenance::Foreign("<no FragmentPath>".to_string())
    } else {
        SystemdProvenance::InactiveUnowned
    }
}

#[derive(Debug)]
struct SystemdOwnershipOrContentError(String);

impl std::fmt::Display for SystemdOwnershipOrContentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SystemdOwnershipOrContentError {}

fn is_systemd_ownership_or_content_err(err: &anyhow::Error) -> bool {
    err.chain()
        .any(|c| c.is::<SystemdOwnershipOrContentError>())
}

fn verify_owned_systemd_before_mutation(
    label: &str,
    allowed_paths: &[PathBuf],
    abort_on_cancel: bool,
    action: &str,
) -> Result<SystemdUnitState> {
    // Keep transient `systemctl show` inspection failures distinct from
    // confirmed foreign ownership loss (`SystemdOwnershipOrContentError`) so
    // callers that subsequently re-verify ownership and local file integrity
    // can still run safety verification and guarded stop (Round 29 P2-3).
    let st = systemd_unit_state(label, abort_on_cancel)
        .with_context(|| format!("failed to verify ownership of {label} before {action}"))?;
    if let SystemdProvenance::Foreign(fp) = classify_systemd_provenance(&st, allowed_paths) {
        let err = anyhow::Error::new(SystemdOwnershipOrContentError(format!(
            "refusing to run {action} on {label} because systemd --user now resolves external FragmentPath '{fp}'"
        )));
        return Err(if st.active_state == "deactivating" {
            wrap_shutdown_err(err)
        } else {
            err
        });
    }
    Ok(st)
}

/// Verify bidirectionally that the local unit files currently on disk for
/// `label` match `trusted_ids` EXACTLY: every existing local unit is a regular
/// file matching an entry in `trusted_ids`, AND every expected entry in
/// `trusted_ids` is still present on disk (P2-4).
/// Runs even when systemd reports `InactiveUnowned` so a replaced, newly
/// appearing, or disappearing local unit can never be enabled, started,
/// stopped, disabled, or deleted.
fn verify_local_systemd_ids_match(
    label: &str,
    trusted_ids: &[(PathBuf, FileIdentity)],
    action: &str,
) -> Result<()> {
    let mut live: Vec<(PathBuf, FileIdentity)> = Vec::new();
    let existing = existing_systemd_units(label).map_err(|e| {
        anyhow::Error::new(SystemdOwnershipOrContentError(format!(
            "failed to enumerate local systemd units for {label} before {action}: {e:#}"
        )))
    })?;
    for cur in existing {
        let regular = ensure_regular_or_absent(&cur, "Systemd unit file").map_err(|e| {
            anyhow::Error::new(SystemdOwnershipOrContentError(format!(
                "refusing to run {action} on {label} because local systemd unit {} failed regular-file check: {e:#}",
                cur.display()
            )))
        })?;
        if regular.is_none() {
            continue;
        }
        let Some(cur_id) = regular_file_identity(&cur) else {
            return Err(anyhow::Error::new(SystemdOwnershipOrContentError(format!(
                "refusing to run {action} on {label} because local systemd unit {} could not be verified as a regular file",
                cur.display()
            ))));
        };
        let authorized = trusted_ids
            .iter()
            .any(|(tp, tid)| same_service_path_location(tp, &cur) && *tid == cur_id);
        if !authorized {
            return Err(anyhow::Error::new(SystemdOwnershipOrContentError(format!(
                "refusing to run {action} on {label} because local systemd unit {} was replaced or is not proven owned by this transaction",
                cur.display()
            ))));
        }
        live.push((cur, cur_id));
    }
    for (tp, tid) in trusted_ids {
        let still_present = live
            .iter()
            .any(|(lp, lid)| same_service_path_location(lp, tp) && *lid == *tid);
        if !still_present {
            return Err(anyhow::Error::new(SystemdOwnershipOrContentError(format!(
                "refusing to run {action} on {label} because expected local systemd unit {} disappeared",
                tp.display()
            ))));
        }
    }
    Ok(())
}

/// Centralized authorization immediately before EVERY independent mutating
/// `systemctl` call: validates local unit file identities BEFORE AND AGAIN
/// AFTER the blocking `systemctl show` query (including confirming that any
/// reported `FragmentPath` still has the exact trusted inode), so a same-path
/// inode replacement during `systemctl show` can never pass provenance!
fn verify_owned_systemd_and_local_ids(
    label: &str,
    allowed_paths: &[PathBuf],
    trusted_ids: &[(PathBuf, FileIdentity)],
    abort_on_cancel: bool,
    action: &str,
) -> Result<SystemdUnitState> {
    verify_local_systemd_ids_match(label, trusted_ids, action)?;
    let st = verify_owned_systemd_before_mutation(label, allowed_paths, abort_on_cancel, action)?;
    let saw_deactivating = st.active_state == "deactivating";
    let post_res: Result<()> = (|| {
        verify_local_systemd_ids_match(label, trusted_ids, action)?;
        if let Some(ref fp) = st.fragment_path {
            let fp_path = Path::new(fp);
            let fp_id = regular_file_identity(fp_path);
            let matches_trusted_fp = trusted_ids
                .iter()
                .any(|(tp, tid)| same_service_path_location(tp, fp_path) && Some(*tid) == fp_id);
            if !matches_trusted_fp {
                return Err(anyhow::Error::new(SystemdOwnershipOrContentError(format!(
                    "refusing to run {action} on {label} because loaded FragmentPath '{fp}' no longer matches a trusted transaction inode"
                ))));
            }
        }
        Ok(())
    })();
    if let Err(e) = post_res {
        return Err(if saw_deactivating {
            wrap_shutdown_err(e)
        } else {
            e
        });
    }
    Ok(st)
}

/// Validate all currently existing local unit files against trusted snapshot
/// identities/bytes and the transaction's `ServiceInstallReceipt`, AND enforce
/// explicit expected presence so an externally deleted or in-place modified
/// receipt-owned or non-migrated snapshot unit aborts non-destructively instead
/// of being overwritten or recreated (P2-1, P2-3). Returns the exact sets of
/// live `(path, FileIdentity)` and `(path, Vec<u8>)` pairs authorized for
/// restoration or quarantine.
#[allow(clippy::type_complexity)]
fn build_trusted_local_systemd_ids(
    label: &str,
    snap: &ServiceSnapshot,
    created_receipt: Option<&ServiceInstallReceipt>,
) -> Result<(Vec<(PathBuf, FileIdentity)>, Vec<(PathBuf, Vec<u8>)>)> {
    let mut trusted = Vec::new();
    let mut trusted_bytes = Vec::new();
    for cur in existing_systemd_units(label)? {
        let Some((cur_bytes, _, cur_id)) =
            read_regular_file_bounded_no_follow_with_id(&cur, "Systemd unit file")?
        else {
            continue;
        };
        let receipt_for_cur = created_receipt.and_then(|r| {
            let rp = r.unit_path.as_deref()?;
            same_service_path_location(rp, &cur).then_some(r)
        });
        let authorized = if let Some(r) = receipt_for_cur {
            // When this transaction already wrote `cur`, ONLY the receipt's
            // exact `(dev, ino)` AND exact published bytes are trusted (never
            // falling back to an earlier snapshot or overwriting in-place edits).
            r.file_id == Some(cur_id) && r.file_bytes.as_deref() == Some(cur_bytes.as_slice())
        } else {
            snap.files
                .iter()
                .zip(snap.file_identities.iter())
                .any(|((sp, sb), sid)| {
                    same_service_path_location(sp, &cur) && *sid == Some(cur_id) && *sb == cur_bytes
                })
        };
        if !authorized {
            anyhow::bail!(
                "local systemd unit {} was replaced, modified in place, or is not proven owned by this setup transaction",
                cur.display()
            );
        }
        trusted.push((cur.clone(), cur_id));
        trusted_bytes.push((cur, cur_bytes));
    }

    // Explicit expected-presence check: every receipt-owned file MUST still
    // exist with its exact trusted inode and contents (refusing to recreate
    // externally deleted files during rollback).
    if let Some(r) = created_receipt {
        if let Some(rp) = r.unit_path.as_deref() {
            let (Some(rid), Some(_)) = (r.file_id, r.file_bytes.as_deref()) else {
                anyhow::bail!(
                    "transaction receipt for systemd unit {} lacks verified file identity or contents; refusing to mutate or recreate",
                    rp.display()
                );
            };
            let present = trusted
                .iter()
                .any(|(tp, tid)| same_service_path_location(tp, rp) && *tid == rid);
            if !present {
                anyhow::bail!(
                    "systemd unit {} created by this transaction disappeared externally; refusing to recreate or mutate",
                    rp.display()
                );
            }
        }
    }

    // Every originally snapshotted file MUST also still exist unless this
    // transaction either replaced it (checked via `created_receipt` above) or
    // intentionally deleted it during legacy-dir migration (`removed_legacy_path`).
    for ((sp, _), sid_opt) in snap.files.iter().zip(snap.file_identities.iter()) {
        let Some(sid) = *sid_opt else {
            continue;
        };
        let superseded_by_receipt = created_receipt
            .and_then(|r| r.unit_path.as_deref())
            .is_some_and(|rp| same_service_path_location(rp, sp));
        if superseded_by_receipt {
            continue;
        }
        let intentionally_migrated_away = created_receipt
            .and_then(|r| r.removed_legacy_path.as_deref())
            .is_some_and(|rem| same_service_path_location(rem, sp));
        if intentionally_migrated_away {
            continue;
        }
        let present = trusted
            .iter()
            .any(|(tp, tid)| same_service_path_location(tp, sp) && *tid == sid);
        if !present {
            anyhow::bail!(
                "original systemd unit {} disappeared externally; refusing to recreate or mutate",
                sp.display()
            );
        }
    }

    Ok((trusted, trusted_bytes))
}

fn upsert_trusted_systemd_id(
    trusted: &mut Vec<(PathBuf, FileIdentity)>,
    path: &Path,
    new_id: Option<FileIdentity>,
) {
    trusted.retain(|(p, _)| !same_service_path_location(p, path));
    if let Some(id) = new_id {
        trusted.push((path.to_path_buf(), id));
    }
}

fn upsert_trusted_systemd_bytes(
    trusted_bytes: &mut Vec<(PathBuf, Vec<u8>)>,
    path: &Path,
    bytes: Vec<u8>,
) {
    trusted_bytes.retain(|(p, _)| !same_service_path_location(p, path));
    trusted_bytes.push((path.to_path_buf(), bytes));
}

/// Verify consistent pre-mutation provenance: refuse if systemd tracks the
/// label externally (whether no local unit exists OR a stale local unit
/// coexists alongside an external `FragmentPath`), AND refuse if systemd
/// reports an active/running/enabled unit with no verifiable `FragmentPath`.
fn ensure_systemd_unit_provenance(
    label: &str,
    state: &SystemdUnitState,
    existing_local: &[PathBuf],
) -> Result<()> {
    if existing_local.is_empty() {
        if systemd_tracks_unmanaged_external_unit(state) {
            anyhow::bail!(
                "systemd --user already tracks {label} (LoadState={}, ActiveState={}, UnitFileState={}, FragmentPath={}) \
                 outside Cryochamber's local user unit directory; refusing to shadow or mutate a unit that cannot be captured and restored safely",
                state.load_state,
                state.active_state,
                state.unit_file_state,
                state.fragment_path.as_deref().unwrap_or("<none>")
            );
        }
        return Ok(());
    }
    match classify_systemd_provenance(state, existing_local) {
        SystemdProvenance::Owned | SystemdProvenance::InactiveUnowned => Ok(()),
        SystemdProvenance::Foreign(fp) if fp == "<no FragmentPath>" => anyhow::bail!(
            "systemd --user reports {label} as {}/{} (MainPID {}) with no FragmentPath; \
             cannot verify local unit provenance",
            state.unit_file_state,
            state.active_state,
            state.main_pid
        ),
        SystemdProvenance::Foreign(fp) => anyhow::bail!(
            "systemd --user currently resolves {label} from external FragmentPath '{}' outside Cryochamber's local unit files; \
             refusing to shadow or mutate an externally managed unit",
            fp
        ),
    }
}

/// Snapshot of existing Linux systemd user unit file(s), their original file
/// permissions, FD-verified `(dev, ino)` identities, exact enablement state
/// (`UnitFileState`), and activation state captured before a setup transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceSnapshot {
    pub files: Vec<(PathBuf, Vec<u8>)>,
    pub file_modes: Vec<u32>,
    pub file_identities: Vec<Option<FileIdentity>>,
    pub unit_file_state: String,
    pub was_active: bool,
    /// True when pre-setup liveness was `ServiceLiveness::Uncertain` (e.g.
    /// `ActiveState=inactive` with a non-empty `ControlGroup` and
    /// `TasksCurrent=[not set]`, or residual `TasksCurrent > 0` with
    /// `MainPID=0`), so rollback must NOT blindly `restart` the unit as if it
    /// had been running.
    pub was_liveness_uncertain: bool,
    /// True when the live unit had non-policy drop-ins whose directives could
    /// override `ExecStart`, `Environment`, or config paths.
    pub has_unverified_drop_ins: bool,
    /// True when a subsequent transactional installation observed an
    /// operator-initiated shutdown (`ActiveState=deactivating`), so outer
    /// restoration must preserve the shutdown (never restarting AND never
    /// issuing a blocking `systemctl stop` while shutdown is still in progress)
    /// (Round 43 P2-2, Round 44 P2-1/P3-1).
    pub preserve_shutdown: bool,
}

impl ServiceSnapshot {
    /// Extract effective `--host` / `--port` overrides from snapshotted systemd
    /// unit file(s). Returns `None` if any unit file cannot be strictly parsed,
    /// redirects `XDG_CONFIG_HOME`/`HOME`, has unverified drop-ins, or if
    /// multiple unit files disagree on bind arguments.
    pub fn effective_bind_overrides(&self) -> Option<(Option<String>, Option<u16>)> {
        if self.has_unverified_drop_ins {
            return None;
        }
        let expected_exe = std::env::current_exe().ok()?;
        let mut resolved: Option<(Option<String>, Option<u16>)> = None;
        for (_, raw) in &self.files {
            let args = extract_systemd_unit_exec_start_args(raw)?;
            let overrides = extract_daemon_bind_overrides(&args, &expected_exe)?;
            if let Some(ref prev) = resolved {
                if *prev != overrides {
                    return None;
                }
            } else {
                resolved = Some(overrides);
            }
        }
        resolved
    }

    /// Preflight whether this snapshot supports fail-closed transactional
    /// `--public` restoration without entering quarantine, distinguishing
    /// viable units (including legacy units without explicit `XDG_CONFIG_HOME`),
    /// distinct executable identities, and unverifiable custom directives such
    /// as `EnvironmentFile` or unverified drop-ins (Round 41 P2-1, Round 42 P2-1).
    pub fn restoration_viability(&self) -> ServiceRestorationViability {
        if self.files.is_empty() {
            return ServiceRestorationViability::Viable;
        }
        if self.has_unverified_drop_ins {
            return ServiceRestorationViability::Unverifiable(
                "existing systemd unit has unverified drop-in overrides".to_string(),
            );
        }
        let Ok(expected_exe) = std::env::current_exe() else {
            return ServiceRestorationViability::Unverifiable(
                "could not resolve current cryohub executable".to_string(),
            );
        };
        for (path, raw) in &self.files {
            if let Some((patched, _)) =
                patch_systemd_unit_force_public_with_args(raw, &expected_exe)
            {
                // Verify static environment/hook/sandbox parsing matches
                // authenticated restoration's `verify_loaded_systemd_service_props`
                // (without requiring explicit `XDG_CONFIG_HOME`, preserving
                // legacy units while rejecting specifiers such as `%h` that
                // strict environment verification cannot prove) (Round 43 P2-1).
                let spec = extract_systemd_unit_effective_spec(&patched);
                if spec.parse_ok
                    && !spec.has_extra_exec_hooks
                    && !spec.has_sandbox_or_cred_overrides
                    && !spec.has_env_file
                    && !spec.has_unset_env
                    && !spec.has_pass_env
                {
                    if let Err(xdg_err) =
                        validate_systemd_xdg_state_and_data_from_map(&spec.environment_map, None)
                    {
                        return ServiceRestorationViability::Unverifiable(format!(
                            "systemd unit {} has invalid XDG environment for rollback: {xdg_err:#}",
                            path.display()
                        ));
                    }
                    continue;
                }
                return ServiceRestorationViability::Unverifiable(format!(
                    "systemd unit {} contains environment directives or specifiers (such as %h) that cannot be strictly verified for safe transactional rollback",
                    path.display()
                ));
            }
            if let Some(args) = extract_systemd_unit_exec_start_args_standalone(raw) {
                if let Some(old_exe) = mismatched_daemon_executable(&args, &expected_exe) {
                    return ServiceRestorationViability::ExecutableMismatch(old_exe);
                }
            }
            return ServiceRestorationViability::Unverifiable(format!(
                "systemd unit {} contains custom directives (such as EnvironmentFile), wrapper commands, or unsupported ExecStart arguments that cannot be verified for safe transactional rollback",
                path.display()
            ));
        }
        ServiceRestorationViability::Viable
    }

    /// Suppress reactivation during outer transactional rollback after a
    /// subsequent installation observed an operator-initiated shutdown
    /// (`ActiveState=deactivating`) (Round 43 P2-2, Round 44 P3-1).
    pub fn suppress_reactivation_for_shutdown(&mut self) {
        self.was_active = false;
        self.was_liveness_uncertain = true;
        self.preserve_shutdown = true;
    }
}

pub fn snapshot(label_prefix: &str, dir: &Path) -> Result<Option<ServiceSnapshot>> {
    // Preflight that PATH and XDG variables are UTF-8 representable in a
    // generated systemd unit BEFORE setup mutates config or tokens (Round 46 P3-3).
    let _ = collect_service_path_env()?;
    let _ = collect_xdg_env()?;
    let label = service_label(label_prefix, dir);
    let existing = existing_systemd_units(&label)?;
    // Capture local unit bytes, modes, and FD-verified `(dev, ino)` identities
    // BEFORE the blocking `systemctl show` query, then revalidate afterward so
    // an in-place edit or new file arriving during `systemctl show` can never
    // be silently adopted as the trusted baseline (Round 20 P2-1).
    let mut files = Vec::with_capacity(existing.len());
    let mut file_modes = Vec::with_capacity(existing.len());
    let mut file_identities = Vec::with_capacity(existing.len());
    let mut pre_id_pairs = Vec::with_capacity(existing.len());
    for path in &existing {
        let Some((bytes, mode, file_id)) =
            read_regular_file_bounded_no_follow_with_id(path, "systemd unit")?
        else {
            anyhow::bail!(
                "Existing systemd unit {} disappeared during snapshot",
                path.display()
            );
        };
        files.push((path.clone(), bytes));
        file_modes.push(mode);
        file_identities.push(Some(file_id));
        pre_id_pairs.push((path.clone(), file_id));
    }
    let state = systemd_unit_state(&label, true)?;
    ensure_systemd_unit_provenance(&label, &state, &existing)?;
    verify_systemd_files_intact(&label, &pre_id_pairs, &files, "snapshot")?;
    // Preflight pending definition changes (`NeedDaemonReload=yes`) and
    // on-disk drop-ins during snapshot capture too so `cryohub setup` rejects
    // unsupported pending overrides BEFORE mutating voice config, cryohub.toml,
    // or owner tokens (Round 43 P2-5).
    if state.need_daemon_reload {
        anyhow::bail!(
            "systemd reports NeedDaemonReload=yes for {label} (pending unit or drop-in changes on disk awaiting reload); \
             inspect the unit/drop-ins and run `systemctl --user daemon-reload` before retrying"
        );
    }
    let unit_dir = systemd_user_unit_dir()?;
    let manager_unit_paths = query_systemd_manager_unit_paths(true)?;
    let mut preflight_dropins = state.drop_in_paths.clone();
    let on_disk_dropins =
        discover_on_disk_systemd_dropins_with_manager_paths(&label, manager_unit_paths.as_deref())?;
    for dp in on_disk_dropins {
        if !preflight_dropins.contains(&dp) {
            preflight_dropins.push(dp);
        }
    }
    if existing.is_empty() {
        if !preflight_dropins.is_empty() {
            verify_harmless_policy_only_systemd_dropins(&preflight_dropins)?;
        }
        // Reject a target unit directory excluded from the running systemd
        // user manager's authoritative `UnitPath` during setup snapshot
        // preflight BEFORE mutating config, directories, or tokens
        // (Round 51 P3-2).
        ensure_systemd_unit_dir_in_manager_unit_path_in(&unit_dir, manager_unit_paths.as_deref())?;
        // Preflight `busctl` capability (tooling presence, `--json=short`, and
        // manager `Ping`) during fresh snapshot capture too so `cryohub setup`
        // fails closed BEFORE mutating configuration or creating owner tokens
        // (Round 44 P2-3).
        preflight_systemd_busctl_capability(
            label_prefix,
            &label,
            state.load_state == "loaded",
            true,
        )?;
        verify_systemd_files_intact(&label, &pre_id_pairs, &files, "snapshot after busctl")?;
        return Ok(None);
    }
    ensure_no_linked_or_symlinked_systemd_unit(&label, &state, &existing)?;
    if state.active_state == "deactivating" {
        anyhow::bail!(
            "systemd --user reports {label} is currently deactivating (shutting down); \
             wait for shutdown to complete before mutating the service"
        );
    }
    ensure_systemd_unit_dir_in_manager_unit_path_in(&unit_dir, manager_unit_paths.as_deref())?;
    // Preflight `busctl` capability (including loaded-unit `Properties.GetAll`
    // schema) during snapshot capture for existing units too so `cryohub setup`
    // fails closed BEFORE mutating config or owner tokens (Round 44 P2-3).
    preflight_systemd_busctl_capability(label_prefix, &label, state.load_state == "loaded", true)?;
    // For legacy OR partially-pinned hub units, validate EVERY explicit AND
    // omitted manager-inherited XDG variable (`XDG_CONFIG_HOME`,
    // `XDG_STATE_HOME`, `XDG_DATA_HOME`) independently against systemd's
    // `Manager.Environment` BEFORE setup mutates config or tokens
    // (Round 67 P2-16, Round 68 P2-23).
    if label_prefix == "hub" {
        let mut cached_mgr_env: Option<std::collections::BTreeMap<String, String>> = None;
        for (_, raw) in &files {
            let spec = extract_systemd_unit_effective_spec(raw);
            if !spec.parse_ok {
                continue;
            }
            validate_systemd_xdg_env_from_map(&spec.environment_map, None)?;
            if !spec.environment_map.contains_key("XDG_CONFIG_HOME")
                || !spec.environment_map.contains_key("XDG_STATE_HOME")
                || !spec.environment_map.contains_key("XDG_DATA_HOME")
            {
                let mgr_env = match cached_mgr_env.as_ref() {
                    Some(m) => m,
                    None => {
                        cached_mgr_env = Some(query_systemd_manager_env(true)?);
                        cached_mgr_env.as_ref().unwrap()
                    }
                };
                validate_systemd_xdg_env_from_map(&spec.environment_map, Some(mgr_env))?;
            }
        }
    }
    verify_systemd_files_intact(&label, &pre_id_pairs, &files, "snapshot after busctl")?;
    let liveness = state.liveness();
    let was_active = liveness == ServiceLiveness::Active;
    let was_liveness_uncertain = liveness == ServiceLiveness::Uncertain;
    let has_unverified_drop_ins = !preflight_dropins.is_empty()
        && verify_harmless_policy_only_systemd_dropins(&preflight_dropins).is_err();
    Ok(Some(ServiceSnapshot {
        files,
        file_modes,
        file_identities,
        unit_file_state: state.unit_file_state,
        was_active,
        was_liveness_uncertain,
        has_unverified_drop_ins,
        preserve_shutdown: false,
    }))
}

#[derive(Debug)]
struct OpenConfigDriftError(String);

impl std::fmt::Display for OpenConfigDriftError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for OpenConfigDriftError {}

fn is_open_config_drift(err: &anyhow::Error) -> bool {
    err.chain().any(|c| c.is::<OpenConfigDriftError>())
}

fn verify_systemd_files_intact(
    label: &str,
    trusted_ids: &[(PathBuf, FileIdentity)],
    expected_files: &[(PathBuf, Vec<u8>)],
    action: &str,
) -> Result<()> {
    verify_local_systemd_ids_match(label, trusted_ids, action)?;
    for (path, expected_bytes) in expected_files {
        let expected_id = trusted_ids
            .iter()
            .find(|(tp, _)| same_service_path_location(tp, path))
            .map(|(_, id)| *id);
        let live_ok = read_regular_file_bounded_no_follow_with_id(path, "restored systemd unit")
            .map_err(|e| {
                anyhow::Error::new(SystemdOwnershipOrContentError(format!(
                    "systemd unit {} failed integrity read before {action}: {e:#}",
                    path.display()
                )))
            })?
            .is_some_and(|(disk_bytes, _, disk_id)| {
                disk_bytes == *expected_bytes && expected_id == Some(disk_id)
            });
        if !live_ok {
            return Err(anyhow::Error::new(SystemdOwnershipOrContentError(format!(
                "systemd unit {} changed on disk before {action}; refusing to activate or accept",
                path.display()
            ))));
        }
    }
    Ok(())
}

fn restore_systemd_enablement(
    label: &str,
    desired_state: &str,
    allowed_paths: &[PathBuf],
    trusted_ids: &[(PathBuf, FileIdentity)],
    expected_files: &[(PathBuf, Vec<u8>)],
    open_cfg_expect: Option<&OpenRestoreConfigExpectation<'_>>,
    allow_reactivation: bool,
) -> Result<bool> {
    let mut observed_deactivating = false;
    let res: Result<()> = (|| {
        match desired_state {
            "enabled" => {
                let cur = verify_owned_systemd_and_local_ids(
                    label,
                    allowed_paths,
                    trusted_ids,
                    false,
                    "enable",
                )?;
                if cur.active_state == "deactivating" {
                    observed_deactivating = true;
                }
                verify_systemd_files_intact(label, trusted_ids, expected_files, "enable")?;
                if open_cfg_expect.is_some() || !allow_reactivation {
                    if let Err(e) =
                        verify_restore_config_for_activation(open_cfg_expect, allow_reactivation)
                    {
                        return Err(anyhow::Error::new(OpenConfigDriftError(e.to_string())));
                    }
                }
                if cur.unit_file_state != "enabled" {
                    let mut cmd = std::process::Command::new("systemctl");
                    cmd.args(["--user", "enable", label]);
                    let out = run_service_cmd(&mut cmd, false, "systemctl --user enable")?;
                    if !out.status.success() {
                        anyhow::bail!("systemctl enable failed during restore of {label}");
                    }
                }
                let final_st = systemd_unit_state(label, false)?;
                if final_st.active_state == "deactivating" {
                    observed_deactivating = true;
                }
                if final_st.unit_file_state != "enabled" {
                    anyhow::bail!(
                        "systemctl enable did not restore enabled state for {label} (got '{}')",
                        final_st.unit_file_state
                    );
                }
            }
            "enabled-runtime" => {
                let cur = verify_owned_systemd_and_local_ids(
                    label,
                    allowed_paths,
                    trusted_ids,
                    false,
                    "enable --runtime",
                )?;
                if cur.active_state == "deactivating" {
                    observed_deactivating = true;
                }
                if cur.unit_file_state == "enabled" {
                    verify_systemd_files_intact(
                        label,
                        trusted_ids,
                        expected_files,
                        "disable before enable --runtime",
                    )?;
                    let mut disable_perm = std::process::Command::new("systemctl");
                    disable_perm.args(["--user", "disable", label]);
                    let out =
                        run_service_cmd(&mut disable_perm, false, "systemctl --user disable")?;
                    if !out.status.success() {
                        anyhow::bail!(
                            "systemctl disable failed while restoring enabled-runtime on {label}"
                        );
                    }
                    let mid = verify_owned_systemd_and_local_ids(
                        label,
                        allowed_paths,
                        trusted_ids,
                        false,
                        "enable --runtime",
                    )?;
                    if mid.active_state == "deactivating" {
                        observed_deactivating = true;
                    }
                }
                verify_systemd_files_intact(
                    label,
                    trusted_ids,
                    expected_files,
                    "enable --runtime",
                )?;
                if open_cfg_expect.is_some() || !allow_reactivation {
                    if let Err(e) =
                        verify_restore_config_for_activation(open_cfg_expect, allow_reactivation)
                    {
                        return Err(anyhow::Error::new(OpenConfigDriftError(e.to_string())));
                    }
                }
                if cur.unit_file_state != "enabled-runtime" {
                    let mut cmd = std::process::Command::new("systemctl");
                    cmd.args(["--user", "enable", "--runtime", label]);
                    let out =
                        run_service_cmd(&mut cmd, false, "systemctl --user enable --runtime")?;
                    if !out.status.success() {
                        anyhow::bail!(
                            "systemctl enable --runtime failed during restore of {label}"
                        );
                    }
                }
                let final_st = systemd_unit_state(label, false)?;
                if final_st.active_state == "deactivating" {
                    observed_deactivating = true;
                }
                if final_st.unit_file_state != "enabled-runtime" {
                    anyhow::bail!(
                        "systemctl enable --runtime did not restore enabled-runtime for {label} (got '{}')",
                        final_st.unit_file_state
                    );
                }
            }
            "masked" => {
                let cur = verify_owned_systemd_and_local_ids(
                    label,
                    allowed_paths,
                    trusted_ids,
                    false,
                    "mask",
                )?;
                if cur.active_state == "deactivating" {
                    observed_deactivating = true;
                }
                verify_systemd_files_intact(label, trusted_ids, expected_files, "mask")?;
                if cur.unit_file_state != "masked" {
                    let mut cmd = std::process::Command::new("systemctl");
                    cmd.args(["--user", "mask", label]);
                    let out = run_service_cmd(&mut cmd, false, "systemctl --user mask")?;
                    if !out.status.success() {
                        anyhow::bail!("systemctl mask failed during restore of {label}");
                    }
                }
                let final_st = systemd_unit_state(label, false)?;
                if final_st.active_state == "deactivating" {
                    observed_deactivating = true;
                }
                if final_st.unit_file_state != "masked" {
                    anyhow::bail!(
                        "systemctl mask did not restore masked state for {label} (got '{}')",
                        final_st.unit_file_state
                    );
                }
            }
            "masked-runtime" => {
                let cur = verify_owned_systemd_and_local_ids(
                    label,
                    allowed_paths,
                    trusted_ids,
                    false,
                    "mask --runtime",
                )?;
                if cur.active_state == "deactivating" {
                    observed_deactivating = true;
                }
                verify_systemd_files_intact(label, trusted_ids, expected_files, "mask --runtime")?;
                if cur.unit_file_state != "masked-runtime" {
                    let mut cmd = std::process::Command::new("systemctl");
                    cmd.args(["--user", "mask", "--runtime", label]);
                    let out = run_service_cmd(&mut cmd, false, "systemctl --user mask --runtime")?;
                    if !out.status.success() {
                        anyhow::bail!("systemctl mask --runtime failed during restore of {label}");
                    }
                }
                let final_st = systemd_unit_state(label, false)?;
                if final_st.active_state == "deactivating" {
                    observed_deactivating = true;
                }
                if final_st.unit_file_state != "masked-runtime" {
                    anyhow::bail!(
                        "systemctl mask --runtime did not restore masked-runtime for {label} (got '{}')",
                        final_st.unit_file_state
                    );
                }
            }
            "linked" | "linked-runtime" => {
                anyhow::bail!(
                    "Cannot automatically restore linked UnitFileState '{desired_state}' for {label}"
                );
            }
            _ => {
                let mut state = verify_owned_systemd_and_local_ids(
                    label,
                    allowed_paths,
                    trusted_ids,
                    false,
                    "restore enablement",
                )?;
                if state.active_state == "deactivating" {
                    observed_deactivating = true;
                }
                if state.unit_file_state == "enabled" {
                    verify_systemd_files_intact(label, trusted_ids, expected_files, "disable")?;
                    let mut cmd = std::process::Command::new("systemctl");
                    cmd.args(["--user", "disable", label]);
                    let out = run_service_cmd(&mut cmd, false, "systemctl --user disable")?;
                    if !out.status.success() {
                        anyhow::bail!(
                            "systemctl disable failed during restore of {label} (exit {:?})",
                            out.status.code()
                        );
                    }
                    state = verify_owned_systemd_and_local_ids(
                        label,
                        allowed_paths,
                        trusted_ids,
                        false,
                        "restore enablement after disable",
                    )?;
                    if state.active_state == "deactivating" {
                        observed_deactivating = true;
                    }
                }
                if state.unit_file_state == "enabled-runtime" {
                    verify_systemd_files_intact(
                        label,
                        trusted_ids,
                        expected_files,
                        "disable --runtime",
                    )?;
                    let mut rt_cmd = std::process::Command::new("systemctl");
                    rt_cmd.args(["--user", "disable", "--runtime", label]);
                    let out =
                        run_service_cmd(&mut rt_cmd, false, "systemctl --user disable --runtime")?;
                    if !out.status.success() {
                        anyhow::bail!(
                            "systemctl disable --runtime failed during restore of {label} (exit {:?})",
                            out.status.code()
                        );
                    }
                    state = verify_owned_systemd_and_local_ids(
                        label,
                        allowed_paths,
                        trusted_ids,
                        false,
                        "restore enablement after disable --runtime",
                    )?;
                    if state.active_state == "deactivating" {
                        observed_deactivating = true;
                    }
                }
                if state.unit_file_state == "masked" {
                    verify_systemd_files_intact(label, trusted_ids, expected_files, "unmask")?;
                    let mut unmask_cmd = std::process::Command::new("systemctl");
                    unmask_cmd.args(["--user", "unmask", label]);
                    let out = run_service_cmd(&mut unmask_cmd, false, "systemctl --user unmask")?;
                    if !out.status.success() {
                        anyhow::bail!(
                            "systemctl unmask failed during restore of {label} (exit {:?})",
                            out.status.code()
                        );
                    }
                    state = verify_owned_systemd_and_local_ids(
                        label,
                        allowed_paths,
                        trusted_ids,
                        false,
                        "restore enablement after unmask",
                    )?;
                    if state.active_state == "deactivating" {
                        observed_deactivating = true;
                    }
                }
                if state.unit_file_state == "masked-runtime" {
                    verify_systemd_files_intact(
                        label,
                        trusted_ids,
                        expected_files,
                        "unmask --runtime",
                    )?;
                    let mut unmask_rt = std::process::Command::new("systemctl");
                    unmask_rt.args(["--user", "unmask", "--runtime", label]);
                    let out = run_service_cmd(
                        &mut unmask_rt,
                        false,
                        "systemctl --user unmask --runtime",
                    )?;
                    if !out.status.success() {
                        anyhow::bail!(
                            "systemctl unmask --runtime failed during restore of {label} (exit {:?})",
                            out.status.code()
                        );
                    }
                    state = systemd_unit_state(label, false)?;
                    if state.active_state == "deactivating" {
                        observed_deactivating = true;
                    }
                }
                if state.is_enabled() {
                    anyhow::bail!(
                        "unit {label} remained enabled ('{}') after restore",
                        state.unit_file_state
                    );
                }
                if !desired_state.is_empty() && state.unit_file_state != desired_state {
                    anyhow::bail!(
                        "expected UnitFileState '{desired_state}' after restore of {label}, got '{}'",
                        state.unit_file_state
                    );
                }
            }
        }
        Ok(())
    })();
    match res {
        Ok(()) => Ok(observed_deactivating),
        Err(e) => Err(if observed_deactivating {
            wrap_shutdown_err(e)
        } else {
            e
        }),
    }
}

fn backup_orig_files_with_diagnostics(
    orig_files: &[(PathBuf, Vec<u8>)],
) -> (Vec<Option<PathBuf>>, Vec<String>, bool) {
    let mut backups: Vec<Option<PathBuf>> = Vec::with_capacity(orig_files.len());
    let mut backup_errs = Vec::new();
    let mut all_ok = true;
    for (path, raw) in orig_files {
        match write_unique_quarantine_backup_with_fallback(path, raw) {
            Ok(backup) => backups.push(Some(backup)),
            Err(e) => {
                all_ok = false;
                backups.push(None);
                backup_errs.push(format!("backup for {} failed: {e}", path.display()));
            }
        }
    }
    (backups, backup_errs, all_ok)
}

fn preserve_systemd_snapshot_on_foreign_ownership(
    label: &str,
    orig_files: &[(PathBuf, Vec<u8>)],
    foreign_fp: &str,
) -> anyhow::Error {
    let (backups, backup_errs, _) = backup_orig_files_with_diagnostics(orig_files);
    let backup_summary = honest_quarantine_backup_summary(orig_files, &backups);
    let err_suffix = if backup_errs.is_empty() {
        String::new()
    } else {
        format!("; backup errors: {}", backup_errs.join("; "))
    };
    anyhow::anyhow!(
        "Refusing to stop, disable, or overwrite systemd unit {label} during rollback because systemd --user now \
         resolves an external FragmentPath '{foreign_fp}' (or symlinked/non-regular unit file) ({backup_summary}{err_suffix}). Inspect `systemctl --user status {label}` \
         and `tailscale serve status` manually."
    )
}

fn preserve_systemd_snapshot_on_unverified_ownership(
    label: &str,
    orig_files: &[(PathBuf, Vec<u8>)],
    context_reason: &str,
    inspect_err: &anyhow::Error,
) -> anyhow::Error {
    let (backups, backup_errs, _) = backup_orig_files_with_diagnostics(orig_files);
    let backup_summary = honest_quarantine_backup_summary(orig_files, &backups);
    let err_suffix = if backup_errs.is_empty() {
        String::new()
    } else {
        format!("; backup errors: {}", backup_errs.join("; "))
    };
    anyhow::anyhow!(
        "Refused to mutate systemd unit {label} ({context_reason}) because ownership could not be verified \
         ({inspect_err:#}; {backup_summary}{err_suffix}). Inspect `systemctl --user status {label}` and `tailscale serve status` manually."
    )
}

/// Preserve any snapshot unit files that are not confirmed intact with their
/// original bytes on disk when an open-mode restoration fails (Round 27 P2-4).
fn preserve_systemd_snapshot_if_missing_on_disk(
    label: &str,
    orig_files: &[(PathBuf, Vec<u8>)],
    err: anyhow::Error,
) -> anyhow::Error {
    let missing: Vec<(PathBuf, Vec<u8>)> = orig_files
        .iter()
        .filter(|(p, orig_bytes)| {
            !matches!(
                read_regular_file_bounded_no_follow(p, "restored systemd unit"),
                Ok(Some((ref disk_bytes, _))) if disk_bytes == orig_bytes
            )
        })
        .cloned()
        .collect();
    if missing.is_empty() {
        return err;
    }
    let (backups, backup_errs, _) = backup_orig_files_with_diagnostics(&missing);
    let summary = honest_quarantine_backup_summary(&missing, &backups);
    if backup_errs.is_empty() {
        err.context(format!(
            "failed to restore systemd unit {label} ({summary})"
        ))
    } else {
        err.context(format!(
            "failed to restore systemd unit {label} ({summary}; backup errors: {})",
            backup_errs.join("; ")
        ))
    }
}

/// Guarded containment helper shared by standalone rollback and standalone
/// legacy-migration failure paths: re-verifies systemd provenance and exact
/// local file identities + bytes before EVERY mutating command (`disable --now`,
/// `disable --runtime --now`, `stop`) and positively confirms the resulting
/// stopped (and optionally disabled) state (Round 26 P2-3, Round 27 P2-1/P2-2/P2-3).
fn contain_systemd_rejected_unit(
    label: &str,
    allowed_paths: &[PathBuf],
    contain_trusted: &[(PathBuf, FileIdentity)],
    contain_expected_bytes: &[(PathBuf, Vec<u8>)],
    contain_disable: bool,
    preserving_shutdown: bool,
    errs: &mut Vec<String>,
) {
    let verify_contain_ownership = |step: &str,
                                    errs: &mut Vec<String>|
     -> Option<SystemdUnitState> {
        match systemd_unit_state(label, false) {
            Ok(st) => match classify_systemd_provenance(&st, allowed_paths) {
                SystemdProvenance::Foreign(fp) => {
                    errs.push(format!(
                            "refused to contain rejected activation of {label} ({step}) because systemd now resolves external FragmentPath '{fp}'"
                        ));
                    None
                }
                SystemdProvenance::Owned | SystemdProvenance::InactiveUnowned => {
                    if let Err(e) = verify_systemd_files_intact(
                        label,
                        contain_trusted,
                        contain_expected_bytes,
                        step,
                    ) {
                        errs.push(format!(
                            "refused to contain rejected activation of {label} ({step}): {e}"
                        ));
                        None
                    } else {
                        Some(st)
                    }
                }
            },
            Err(e) => {
                errs.push(format!(
                        "refused to contain rejected activation of {label} ({step}) because ownership inspection failed: {e}"
                    ));
                None
            }
        }
    };
    if let Some(mut st) = verify_contain_ownership("contain rejected activation", errs) {
        let mut contain_ok = true;
        let mut shutting_down = preserving_shutdown || st.active_state == "deactivating";
        let need_disable_action = if shutting_down && st.active_state == "deactivating" {
            contain_disable && !st.is_confirmed_disabled()
        } else {
            contain_disable && (!st.is_confirmed_disabled() || !st.is_confirmed_stopped())
        };
        if need_disable_action {
            let no_now =
                shutting_down && (st.active_state == "deactivating" || st.is_confirmed_stopped());
            let mut dis_cmd = std::process::Command::new("systemctl");
            let dis_desc = if no_now {
                dis_cmd.args(["--user", "disable", label]);
                "systemctl --user disable"
            } else {
                dis_cmd.args(["--user", "disable", "--now", label]);
                "systemctl --user disable --now"
            };
            let dis_lbl = if no_now { "disable" } else { "disable --now" };
            match run_service_cmd(&mut dis_cmd, false, dis_desc) {
                Ok(out) if out.status.success() => {}
                Ok(out) => errs.push(format!(
                    "containment {dis_lbl} for {label} exited {:?}",
                    out.status.code()
                )),
                Err(e) => errs.push(format!("containment {dis_lbl} for {label} failed: {e}")),
            }
            match verify_contain_ownership("contain after disable", errs) {
                Some(next_st) => {
                    if next_st.active_state == "deactivating" {
                        shutting_down = true;
                    }
                    st = next_st;
                }
                None => contain_ok = false,
            }
            if contain_ok
                && (st.unit_file_state == "enabled-runtime" || !st.is_confirmed_disabled())
            {
                let rt_no_now = shutting_down
                    && (st.active_state == "deactivating" || st.is_confirmed_stopped());
                let mut rt_cmd = std::process::Command::new("systemctl");
                let rt_desc = if rt_no_now {
                    rt_cmd.args(["--user", "disable", "--runtime", label]);
                    "systemctl --user disable --runtime"
                } else {
                    rt_cmd.args(["--user", "disable", "--runtime", "--now", label]);
                    "systemctl --user disable --runtime --now"
                };
                let rt_lbl = if rt_no_now {
                    "disable --runtime"
                } else {
                    "disable --runtime --now"
                };
                match run_service_cmd(&mut rt_cmd, false, rt_desc) {
                    Ok(out) if out.status.success() => {}
                    Ok(out) => errs.push(format!(
                        "containment {rt_lbl} for {label} exited {:?}",
                        out.status.code()
                    )),
                    Err(e) => errs.push(format!("containment {rt_lbl} for {label} failed: {e}")),
                }
                match verify_contain_ownership("contain after disable --runtime", errs) {
                    Some(next_st) => {
                        if next_st.active_state == "deactivating" {
                            shutting_down = true;
                        }
                        st = next_st;
                    }
                    None => contain_ok = false,
                }
            }
        }
        // Never issue a blocking `systemctl stop` while an operator-initiated
        // shutdown (`deactivating`) is already in progress (Round 46 P3-2).
        if contain_ok
            && !st.is_confirmed_stopped()
            && !(shutting_down && st.active_state == "deactivating")
        {
            let mut stop_cmd = std::process::Command::new("systemctl");
            stop_cmd.args(["--user", "stop", label]);
            match run_service_cmd(&mut stop_cmd, false, "systemctl --user stop") {
                Ok(out) if out.status.success() => {}
                Ok(out) => errs.push(format!(
                    "containment stop for {label} exited {:?}",
                    out.status.code()
                )),
                Err(e) => errs.push(format!("containment stop for {label} failed: {e}")),
            }
            match verify_contain_ownership("contain after stop", errs) {
                Some(next_st) => {
                    if next_st.active_state == "deactivating" {
                        shutting_down = true;
                    }
                    st = next_st;
                }
                None => contain_ok = false,
            }
        }
        if contain_ok {
            let stopped_or_deactivating =
                st.is_confirmed_stopped() || (shutting_down && st.active_state == "deactivating");
            let confirmed =
                stopped_or_deactivating && (!contain_disable || st.is_confirmed_disabled());
            if !confirmed {
                errs.push(format!(
                    "failed to confirm containment of rejected activation for {label} (state: {}/{}, MainPID {}, ControlGroup {:?}, TasksCurrent {:?})",
                    st.unit_file_state,
                    st.active_state,
                    st.main_pid,
                    st.control_group,
                    st.tasks_current
                ));
            }
        }
    }
}

fn quarantine_unprovable_systemd_unit(
    label: &str,
    orig_files: &[(PathBuf, Vec<u8>)],
    trusted_live_ids: &[(PathBuf, FileIdentity)],
    trusted_live_bytes: &[(PathBuf, Vec<u8>)],
    preserving_shutdown: bool,
    reason: &str,
) -> anyhow::Error {
    // Build allowed paths ONLY from the original snapshot and trusted live
    // transaction files (never adopting an unproven path or fresh inode).
    let mut allowed_paths: Vec<PathBuf> = orig_files.iter().map(|(p, _)| p.clone()).collect();
    for (p, _) in trusted_live_ids {
        if !allowed_paths
            .iter()
            .any(|a| same_service_path_location(a, p))
        {
            allowed_paths.push(p.clone());
        }
    }

    // Re-check BOTH manager provenance AND trusted local file identities +
    // exact bytes BEFORE issuing disable/stop so quarantine can NEVER disrupt
    // a foreign, concurrently replaced, or in-place edited unit.
    let mut shutting_down = preserving_shutdown;
    match systemd_unit_state(label, false) {
        Ok(cur_state) => {
            if cur_state.active_state == "deactivating" {
                shutting_down = true;
            }
            match classify_systemd_provenance(&cur_state, &allowed_paths) {
                SystemdProvenance::Foreign(foreign_fp) => {
                    return preserve_systemd_snapshot_on_foreign_ownership(
                        label,
                        orig_files,
                        &foreign_fp,
                    );
                }
                SystemdProvenance::Owned | SystemdProvenance::InactiveUnowned => {}
            }
        }
        Err(e) => {
            return preserve_systemd_snapshot_on_unverified_ownership(
                label,
                orig_files,
                &format!("during quarantine: {reason}"),
                &e,
            );
        }
    }
    if let Err(e) =
        verify_systemd_files_intact(label, trusted_live_ids, trusted_live_bytes, "quarantine")
    {
        return preserve_systemd_snapshot_on_unverified_ownership(
            label,
            orig_files,
            &format!("during quarantine: {reason}"),
            &e,
        );
    }

    let (backups, mut errs, all_backups_ok) = backup_orig_files_with_diagnostics(orig_files);

    // Re-authorize AFTER backup creation and immediately BEFORE `disable`
    // so any replacement, in-place edit, or takeover occurring while writing
    // backups aborts destructive quarantine without mutating the service.
    let pre_disable_lbl = if shutting_down {
        "disable"
    } else {
        "disable --now"
    };
    let pre_disable_action = format!("quarantine {pre_disable_lbl}");
    let pre_q_st = match verify_owned_systemd_and_local_ids(
        label,
        &allowed_paths,
        trusted_live_ids,
        false,
        &pre_disable_action,
    )
    .and_then(|st| {
        verify_systemd_files_intact(
            label,
            trusted_live_ids,
            trusted_live_bytes,
            &pre_disable_action,
        )?;
        Ok(st)
    }) {
        Ok(st) => st,
        Err(e) => {
            let backup_summary = honest_quarantine_backup_summary(orig_files, &backups);
            let err_suffix = if errs.is_empty() {
                String::new()
            } else {
                format!("; backup errors: {}", errs.join("; "))
            };
            return anyhow::anyhow!(
                "Refused to mutate systemd unit {label} (during quarantine: {reason}) because ownership changed before {pre_disable_lbl} ({e}; {backup_summary}{err_suffix}). \
                 Inspect `systemctl --user status {label}` and `tailscale serve status` manually."
            );
        }
    };
    if pre_q_st.active_state == "deactivating" {
        shutting_down = true;
    }

    // Attempt initial disable (WITHOUT `--now` when an operator-initiated
    // shutdown is already in progress, Round 47 P3-4), then RE-VERIFY BOTH
    // systemd provenance AND trusted local file identities BEFORE every
    // subsequent mutating command (`disable --runtime`, `stop`, file removal)
    // and STOP immediately if ownership changes or cannot be verified!
    let initial_no_now = shutting_down
        && (pre_q_st.active_state == "deactivating" || pre_q_st.is_confirmed_stopped());
    let initial_disable_lbl = if initial_no_now {
        "disable"
    } else {
        "disable --now"
    };
    let mut disable_exit_code: Option<i32> = None;
    let run_initial_disable = !initial_no_now || !pre_q_st.is_confirmed_disabled();
    if run_initial_disable {
        let mut disable_cmd = std::process::Command::new("systemctl");
        let disable_desc = if initial_no_now {
            disable_cmd.args(["--user", "disable", label]);
            "systemctl --user disable"
        } else {
            disable_cmd.args(["--user", "disable", "--now", label]);
            "systemctl --user disable --now"
        };
        match run_service_cmd(&mut disable_cmd, false, disable_desc) {
            Ok(out) => {
                disable_exit_code = out.status.code();
                if !out.status.success() {
                    errs.push(format!(
                        "systemctl {initial_disable_lbl} exited {:?}",
                        out.status.code()
                    ));
                }
            }
            Err(e) => errs.push(format!("systemctl {initial_disable_lbl} failed: {e}")),
        }
    }

    let mut ownership_lost = false;
    let mut need_runtime_disable = false;
    let mut need_explicit_stop = false;
    let mut latest_st = pre_q_st;
    match systemd_unit_state(label, false) {
        Ok(st) => {
            if st.active_state == "deactivating" {
                shutting_down = true;
            }
            match classify_systemd_provenance(&st, &allowed_paths) {
                SystemdProvenance::Foreign(fp) => {
                    ownership_lost = true;
                    errs.push(format!(
                        "stopped quarantine mutations after {initial_disable_lbl} because systemd --user now resolves external FragmentPath '{fp}'"
                    ));
                }
                SystemdProvenance::Owned | SystemdProvenance::InactiveUnowned => {
                    if let Err(e) = verify_systemd_files_intact(
                        label,
                        trusted_live_ids,
                        trusted_live_bytes,
                        "quarantine continue",
                    ) {
                        ownership_lost = true;
                        errs.push(format!(
                            "stopped quarantine mutations after {initial_disable_lbl} because local unit identity or contents changed: {e}"
                        ));
                    } else {
                        need_runtime_disable =
                            st.unit_file_state == "enabled-runtime" || !st.is_confirmed_disabled();
                        need_explicit_stop = !st.is_confirmed_stopped()
                            && !(shutting_down && st.active_state == "deactivating");
                        latest_st = st;
                    }
                }
            }
        }
        Err(e) => {
            ownership_lost = true;
            errs.push(format!(
                "stopped quarantine mutations after {initial_disable_lbl} because ownership inspection failed: {e}"
            ));
        }
    }

    if !ownership_lost && need_runtime_disable {
        let rt_no_now = shutting_down
            && (latest_st.active_state == "deactivating" || latest_st.is_confirmed_stopped());
        let mut rt_cmd = std::process::Command::new("systemctl");
        let (rt_desc, rt_lbl) = if rt_no_now {
            rt_cmd.args(["--user", "disable", "--runtime", label]);
            ("systemctl --user disable --runtime", "disable --runtime")
        } else {
            rt_cmd.args(["--user", "disable", "--runtime", "--now", label]);
            (
                "systemctl --user disable --runtime --now",
                "disable --runtime --now",
            )
        };
        match run_service_cmd(&mut rt_cmd, false, rt_desc) {
            Ok(out) if out.status.success() => {}
            Ok(out) => errs.push(format!("systemctl {rt_lbl} exited {:?}", out.status.code())),
            Err(e) => errs.push(format!("systemctl {rt_lbl} failed: {e}")),
        }
        if need_explicit_stop {
            match systemd_unit_state(label, false) {
                Ok(st) => {
                    if st.active_state == "deactivating" {
                        shutting_down = true;
                    }
                    match classify_systemd_provenance(&st, &allowed_paths) {
                        SystemdProvenance::Foreign(fp) => {
                            ownership_lost = true;
                            errs.push(format!(
                                "stopped quarantine mutations before explicit stop because systemd --user now resolves external FragmentPath '{fp}'"
                            ));
                        }
                        SystemdProvenance::Owned | SystemdProvenance::InactiveUnowned => {
                            if let Err(e) = verify_systemd_files_intact(
                                label,
                                trusted_live_ids,
                                trusted_live_bytes,
                                "quarantine stop",
                            ) {
                                ownership_lost = true;
                                errs.push(format!(
                                    "stopped quarantine mutations before explicit stop because local unit identity or contents changed: {e}"
                                ));
                            } else {
                                need_explicit_stop = !st.is_confirmed_stopped()
                                    && !(shutting_down && st.active_state == "deactivating");
                            }
                        }
                    }
                }
                Err(e) => {
                    ownership_lost = true;
                    errs.push(format!(
                        "stopped quarantine mutations before explicit stop because ownership inspection failed: {e}"
                    ));
                }
            }
        }
    }
    if !ownership_lost && need_explicit_stop {
        let mut stop_cmd = std::process::Command::new("systemctl");
        stop_cmd.args(["--user", "stop", label]);
        match run_service_cmd(&mut stop_cmd, false, "systemctl --user stop") {
            Ok(out) if out.status.success() => {}
            Ok(out) => errs.push(format!("systemctl stop exited {:?}", out.status.code())),
            Err(e) => errs.push(format!("systemctl stop failed: {e}")),
        }
    }

    let contained_ok = if ownership_lost {
        false
    } else {
        match systemd_unit_state(label, false) {
            Ok(st) => {
                if st.active_state == "deactivating" {
                    shutting_down = true;
                }
                match classify_systemd_provenance(&st, &allowed_paths) {
                    SystemdProvenance::Foreign(fp) => {
                        errs.push(format!(
                            "refused to remove unit files after quarantine because systemd --user now resolves external FragmentPath '{fp}'"
                        ));
                        false
                    }
                    SystemdProvenance::Owned | SystemdProvenance::InactiveUnowned => {
                        if let Err(e) = verify_systemd_files_intact(
                            label,
                            trusted_live_ids,
                            trusted_live_bytes,
                            "quarantine file removal",
                        ) {
                            errs.push(format!(
                                "refused to remove unit files after quarantine because local unit identity or contents changed: {e}"
                            ));
                            false
                        } else if st.is_confirmed_stopped() && st.is_confirmed_disabled() {
                            true
                        } else if shutting_down
                            && st.active_state == "deactivating"
                            && st.is_confirmed_disabled()
                        {
                            // Keep backups and defer active unit file removal until
                            // shutdown completes to confirmed inactivity (Round 47 P3-4).
                            errs.push(format!(
                                "deferred unit file removal while {label} finishes shutting down (state: {}/{}, MainPID: {}); disabled without blocking stop and retained backups",
                                st.unit_file_state, st.active_state, st.main_pid
                            ));
                            false
                        } else {
                            errs.push(format!(
                                "failed to confirm stop/disable (disable exit {:?}, state: {}/{}, MainPID: {}, ControlGroup: {:?}, TasksCurrent: {:?})",
                                disable_exit_code,
                                st.unit_file_state,
                                st.active_state,
                                st.main_pid,
                                st.control_group,
                                st.tasks_current
                            ));
                            false
                        }
                    }
                }
            }
            Err(e) => {
                errs.push(format!("failed to verify stop/disable: {e}"));
                false
            }
        }
    };

    // Remove active `.service` unit files ONLY after BOTH backups and
    // confirmed stop/disable succeed, and ONLY for trusted transaction/snapshot
    // `(path, FileIdentity, bytes)` entries. Stop immediately without issuing
    // `daemon-reload` if any ownership-checked removal detects replacement or
    // in-place edits.
    if all_backups_ok && contained_ok {
        let mut all_removals_ok = true;
        let mut any_removed_needs_reload = false;
        let mut ownership_mismatch = false;
        for (p, expected_id) in trusted_live_ids {
            let Some((_, expected_bytes)) = trusted_live_bytes
                .iter()
                .find(|(bp, _)| same_service_path_location(bp, p))
            else {
                errs.push(format!(
                    "refused to remove active unit {} without verified expected contents",
                    p.display()
                ));
                all_removals_ok = false;
                ownership_mismatch = true;
                break;
            };
            match remove_regular_file_if_owned(p, "Systemd unit file", *expected_id, expected_bytes)
            {
                Ok(removed) => {
                    if removed {
                        any_removed_needs_reload = true;
                    }
                }
                Err(e) if is_post_removal_finalization_error(&e) => {
                    any_removed_needs_reload = true;
                    all_removals_ok = false;
                    errs.push(format!("failed to finalize active unit removal: {e}"));
                }
                Err(e) => {
                    errs.push(format!("failed to remove active unit: {e}"));
                    all_removals_ok = false;
                    ownership_mismatch = true;
                    break;
                }
            }
        }
        if !ownership_mismatch && (all_removals_ok || any_removed_needs_reload) {
            let mut reload_cmd = std::process::Command::new("systemctl");
            reload_cmd.args(["--user", "daemon-reload"]);
            match run_service_cmd(&mut reload_cmd, false, "systemctl --user daemon-reload") {
                Ok(out) if out.status.success() => {}
                Ok(out) => errs.push(format!(
                    "daemon-reload after quarantine exited {:?}",
                    out.status.code()
                )),
                Err(e) => errs.push(format!("daemon-reload after quarantine failed: {e}")),
            }
        }
    }

    let backup_summary = honest_quarantine_backup_summary(orig_files, &backups);
    if !errs.is_empty() {
        return anyhow::anyhow!(
            "Could not prove --public on {label} ({reason}; {backup_summary}; containment issues: {}). \
             Inspect `tailscale serve status` and remove forwarding routes immediately.",
            errs.join("; ")
        );
    }

    anyhow::anyhow!(
        "Quarantined original systemd unit for {label} ({backup_summary}) and disabled/stopped it because bearer \
         authentication (--public) could not be proven while remote Serve may remain active ({reason}). \
         Inspect `tailscale serve status` and remove forwarding routes before restoring the unit or running `cryohub start --public`."
    )
}

pub fn restore_snapshot(
    label_prefix: &str,
    dir: &Path,
    snap: Option<&ServiceSnapshot>,
    force_public: bool,
) -> Result<ServiceRestoreOutcome> {
    restore_snapshot_with_receipt(label_prefix, dir, snap, None, force_public, None)
}

pub fn restore_snapshot_with_receipt(
    label_prefix: &str,
    dir: &Path,
    snap: Option<&ServiceSnapshot>,
    created_receipt: Option<&ServiceInstallReceipt>,
    force_public: bool,
    expected_open_config: Option<&OpenRestoreConfigExpectation<'_>>,
) -> Result<ServiceRestoreOutcome> {
    restore_snapshot_inner(
        label_prefix,
        dir,
        snap,
        created_receipt,
        force_public,
        expected_open_config,
        false,
        true,
    )
}

/// Restore a service snapshot for standalone `cryohub start` rollback:
/// enforces config verification / reactivation gating while permitting genuine
/// legacy `main`-format systemd units that omit `XDG_CONFIG_HOME` (Round 52 P2-1/P2-2).
pub fn restore_snapshot_for_standalone_start(
    label_prefix: &str,
    dir: &Path,
    snap: Option<&ServiceSnapshot>,
    created_receipt: Option<&ServiceInstallReceipt>,
    expected_config: Option<&OpenRestoreConfigExpectation<'_>>,
    allow_reactivation: bool,
) -> Result<ServiceRestoreOutcome> {
    restore_snapshot_inner(
        label_prefix,
        dir,
        snap,
        created_receipt,
        false,
        expected_config,
        true,
        allow_reactivation,
    )
}

#[allow(clippy::too_many_arguments)]
fn restore_snapshot_inner(
    label_prefix: &str,
    dir: &Path,
    snap: Option<&ServiceSnapshot>,
    created_receipt: Option<&ServiceInstallReceipt>,
    force_public: bool,
    expected_open_config: Option<&OpenRestoreConfigExpectation<'_>>,
    allow_legacy_unpinned_xdg: bool,
    allow_reactivation: bool,
) -> Result<ServiceRestoreOutcome> {
    let label = service_label(label_prefix, dir);
    let Some(snap) = snap else {
        // Rollback cleanup with no previous snapshot REQUIRES transaction
        // ownership evidence (`created_receipt`) whenever a local unit exists.
        let _ = uninstall_inner(label_prefix, dir, false, created_receipt, true, None)?;
        // Positively verify systemd no longer has the service running or
        // enabled even if local files were already absent (`uninstall_inner` returned `Ok(false)`).
        let final_state = systemd_unit_state(&label, false)
            .context("Failed to verify systemd user service state after rollback removal")?;
        if !final_state.is_confirmed_stopped() || !final_state.is_confirmed_disabled() {
            anyhow::bail!(
                "systemd --user still reports {label} as {}/{} (MainPID {}, ControlGroup {:?}, TasksCurrent {:?}) after rollback removal; \
                 cannot confirm no managed service is running",
                final_state.unit_file_state,
                final_state.active_state,
                final_state.main_pid,
                final_state.control_group,
                final_state.tasks_current
            );
        }
        return Ok(ServiceRestoreOutcome::Removed);
    };

    // Allowed paths come ONLY from the captured snapshot and this transaction's
    // verified receipt (never blindly adding an unproven primary unit slot).
    let mut allowed_paths: Vec<PathBuf> = snap.files.iter().map(|(p, _)| p.clone()).collect();
    if let Some(rp) = created_receipt.and_then(|r| r.unit_path.as_deref()) {
        if !allowed_paths
            .iter()
            .any(|a| same_service_path_location(a, rp))
        {
            allowed_paths.push(rp.to_path_buf());
        }
    }

    // 1. Check systemd provenance BEFORE touching files or quarantining.
    let pre_state = match systemd_unit_state(&label, false) {
        Ok(st) => st,
        Err(e) => {
            return Err(preserve_systemd_snapshot_on_unverified_ownership(
                &label,
                &snap.files,
                "during pre-restore ownership check",
                &e,
            ));
        }
    };
    if let SystemdProvenance::Foreign(foreign_fp) =
        classify_systemd_provenance(&pre_state, &allowed_paths)
    {
        return Err(preserve_systemd_snapshot_on_foreign_ownership(
            &label,
            &snap.files,
            &foreign_fp,
        ));
    }

    // 2. Verify EVERY existing local unit file against trusted snapshot +
    //    transaction-receipt identities and exact contents. An ownership or
    //    in-place content mismatch MUST terminate destructive recovery
    //    immediately (preserving backup) and NEVER enter quarantine!
    let (mut trusted_live_ids, mut trusted_live_bytes) =
        match build_trusted_local_systemd_ids(&label, snap, created_receipt) {
            Ok(pair) => pair,
            Err(e) => {
                return Err(preserve_systemd_snapshot_on_unverified_ownership(
                    &label,
                    &snap.files,
                    "during pre-restore local file ownership check",
                    &e,
                ));
            }
        };

    let expected_cfg_dir = expected_open_config.and_then(|e| e.path.parent());
    let mut preserving_shutdown =
        snap.preserve_shutdown || pre_state.active_state == "deactivating";
    let mut restored_files: Vec<RestoredUnitFile> = Vec::with_capacity(snap.files.len());
    if force_public {
        let expected_exe = match std::env::current_exe() {
            Ok(exe) => exe,
            Err(e) => {
                return Err(quarantine_unprovable_systemd_unit(
                    &label,
                    &snap.files,
                    &trusted_live_ids,
                    &trusted_live_bytes,
                    preserving_shutdown,
                    &format!("could not resolve current cryohub executable: {e}"),
                ));
            }
        };
        for (idx, (path, raw_bytes)) in snap.files.iter().enumerate() {
            let mode = snap.file_modes.get(idx).copied();
            match patch_systemd_unit_force_public_with_args(raw_bytes, &expected_exe) {
                Some((patched, expected_args)) => {
                    restored_files.push((path.clone(), patched, Some(expected_args), mode));
                }
                None => {
                    return Err(quarantine_unprovable_systemd_unit(
                        &label,
                        &snap.files,
                        &trusted_live_ids,
                        &trusted_live_bytes,
                        preserving_shutdown,
                        "unit executable or ExecStart arguments could not be proven",
                    ));
                }
            }
        }
    } else {
        for (idx, (path, raw_bytes)) in snap.files.iter().enumerate() {
            let mode = snap.file_modes.get(idx).copied();
            let env_mode = if allow_legacy_unpinned_xdg {
                ConfigEnvMatchMode::AllowLegacyUnpinned {
                    expected_dir: expected_cfg_dir,
                }
            } else {
                ConfigEnvMatchMode::RequirePinned {
                    expected_dir: expected_cfg_dir,
                }
            };
            let parsed_args = extract_systemd_unit_exec_start_args_inner(raw_bytes, env_mode);
            restored_files.push((path.clone(), raw_bytes.clone(), parsed_args, mode));
        }
    }

    enum WriteStepErr {
        Ownership(anyhow::Error),
        Io(anyhow::Error),
    }

    let mut post_mutation_finalization_errs: Vec<anyhow::Error> = Vec::new();
    let write_step = (|| -> std::result::Result<(), WriteStepErr> {
        verify_systemd_files_intact(
            &label,
            &trusted_live_ids,
            &trusted_live_bytes,
            "pre-write unit cleanup",
        )
        .map_err(WriteStepErr::Ownership)?;

        let existing_now = existing_systemd_units(&label).map_err(WriteStepErr::Io)?;
        for cur in existing_now {
            ensure_regular_or_absent(&cur, "Systemd unit file").map_err(WriteStepErr::Ownership)?;
            if !snap
                .files
                .iter()
                .any(|(p, _)| same_service_path_location(p, &cur))
            {
                let Some(expected_id) = trusted_live_ids
                    .iter()
                    .find(|(tp, _)| same_service_path_location(tp, &cur))
                    .map(|(_, id)| *id)
                else {
                    return Err(WriteStepErr::Ownership(anyhow::anyhow!(
                        "Refusing to remove unexpected systemd unit file {} not proven created by this transaction",
                        cur.display()
                    )));
                };
                let Some(expected_bytes) = trusted_live_bytes
                    .iter()
                    .find(|(tp, _)| same_service_path_location(tp, &cur))
                    .map(|(_, b)| b.as_slice())
                else {
                    return Err(WriteStepErr::Ownership(anyhow::anyhow!(
                        "Refusing to remove systemd unit file {} without verified expected contents",
                        cur.display()
                    )));
                };
                match remove_regular_file_if_owned(
                    &cur,
                    "newly added systemd unit",
                    expected_id,
                    expected_bytes,
                ) {
                    Ok(_) => {
                        trusted_live_ids.retain(|(tp, _)| !same_service_path_location(tp, &cur));
                        trusted_live_bytes.retain(|(tp, _)| !same_service_path_location(tp, &cur));
                    }
                    Err(e) if is_post_removal_finalization_error(&e) => {
                        // Target unit was removed cleanly before post-removal
                        // cleanup/sync failed: update trusted tracking, record
                        // the finalization error, and continue guarded restore
                        // (daemon-reload, enablement, stop/restart) before
                        // returning the accumulated error (Round 38 P2-1).
                        trusted_live_ids.retain(|(tp, _)| !same_service_path_location(tp, &cur));
                        trusted_live_bytes.retain(|(tp, _)| !same_service_path_location(tp, &cur));
                        post_mutation_finalization_errs.push(e);
                    }
                    Err(e) => return Err(WriteStepErr::Ownership(e)),
                }
            }
        }

        for (path, bytes, _, mode) in &restored_files {
            verify_systemd_files_intact(
                &label,
                &trusted_live_ids,
                &trusted_live_bytes,
                "restore unit file",
            )
            .map_err(WriteStepErr::Ownership)?;
            let expected_dest = match trusted_live_ids
                .iter()
                .find(|(tp, _)| same_service_path_location(tp, path))
                .map(|(_, id)| *id)
            {
                Some(id) => {
                    let Some(live_bytes) = trusted_live_bytes
                        .iter()
                        .find(|(tp, _)| same_service_path_location(tp, path))
                        .map(|(_, b)| b.as_slice())
                    else {
                        return Err(WriteStepErr::Ownership(anyhow::anyhow!(
                            "Refusing to overwrite systemd unit file {} without verified expected contents",
                            path.display()
                        )));
                    };
                    ExpectedDestIdentity::MustMatch(id, live_bytes)
                }
                None => ExpectedDestIdentity::MustBeAbsent,
            };
            let new_id = match write_file_atomic_checked_no_follow_with_mode(
                path,
                bytes,
                *mode,
                expected_dest,
            ) {
                Ok(id) => id,
                Err(e) => {
                    if let Some(pm) = partial_publish_mismatch(&e) {
                        let published_cleanly = pm.published_cleanly_before_finalization_failure;
                        let staged_id_opt = pm.staged_still_at_dest;
                        let leftover_staging = pm.leftover_staging_path.clone();
                        if let Some(staged_id) = staged_id_opt {
                            upsert_trusted_systemd_id(&mut trusted_live_ids, path, Some(staged_id));
                            upsert_trusted_systemd_bytes(
                                &mut trusted_live_bytes,
                                path,
                                bytes.clone(),
                            );
                        }
                        if published_cleanly && staged_id_opt.is_some() {
                            // Restored unit published cleanly before
                            // post-publication cleanup/sync failed: clean up
                            // any leftover staging link, preserve the error,
                            // and continue guarded daemon-reload, enablement,
                            // and stop/restart verification (Round 38 P2-1).
                            post_mutation_finalization_errs.push(e);
                            if let (Some(ref staging_path), Some(staged_id)) =
                                (&leftover_staging, staged_id_opt)
                            {
                                if let Err(se) = remove_regular_file_if_owned(
                                    staging_path,
                                    "systemd unit staging file",
                                    staged_id,
                                    bytes,
                                ) {
                                    post_mutation_finalization_errs.push(se.context(format!(
                                        "also failed to remove systemd unit staging file {}",
                                        staging_path.display()
                                    )));
                                }
                            }
                            staged_id_opt
                        } else {
                            return Err(WriteStepErr::Ownership(e));
                        }
                    } else if is_dest_identity_mismatch(&e) {
                        return Err(WriteStepErr::Ownership(e));
                    } else {
                        return Err(WriteStepErr::Io(e.context(format!(
                            "Failed to restore systemd unit {}",
                            path.display()
                        ))));
                    }
                }
            };
            upsert_trusted_systemd_id(&mut trusted_live_ids, path, new_id);
            upsert_trusted_systemd_bytes(&mut trusted_live_bytes, path, bytes.clone());
        }
        Ok(())
    })();
    // Run the remaining post-write restoration inside a single completion scope
    // so every early return preserves any accumulated post-mutation finalization
    // errors and staging-cleanup diagnostics (Round 39 P3-1).
    let restore_res: Result<ServiceRestoreOutcome> = (|| {
        if let Err(err) = write_step {
            match err {
                WriteStepErr::Ownership(e) => {
                    return Err(preserve_systemd_snapshot_on_unverified_ownership(
                        &label,
                        &snap.files,
                        "during unit file restoration",
                        &e,
                    ));
                }
                WriteStepErr::Io(e) => {
                    if force_public {
                        return Err(quarantine_unprovable_systemd_unit(
                            &label,
                            &snap.files,
                            &trusted_live_ids,
                            &trusted_live_bytes,
                            preserving_shutdown,
                            &e.to_string(),
                        ));
                    }
                    return Err(preserve_systemd_snapshot_if_missing_on_disk(
                        &label,
                        &snap.files,
                        e,
                    ));
                }
            }
        }

        let mut reload_cmd = std::process::Command::new("systemctl");
        reload_cmd.args(["--user", "daemon-reload"]);
        let reload_res = run_service_cmd(&mut reload_cmd, false, "systemctl --user daemon-reload");
        match reload_res {
            Ok(out) if out.status.success() => {}
            Ok(out) => {
                let reason = format!(
                    "systemctl daemon-reload exited {:?} during restore",
                    out.status.code()
                );
                if force_public {
                    return Err(quarantine_unprovable_systemd_unit(
                        &label,
                        &snap.files,
                        &trusted_live_ids,
                        &trusted_live_bytes,
                        preserving_shutdown,
                        &reason,
                    ));
                }
                return Err(preserve_systemd_snapshot_if_missing_on_disk(
                    &label,
                    &snap.files,
                    anyhow::anyhow!("{reason} of {label}"),
                ));
            }
            Err(e) => {
                let reason = format!("systemctl daemon-reload failed during restore: {e}");
                if force_public {
                    return Err(quarantine_unprovable_systemd_unit(
                        &label,
                        &snap.files,
                        &trusted_live_ids,
                        &trusted_live_bytes,
                        preserving_shutdown,
                        &reason,
                    ));
                }
                return Err(preserve_systemd_snapshot_if_missing_on_disk(
                    &label,
                    &snap.files,
                    anyhow::anyhow!("{reason} of {label}"),
                ));
            }
        }

        let post_reload_state = match systemd_unit_state(&label, false) {
            Ok(st) => st,
            Err(e) => {
                return Err(preserve_systemd_snapshot_on_unverified_ownership(
                    &label,
                    &snap.files,
                    "after daemon-reload",
                    &e,
                ));
            }
        };
        if let SystemdProvenance::Foreign(foreign_fp) =
            classify_systemd_provenance(&post_reload_state, &allowed_paths)
        {
            return Err(preserve_systemd_snapshot_on_foreign_ownership(
                &label,
                &snap.files,
                &foreign_fp,
            ));
        }
        if let Err(e) =
            verify_local_systemd_ids_match(&label, &trusted_live_ids, "post-reload check")
        {
            return Err(preserve_systemd_snapshot_on_unverified_ownership(
                &label,
                &snap.files,
                "after daemon-reload",
                &e,
            ));
        }

        if post_reload_state.active_state == "deactivating" {
            preserving_shutdown = true;
        }
        let mut will_restart =
            snap.was_active && !snap.was_liveness_uncertain && !preserving_shutdown;
        let verify_list: Vec<(PathBuf, Vec<u8>, Option<Vec<String>>)> = restored_files
            .iter()
            .map(|(p, b, a, _)| (p.clone(), b.clone(), a.clone()))
            .collect();
        let post_reload_verified = if force_public {
            match verify_effective_systemd_public_auth(
                &label,
                &post_reload_state,
                &verify_list,
                false,
            ) {
                Ok(st) => st,
                Err(e) => {
                    if is_shutdown_in_progress_error(&e) {
                        preserving_shutdown = true;
                    }
                    return Err(quarantine_unprovable_systemd_unit(
                        &label,
                        &snap.files,
                        &trusted_live_ids,
                        &trusted_live_bytes,
                        preserving_shutdown,
                        &e.to_string(),
                    ));
                }
            }
        } else {
            match verify_effective_systemd_open_restore(
                &label,
                &post_reload_state,
                &verify_list,
                snap.has_unverified_drop_ins,
                &snap.unit_file_state,
                will_restart,
                allow_legacy_unpinned_xdg,
                expected_cfg_dir,
                false,
            ) {
                Ok(st) => st,
                Err(e) => {
                    if is_shutdown_in_progress_error(&e) {
                        preserving_shutdown = true;
                    }
                    return Err(quarantine_unprovable_systemd_unit(
                        &label,
                        &snap.files,
                        &trusted_live_ids,
                        &trusted_live_bytes,
                        preserving_shutdown,
                        &format!(
                            "effective service definition could not be proven during open-mode restore: {e}"
                        ),
                    ));
                }
            }
        };
        if post_reload_verified.active_state == "deactivating" {
            preserving_shutdown = true;
            will_restart = false;
        }

        let expected_file_bytes: Vec<(PathBuf, Vec<u8>)> = restored_files
            .iter()
            .map(|(p, b, _, _)| (p.clone(), b.clone()))
            .collect();
        // Re-verify exact on-disk unit bytes and local identities AFTER the
        // post-reload blocking `busctl` proof before mutating enablement (P1-2).
        if let Err(e) = verify_systemd_files_intact(
            &label,
            &trusted_live_ids,
            &expected_file_bytes,
            "pre-enablement post-busctl",
        ) {
            return Err(preserve_systemd_snapshot_on_unverified_ownership(
                &label,
                &snap.files,
                "after post-reload command proof before enablement",
                &e,
            ));
        }

        let open_enable_cfg = (!force_public).then_some(expected_open_config).flatten();
        let enable_allow_reactivation = force_public || allow_reactivation;
        let mut enablement_err: Option<anyhow::Error> = None;
        match restore_systemd_enablement(
            &label,
            &snap.unit_file_state,
            &allowed_paths,
            &trusted_live_ids,
            &expected_file_bytes,
            open_enable_cfg,
            enable_allow_reactivation,
        ) {
            Ok(en_deact) => {
                if en_deact {
                    preserving_shutdown = true;
                    will_restart = false;
                }
            }
            Err(err) => {
                if is_shutdown_in_progress_error(&err) {
                    preserving_shutdown = true;
                    will_restart = false;
                }
                if is_open_config_drift(&err) {
                    return Err(quarantine_unprovable_systemd_unit(
                        &label,
                        &snap.files,
                        &trusted_live_ids,
                        &trusted_live_bytes,
                        preserving_shutdown,
                        &err.to_string(),
                    ));
                }
                let mut skip_stop_after_enable_err = false;
                // Funnel ownership, foreign-FragmentPath, and concurrent-tamper
                // failures during enablement restoration through snapshot preservation
                // so recovery backups are never lost (Round 26 P2-5).
                match systemd_unit_state(&label, false) {
                    Ok(st) => {
                        if st.active_state == "deactivating" {
                            preserving_shutdown = true;
                            will_restart = false;
                            skip_stop_after_enable_err = true;
                        } else if preserving_shutdown && st.is_confirmed_stopped() {
                            skip_stop_after_enable_err = true;
                        }
                        if let SystemdProvenance::Foreign(foreign_fp) =
                            classify_systemd_provenance(&st, &allowed_paths)
                        {
                            return Err(preserve_systemd_snapshot_on_foreign_ownership(
                                &label,
                                &snap.files,
                                &foreign_fp,
                            )
                            .context(format!("during enablement restoration ({err:#})")));
                        }
                        if let Err(fe) = verify_systemd_files_intact(
                            &label,
                            &trusted_live_ids,
                            &expected_file_bytes,
                            "enablement restoration failure",
                        ) {
                            return Err(preserve_systemd_snapshot_on_unverified_ownership(
                                &label,
                                &snap.files,
                                &format!("during enablement restoration ({err:#})"),
                                &fe,
                            ));
                        }
                        if is_systemd_ownership_or_content_err(&err) {
                            return Err(preserve_systemd_snapshot_on_unverified_ownership(
                                &label,
                                &snap.files,
                                "during enablement restoration",
                                &err,
                            ));
                        }
                        // Apply full effective-command, drop-in, and open-mode config
                        // safety verification whenever a failed enablement restoration
                        // leaves an owned unit active/uncertain or enabled (Round 27 P1-1).
                        if matches!(
                            classify_systemd_provenance(&st, &allowed_paths),
                            SystemdProvenance::Owned
                        ) && (!st.is_confirmed_stopped() || st.is_enabled())
                        {
                            let verified_st = if force_public {
                                match verify_effective_systemd_public_auth(
                                    &label,
                                    &st,
                                    &verify_list,
                                    false,
                                ) {
                                    Ok(vst) => vst,
                                    Err(ve) => {
                                        if is_shutdown_in_progress_error(&ve) {
                                            preserving_shutdown = true;
                                        }
                                        return Err(quarantine_unprovable_systemd_unit(
                                            &label,
                                            &snap.files,
                                            &trusted_live_ids,
                                            &trusted_live_bytes,
                                            preserving_shutdown,
                                            &format!("{ve} (during enablement failure: {err:#})"),
                                        ));
                                    }
                                }
                            } else {
                                let vst = match verify_effective_systemd_open_restore(
                                    &label,
                                    &st,
                                    &verify_list,
                                    snap.has_unverified_drop_ins,
                                    &st.unit_file_state,
                                    !st.is_confirmed_stopped(),
                                    allow_legacy_unpinned_xdg,
                                    expected_cfg_dir,
                                    false,
                                ) {
                                    Ok(vst) => vst,
                                    Err(ve) => {
                                        if is_shutdown_in_progress_error(&ve) {
                                            preserving_shutdown = true;
                                        }
                                        return Err(quarantine_unprovable_systemd_unit(
                                            &label,
                                            &snap.files,
                                            &trusted_live_ids,
                                            &trusted_live_bytes,
                                            preserving_shutdown,
                                            &format!(
                                                "effective service definition could not be proven after enablement failure: {ve} (during enablement failure: {err:#})"
                                            ),
                                        ));
                                    }
                                };
                                if vst.active_state == "deactivating" {
                                    preserving_shutdown = true;
                                    will_restart = false;
                                    skip_stop_after_enable_err = true;
                                }
                                if expected_open_config.is_some() || !allow_reactivation {
                                    if let Err(ce) = verify_restore_config_for_activation(
                                        expected_open_config,
                                        allow_reactivation,
                                    ) {
                                        return Err(quarantine_unprovable_systemd_unit(
                                            &label,
                                            &snap.files,
                                            &trusted_live_ids,
                                            &trusted_live_bytes,
                                            preserving_shutdown,
                                            &format!("{ce} (during enablement failure: {err:#})"),
                                        ));
                                    }
                                }
                                vst
                            };
                            if verified_st.active_state == "deactivating" {
                                preserving_shutdown = true;
                                will_restart = false;
                                skip_stop_after_enable_err = true;
                            } else if preserving_shutdown && verified_st.is_confirmed_stopped() {
                                skip_stop_after_enable_err = true;
                            }
                            if let SystemdProvenance::Foreign(foreign_fp) =
                                classify_systemd_provenance(&verified_st, &allowed_paths)
                            {
                                return Err(preserve_systemd_snapshot_on_foreign_ownership(
                                    &label,
                                    &snap.files,
                                    &foreign_fp,
                                )
                                .context(format!("during enablement restoration ({err:#})")));
                            }
                            if let Err(fe) = verify_systemd_files_intact(
                                &label,
                                &trusted_live_ids,
                                &expected_file_bytes,
                                "post-enablement failure proof",
                            ) {
                                return Err(preserve_systemd_snapshot_on_unverified_ownership(
                                    &label,
                                    &snap.files,
                                    &format!("during enablement restoration ({err:#})"),
                                    &fe,
                                ));
                            }
                        }
                    }
                    Err(se) => {
                        return Err(preserve_systemd_snapshot_on_unverified_ownership(
                            &label,
                            &snap.files,
                            &format!("during enablement restoration ({err:#})"),
                            &se,
                        ));
                    }
                }
                // When the unit was originally inactive (`!will_restart`), attempt the
                // guarded `systemctl --user stop` and confirm inactivity independently
                // of enablement restoration failure so a forward-activated service is
                // never left running after a failed `disable` (Round 28 P2-1), unless
                // an operator-initiated shutdown (`deactivating`) is already in progress.
                if will_restart || skip_stop_after_enable_err {
                    return Err(err);
                }
                enablement_err = Some(err);
            }
        }

        // Re-establish BOTH manager provenance AND local file identities (plus
        // effective command proof AND exact `cryohub.toml` bytes immediately before
        // restarting!) so a concurrent replacement, drop-in, or config edit cannot
        // be activated in open mode (Round 26 P2-5).
        let action_name = if will_restart { "restart" } else { "stop" };
        let pre_action_state = match verify_owned_systemd_and_local_ids(
            &label,
            &allowed_paths,
            &trusted_live_ids,
            false,
            action_name,
        ) {
            Ok(st) => st,
            Err(e) => {
                let ctx = match enablement_err {
                    Some(ref ee) => {
                        format!("before {action_name} (after enablement failure: {ee:#})")
                    }
                    None => format!("before {action_name}"),
                };
                // When stopping an originally inactive unit (`!will_restart`) hits
                // a transient ownership inspection error (NOT confirmed foreign
                // ownership or local tampering), re-verify ownership and safety
                // independently and still perform the guarded `stop` so a newly
                // started service is not left running after `disable` succeeded
                // (Round 30 P2-4).
                if !will_restart && !is_systemd_ownership_or_content_err(&e) {
                    if let Ok(recheck_st) = systemd_unit_state(&label, false) {
                        match classify_systemd_provenance(&recheck_st, &allowed_paths) {
                            SystemdProvenance::Foreign(fp) => {
                                return Err(preserve_systemd_snapshot_on_foreign_ownership(
                                    &label,
                                    &snap.files,
                                    &fp,
                                ));
                            }
                            SystemdProvenance::Owned | SystemdProvenance::InactiveUnowned => {
                                if let Err(fe) = verify_systemd_files_intact(
                                    &label,
                                    &trusted_live_ids,
                                    &expected_file_bytes,
                                    "transient pre-stop recovery",
                                ) {
                                    return Err(preserve_systemd_snapshot_on_unverified_ownership(
                                        &label,
                                        &snap.files,
                                        &format!("{ctx} ({e:#})"),
                                        &fe,
                                    ));
                                }
                                if recheck_st.active_state == "deactivating" {
                                    preserving_shutdown = true;
                                }
                                let refreshed_recheck = if force_public {
                                    verify_effective_systemd_public_auth(
                                        &label,
                                        &recheck_st,
                                        &verify_list,
                                        false,
                                    )
                                } else {
                                    verify_effective_systemd_open_restore(
                                        &label,
                                        &recheck_st,
                                        &verify_list,
                                        snap.has_unverified_drop_ins,
                                        &snap.unit_file_state,
                                        false,
                                        allow_legacy_unpinned_xdg,
                                        expected_cfg_dir,
                                        false,
                                    )
                                };
                                let verified_recheck_st = match refreshed_recheck {
                                    Ok(st) => st,
                                    Err(ee) => {
                                        if is_shutdown_in_progress_error(&ee) {
                                            preserving_shutdown = true;
                                        }
                                        return Err(quarantine_unprovable_systemd_unit(
                                            &label,
                                            &snap.files,
                                            &trusted_live_ids,
                                            &trusted_live_bytes,
                                            preserving_shutdown,
                                            &format!(
                                                "{ee:#} (after transient pre-stop inspection error: {e:#})"
                                            ),
                                        ));
                                    }
                                };
                                if let SystemdProvenance::Foreign(fp) = classify_systemd_provenance(
                                    &verified_recheck_st,
                                    &allowed_paths,
                                ) {
                                    return Err(preserve_systemd_snapshot_on_foreign_ownership(
                                        &label,
                                        &snap.files,
                                        &fp,
                                    ));
                                }
                                if let Err(fe) = verify_systemd_files_intact(
                                    &label,
                                    &trusted_live_ids,
                                    &expected_file_bytes,
                                    "guarded stop after transient pre-stop error",
                                ) {
                                    return Err(preserve_systemd_snapshot_on_unverified_ownership(
                                        &label,
                                        &snap.files,
                                        &format!("{ctx} ({e:#})"),
                                        &fe,
                                    ));
                                }
                                // Evaluate shutdown against BOTH the initial recheck and the
                                // post-`busctl` refreshed state so a shutdown starting during
                                // `busctl` verification never receives a blocking `stop`
                                // (Round 45 P3-4).
                                if recheck_st.active_state == "deactivating"
                                    || verified_recheck_st.active_state == "deactivating"
                                    || (preserving_shutdown
                                        && (recheck_st.is_confirmed_stopped()
                                            || verified_recheck_st.is_confirmed_stopped()))
                                {
                                    return Err(preserve_systemd_snapshot_on_unverified_ownership(
                                        &label,
                                        &snap.files,
                                        &ctx,
                                        &e,
                                    ));
                                }
                                let mut stop_cmd = std::process::Command::new("systemctl");
                                stop_cmd.args(["--user", "stop", &label]);
                                let stop_note = match run_service_cmd(
                                    &mut stop_cmd,
                                    false,
                                    "systemctl --user stop",
                                ) {
                                    Ok(out) if out.status.success() => {
                                        match systemd_unit_state(&label, false) {
                                        Ok(post_st) if post_st.is_confirmed_stopped() => None,
                                        Ok(post_st) => Some(format!(
                                            "guarded stop did not leave {label} inactive (state: {}, MainPID {})",
                                            post_st.active_state, post_st.main_pid
                                        )),
                                        Err(se) => Some(format!(
                                            "failed to confirm inactivity after guarded stop: {se:#}"
                                        )),
                                    }
                                    }
                                    Ok(out) => Some(format!(
                                        "guarded systemctl stop exited {:?}",
                                        out.status.code()
                                    )),
                                    Err(se) => {
                                        Some(format!("guarded systemctl stop failed: {se:#}"))
                                    }
                                };
                                let base_err = preserve_systemd_snapshot_on_unverified_ownership(
                                    &label,
                                    &snap.files,
                                    &ctx,
                                    &e,
                                );
                                return Err(match stop_note {
                                    Some(note) => base_err.context(note),
                                    None => base_err,
                                });
                            }
                        }
                    }
                }
                return Err(preserve_systemd_snapshot_on_unverified_ownership(
                    &label,
                    &snap.files,
                    &ctx,
                    &e,
                ));
            }
        };
        if let Err(e) = verify_systemd_files_intact(
            &label,
            &trusted_live_ids,
            &expected_file_bytes,
            action_name,
        ) {
            let ctx = match enablement_err {
                Some(ref ee) => format!("before {action_name} (after enablement failure: {ee:#})"),
                None => format!("before {action_name}"),
            };
            return Err(preserve_systemd_snapshot_on_unverified_ownership(
                &label,
                &snap.files,
                &ctx,
                &e,
            ));
        }

        if pre_action_state.active_state == "deactivating" {
            preserving_shutdown = true;
            will_restart = false;
        }

        if will_restart {
            let refreshed_pre_restart = if force_public {
                match verify_effective_systemd_public_auth(
                    &label,
                    &pre_action_state,
                    &verify_list,
                    false,
                ) {
                    Ok(st) => st,
                    Err(e) => {
                        if is_shutdown_in_progress_error(&e) {
                            preserving_shutdown = true;
                        }
                        return Err(quarantine_unprovable_systemd_unit(
                            &label,
                            &snap.files,
                            &trusted_live_ids,
                            &trusted_live_bytes,
                            preserving_shutdown,
                            &e.to_string(),
                        ));
                    }
                }
            } else {
                let st = match verify_effective_systemd_open_restore(
                    &label,
                    &pre_action_state,
                    &verify_list,
                    snap.has_unverified_drop_ins,
                    &snap.unit_file_state,
                    true,
                    allow_legacy_unpinned_xdg,
                    expected_cfg_dir,
                    false,
                ) {
                    Ok(st) => st,
                    Err(e) => {
                        if is_shutdown_in_progress_error(&e) {
                            preserving_shutdown = true;
                        }
                        return Err(quarantine_unprovable_systemd_unit(
                            &label,
                            &snap.files,
                            &trusted_live_ids,
                            &trusted_live_bytes,
                            preserving_shutdown,
                            &format!(
                                "effective service definition could not be proven before open-mode restart: {e}"
                            ),
                        ));
                    }
                };
                if st.active_state == "deactivating" {
                    preserving_shutdown = true;
                }
                if expected_open_config.is_some() || !allow_reactivation {
                    if let Err(e) = verify_restore_config_for_activation(
                        expected_open_config,
                        allow_reactivation,
                    ) {
                        return Err(quarantine_unprovable_systemd_unit(
                            &label,
                            &snap.files,
                            &trusted_live_ids,
                            &trusted_live_bytes,
                            preserving_shutdown,
                            &e.to_string(),
                        ));
                    }
                }
                st
            };
            // Classify provenance and verify trusted local identities + exact
            // on-disk bytes AFTER the blocking `busctl` proof BEFORE returning
            // enablement-drift errors so concurrent replacement or tampering ALWAYS
            // preserves a recovery backup (P1-2, Round 26 P2-5).
            if let SystemdProvenance::Foreign(foreign_fp) =
                classify_systemd_provenance(&refreshed_pre_restart, &allowed_paths)
            {
                return Err(preserve_systemd_snapshot_on_foreign_ownership(
                    &label,
                    &snap.files,
                    &foreign_fp,
                ));
            }
            if let Err(e) = verify_systemd_files_intact(
                &label,
                &trusted_live_ids,
                &expected_file_bytes,
                "pre-restart post-busctl",
            ) {
                return Err(preserve_systemd_snapshot_on_unverified_ownership(
                    &label,
                    &snap.files,
                    "after effective-command proof before restart",
                    &e,
                ));
            }
            if (!snap.unit_file_state.is_empty()
                && refreshed_pre_restart.unit_file_state != snap.unit_file_state)
                || (snap.unit_file_state.is_empty() && refreshed_pre_restart.is_enabled())
            {
                anyhow::bail!(
                "systemd unit {label} enablement drifted during final pre-restart command verification \
                 (expected '{}', got '{}'); refusing to restart",
                snap.unit_file_state,
                refreshed_pre_restart.unit_file_state
            );
            }
            // Preserve an operator-initiated shutdown (`ActiveState=deactivating`)
            // observed during the final post-`busctl` inspection rather than
            // issuing `systemctl restart` and resurrecting the service (Round 44 P2-1).
            if refreshed_pre_restart.active_state == "deactivating" {
                return Ok(ServiceRestoreOutcome::RestoredDeactivating);
            }
            let mut restart_cmd = std::process::Command::new("systemctl");
            restart_cmd.args(["--user", "restart", &label]);
            let restart_err =
                match run_service_cmd(&mut restart_cmd, false, "systemctl --user restart") {
                    Ok(out) if out.status.success() => None,
                    Ok(out) => Some(anyhow::anyhow!(
                        "systemctl restart failed during restore of {label} (exit {:?})",
                        out.status.code()
                    )),
                    Err(e) => Some(e.context(format!(
                        "systemctl restart failed during restore of {label}"
                    ))),
                };
            let post_restart = match systemd_unit_state(&label, false) {
                Ok(st) => st,
                Err(e) => {
                    let context_note = match restart_err {
                        Some(ref re) => format!("after failed restart ({re:#})"),
                        None => "after restart".to_string(),
                    };
                    return Err(preserve_systemd_snapshot_on_unverified_ownership(
                        &label,
                        &snap.files,
                        &context_note,
                        &e,
                    ));
                }
            };
            // Classify provenance BEFORE returning restart or liveness errors so a
            // foreign takeover during restart ALWAYS preserves the original snapshot
            // backup AND retains any restart diagnostic (Round 23 P2-4, Round 24 P2-4,
            // Round 25 P3-1).
            match classify_systemd_provenance(&post_restart, &allowed_paths) {
                SystemdProvenance::Foreign(foreign_fp) => {
                    let err = preserve_systemd_snapshot_on_foreign_ownership(
                        &label,
                        &snap.files,
                        &foreign_fp,
                    );
                    return Err(match restart_err {
                        Some(re) => err.context(format!("after failed restart ({re:#})")),
                        None => err,
                    });
                }
                SystemdProvenance::Owned => {}
                SystemdProvenance::InactiveUnowned => {
                    // Verify local integrity BEFORE returning restart/liveness errors
                    // so a concurrent edit always writes a recovery backup (Round 25 P2-4).
                    if let Err(e) = verify_systemd_files_intact(
                        &label,
                        &trusted_live_ids,
                        &expected_file_bytes,
                        "post-restart",
                    ) {
                        let context_note = match restart_err {
                            Some(ref re) => format!("after failed restart ({re:#})"),
                            None => "after restart".to_string(),
                        };
                        return Err(preserve_systemd_snapshot_on_unverified_ownership(
                            &label,
                            &snap.files,
                            &context_note,
                            &e,
                        ));
                    }
                    if let Some(re) = restart_err {
                        return Err(re);
                    }
                    if post_restart.active_state != "active" || post_restart.main_pid == 0 {
                        anyhow::bail!(
                        "systemctl restart did not leave {label} active with a live PID (state: {}, MainPID {})",
                        post_restart.active_state,
                        post_restart.main_pid
                    );
                    }
                    anyhow::bail!(
                        "systemd unit {label} lost verified local FragmentPath after restart \
                     (LoadState={}, FragmentPath={:?}); cannot report RestoredActive",
                        post_restart.load_state,
                        post_restart.fragment_path
                    );
                }
            }
            // Verify local identity + exact contents BEFORE returning any restart,
            // liveness, or enablement errors (Round 25 P2-4).
            if let Err(e) = verify_systemd_files_intact(
                &label,
                &trusted_live_ids,
                &expected_file_bytes,
                "post-restart",
            ) {
                let context_note = match restart_err {
                    Some(ref re) => format!("after failed restart ({re:#})"),
                    None => "after restart".to_string(),
                };
                return Err(preserve_systemd_snapshot_on_unverified_ownership(
                    &label,
                    &snap.files,
                    &context_note,
                    &e,
                ));
            }
            let initial_post_restart_err: Option<anyhow::Error> = if let Some(re) = restart_err {
                Some(re)
            } else if post_restart.active_state != "active" || post_restart.main_pid == 0 {
                Some(anyhow::anyhow!(
                "systemctl restart did not leave {label} active with a live PID (state: {}, MainPID {})",
                post_restart.active_state,
                post_restart.main_pid
            ))
            } else if (!snap.unit_file_state.is_empty()
                && post_restart.unit_file_state != snap.unit_file_state)
                || (snap.unit_file_state.is_empty() && post_restart.is_enabled())
            {
                Some(anyhow::anyhow!(
                    "systemd unit {label} enablement drifted after restart \
                 (expected '{}', got '{}'); cannot report RestoredActive",
                    snap.unit_file_state,
                    post_restart.unit_file_state
                ))
            } else {
                None
            };
            let can_execute_post_restart =
                !post_restart.is_confirmed_stopped() || post_restart.is_enabled();
            if !can_execute_post_restart {
                if let Some(orig) = initial_post_restart_err {
                    return Err(orig);
                }
            }
            // Repeat effective-command, drop-in, and open-mode config checks
            // AFTER restart — including after a failed, non-active, or drifted
            // restart that leaves an owned unit running/uncertain or enabled —
            // so unsafe drop-ins or drifted config are ALWAYS quarantined while
            // preserving the original restart diagnostic (Round 25 P2-3, Round 26 P1-2).
            if post_restart.active_state == "deactivating" {
                preserving_shutdown = true;
            }
            let reason_suffix = initial_post_restart_err
                .as_ref()
                .map(|e| format!(" (following restart error: {e:#})"))
                .unwrap_or_default();
            let post_restart_verified = if force_public {
                match verify_effective_systemd_public_auth(
                    &label,
                    &post_restart,
                    &verify_list,
                    false,
                ) {
                    Ok(st) => st,
                    Err(e) => {
                        if is_shutdown_in_progress_error(&e) {
                            preserving_shutdown = true;
                        }
                        return Err(quarantine_unprovable_systemd_unit(
                            &label,
                            &snap.files,
                            &trusted_live_ids,
                            &trusted_live_bytes,
                            preserving_shutdown,
                            &format!("{e}{reason_suffix}"),
                        ));
                    }
                }
            } else {
                let st = match verify_effective_systemd_open_restore(
                    &label,
                    &post_restart,
                    &verify_list,
                    snap.has_unverified_drop_ins,
                    &post_restart.unit_file_state,
                    !post_restart.is_confirmed_stopped(),
                    allow_legacy_unpinned_xdg,
                    expected_cfg_dir,
                    false,
                ) {
                    Ok(st) => st,
                    Err(e) => {
                        if is_shutdown_in_progress_error(&e) {
                            preserving_shutdown = true;
                        }
                        return Err(quarantine_unprovable_systemd_unit(
                            &label,
                            &snap.files,
                            &trusted_live_ids,
                            &trusted_live_bytes,
                            preserving_shutdown,
                            &format!(
                                "effective service definition could not be proven after open-mode restart: {e}{reason_suffix}"
                            ),
                        ));
                    }
                };
                if st.active_state == "deactivating" {
                    preserving_shutdown = true;
                }
                if expected_open_config.is_some() || !allow_reactivation {
                    if let Err(e) = verify_restore_config_for_activation(
                        expected_open_config,
                        allow_reactivation,
                    ) {
                        return Err(quarantine_unprovable_systemd_unit(
                            &label,
                            &snap.files,
                            &trusted_live_ids,
                            &trusted_live_bytes,
                            preserving_shutdown,
                            &format!("{e}{reason_suffix}"),
                        ));
                    }
                }
                st
            };
            if let SystemdProvenance::Foreign(foreign_fp) =
                classify_systemd_provenance(&post_restart_verified, &allowed_paths)
            {
                let ferr = preserve_systemd_snapshot_on_foreign_ownership(
                    &label,
                    &snap.files,
                    &foreign_fp,
                );
                return Err(match initial_post_restart_err {
                    Some(orig) => ferr.context(format!("after failed restart ({orig:#})")),
                    None => ferr,
                });
            }
            if let Err(e) = verify_systemd_files_intact(
                &label,
                &trusted_live_ids,
                &expected_file_bytes,
                "accept active restore",
            ) {
                let ctx = match initial_post_restart_err {
                    Some(ref orig) => format!(
                    "after post-restart effective-command proof following restart error ({orig:#})"
                ),
                    None => {
                        "after post-restart effective-command proof before accepting active restore"
                            .to_string()
                    }
                };
                return Err(preserve_systemd_snapshot_on_unverified_ownership(
                    &label,
                    &snap.files,
                    &ctx,
                    &e,
                ));
            }
            if let Some(orig) = initial_post_restart_err {
                return Err(orig);
            }
            if post_restart_verified.active_state != "active" || post_restart_verified.main_pid == 0
            {
                anyhow::bail!(
                "systemctl restart did not leave {label} active after final verification (state: {}, MainPID {})",
                post_restart_verified.active_state,
                post_restart_verified.main_pid
            );
            }
            if (!snap.unit_file_state.is_empty()
                && post_restart_verified.unit_file_state != snap.unit_file_state)
                || (snap.unit_file_state.is_empty() && post_restart_verified.is_enabled())
            {
                anyhow::bail!(
                "systemd unit {label} enablement drifted after final post-restart verification \
                 (expected '{}', got '{}'); cannot report RestoredActive",
                snap.unit_file_state,
                post_restart_verified.unit_file_state
            );
            }
            Ok(ServiceRestoreOutcome::RestoredActive)
        } else {
            // Preserve an operator-initiated shutdown (`deactivating`, or already
            // stopped after shutdown suppression) without issuing a blocking
            // `systemctl --user stop` that could hit the 30s timeout during a
            // prolonged graceful shutdown (Round 44 P2-1, P3-1).
            let skip_blocking_stop = preserving_shutdown
                && (pre_action_state.active_state == "deactivating"
                    || pre_action_state.is_confirmed_stopped());
            let (stop_exit_code, stop_exec_err, state) = if skip_blocking_stop {
                (None, None, pre_action_state)
            } else {
                let mut stop_cmd = std::process::Command::new("systemctl");
                stop_cmd.args(["--user", "stop", &label]);
                let (stop_exit_code, stop_exec_err) =
                    match run_service_cmd(&mut stop_cmd, false, "systemctl --user stop") {
                        Ok(out) => (out.status.code(), None),
                        Err(e) => (
                            None,
                            Some(e.context(format!(
                                "systemctl stop failed during restore of {label}"
                            ))),
                        ),
                    };
                let state = match systemd_unit_state(&label, false) {
                    Ok(st) => st,
                    Err(e) => {
                        let ctx = match stop_exec_err {
                            Some(ref se) => format!("after failed stop ({se:#})"),
                            None => "after systemctl stop during restore".to_string(),
                        };
                        return Err(preserve_systemd_snapshot_on_unverified_ownership(
                            &label,
                            &snap.files,
                            &ctx,
                            &e,
                        ));
                    }
                };
                (stop_exit_code, stop_exec_err, state)
            };
            // Classify post-stop provenance BEFORE branching on snapshot enablement
            // or liveness so even an originally disabled, inactive unit cannot
            // accept `RestoredInactive` when systemd resolves an external
            // FragmentPath (Round 24 P2-5, Round 26 P2-5).
            let post_stop_prov = classify_systemd_provenance(&state, &allowed_paths);
            if let SystemdProvenance::Foreign(foreign_fp) = post_stop_prov {
                let ferr = preserve_systemd_snapshot_on_foreign_ownership(
                    &label,
                    &snap.files,
                    &foreign_fp,
                );
                return Err(match stop_exec_err {
                    Some(se) => ferr.context(format!("after failed stop ({se:#})")),
                    None => ferr,
                });
            }
            // Verify local identity + exact contents BEFORE returning post-stop
            // liveness or exec errors so concurrent tampering always writes a
            // recovery backup (Round 25 P2-4, Round 26 P2-5).
            if let Err(e) = verify_systemd_files_intact(
                &label,
                &trusted_live_ids,
                &expected_file_bytes,
                "post-stop",
            ) {
                let ctx = match stop_exec_err {
                    Some(ref se) => format!("after failed stop ({se:#})"),
                    None => "after systemctl stop during restore".to_string(),
                };
                return Err(preserve_systemd_snapshot_on_unverified_ownership(
                    &label,
                    &snap.files,
                    &ctx,
                    &e,
                ));
            }
            let stop_failure: Option<anyhow::Error> = if skip_blocking_stop {
                None
            } else if !state.is_confirmed_stopped() {
                let extra = stop_exec_err
                    .as_ref()
                    .map(|se| format!("; exec error: {se:#}"))
                    .unwrap_or_default();
                Some(anyhow::anyhow!(
                "systemctl stop failed during restore of {label} (exit {:?}): unit still active/uncertain ({}, MainPID {}, ControlGroup {:?}, TasksCurrent {:?}){extra}",
                stop_exit_code,
                state.active_state,
                state.main_pid,
                state.control_group,
                state.tasks_current
            ))
            } else {
                stop_exec_err
            };
            // Whenever an owned unit remains active/uncertain OR enabled (either
            // originally enabled or drifted to enabled), revalidate effective
            // command + drop-ins, open-mode config, AND exact on-disk unit bytes
            // before returning errors or `RestoredInactive` (P1-1, P1-2, Round 26 P1-2, P2-5).
            let needs_post_stop_proof = matches!(post_stop_prov, SystemdProvenance::Owned)
                && (!state.is_confirmed_stopped()
                    || state.is_enabled()
                    || matches!(snap.unit_file_state.as_str(), "enabled" | "enabled-runtime"));
            if needs_post_stop_proof {
                let reason_suffix = stop_failure
                    .as_ref()
                    .map(|e| format!(" (following stop error: {e:#})"))
                    .unwrap_or_default();
                let refreshed_state = if force_public {
                    match verify_effective_systemd_public_auth(&label, &state, &verify_list, false)
                    {
                        Ok(st) => st,
                        Err(e) => {
                            if is_shutdown_in_progress_error(&e) {
                                preserving_shutdown = true;
                            }
                            return Err(quarantine_unprovable_systemd_unit(
                                &label,
                                &snap.files,
                                &trusted_live_ids,
                                &trusted_live_bytes,
                                preserving_shutdown,
                                &format!("{e}{reason_suffix}"),
                            ));
                        }
                    }
                } else {
                    let desired_or_live_enable = if state.is_enabled() {
                        state.unit_file_state.as_str()
                    } else {
                        snap.unit_file_state.as_str()
                    };
                    let st = match verify_effective_systemd_open_restore(
                        &label,
                        &state,
                        &verify_list,
                        snap.has_unverified_drop_ins,
                        desired_or_live_enable,
                        !state.is_confirmed_stopped(),
                        allow_legacy_unpinned_xdg,
                        expected_cfg_dir,
                        false,
                    ) {
                        Ok(st) => st,
                        Err(e) => {
                            if is_shutdown_in_progress_error(&e) {
                                preserving_shutdown = true;
                            }
                            return Err(quarantine_unprovable_systemd_unit(
                                &label,
                                &snap.files,
                                &trusted_live_ids,
                                &trusted_live_bytes,
                                preserving_shutdown,
                                &format!(
                                    "effective service definition could not be proven before accepting enabled-inactive restore: {e}{reason_suffix}"
                                ),
                            ));
                        }
                    };
                    let cfg_shutdown = preserving_shutdown || st.active_state == "deactivating";
                    if expected_open_config.is_some() || !allow_reactivation {
                        if let Err(e) = verify_restore_config_for_activation(
                            expected_open_config,
                            allow_reactivation,
                        ) {
                            return Err(quarantine_unprovable_systemd_unit(
                                &label,
                                &snap.files,
                                &trusted_live_ids,
                                &trusted_live_bytes,
                                cfg_shutdown,
                                &format!("{e}{reason_suffix}"),
                            ));
                        }
                    }
                    st
                };
                if let SystemdProvenance::Foreign(foreign_fp) =
                    classify_systemd_provenance(&refreshed_state, &allowed_paths)
                {
                    let ferr = preserve_systemd_snapshot_on_foreign_ownership(
                        &label,
                        &snap.files,
                        &foreign_fp,
                    );
                    return Err(match stop_failure {
                        Some(sf) => ferr.context(format!("after failed stop ({sf:#})")),
                        None => ferr,
                    });
                }
                // Verify local unit identities AND exact bytes BEFORE returning
                // stop, liveness, or enablement errors (Round 25 P2-4).
                if let Err(e) = verify_systemd_files_intact(
                    &label,
                    &trusted_live_ids,
                    &expected_file_bytes,
                    "accept inactive restore",
                ) {
                    let ctx = match stop_failure {
                        Some(ref sf) => format!("after failed stop ({sf:#})"),
                        None => "before accepting inactive restore".to_string(),
                    };
                    return Err(preserve_systemd_snapshot_on_unverified_ownership(
                        &label,
                        &snap.files,
                        &ctx,
                        &e,
                    ));
                }
                if let Some(sf) = stop_failure {
                    return Err(match enablement_err {
                        Some(ee) => anyhow::anyhow!("{ee:#}; additionally: {sf:#}"),
                        None => sf,
                    });
                }
                // Confirm refreshed post-`busctl` liveness AND enablement before
                // reporting `RestoredInactive` / `RestoredDeactivating` so a unit
                // that became active or changed enablement during command
                // verification can never be misreported (Round 21 P2-2, Round 44 P2-1/P3-1).
                let final_deactivating =
                    preserving_shutdown && refreshed_state.active_state == "deactivating";
                if !refreshed_state.is_confirmed_stopped() && !final_deactivating {
                    let extra = enablement_err
                        .as_ref()
                        .map(|ee| format!(" (following enablement failure: {ee:#})"))
                        .unwrap_or_default();
                    anyhow::bail!(
                    "systemd unit {label} became active or uncertain during final command verification \
                     (state: {}, MainPID {}, ControlGroup {:?}, TasksCurrent {:?}); cannot report RestoredInactive{extra}",
                    refreshed_state.active_state,
                    refreshed_state.main_pid,
                    refreshed_state.control_group,
                    refreshed_state.tasks_current
                );
                }
                if let Some(ee) = enablement_err {
                    return Err(ee);
                }
                if (!snap.unit_file_state.is_empty()
                    && refreshed_state.unit_file_state != snap.unit_file_state)
                    || (snap.unit_file_state.is_empty() && refreshed_state.is_enabled())
                {
                    anyhow::bail!(
                    "systemd unit {label} enablement drifted during final command verification \
                     (expected '{}', got '{}'); cannot report RestoredInactive",
                    snap.unit_file_state,
                    refreshed_state.unit_file_state
                );
                }
                // Return directly from the verified refreshed state so a shutdown
                // that completed during `busctl` verification reports
                // `RestoredInactive` rather than falling through to the older
                // `state.active_state == "deactivating"` (Round 45 P3-5).
                return Ok(if final_deactivating {
                    ServiceRestoreOutcome::RestoredDeactivating
                } else {
                    ServiceRestoreOutcome::RestoredInactive
                });
            } else {
                if let Err(e) = verify_systemd_files_intact(
                    &label,
                    &trusted_live_ids,
                    &expected_file_bytes,
                    "accept inactive restore",
                ) {
                    let ctx = match stop_failure {
                        Some(ref sf) => format!("after failed stop ({sf:#})"),
                        None => "before accepting inactive restore".to_string(),
                    };
                    return Err(preserve_systemd_snapshot_on_unverified_ownership(
                        &label,
                        &snap.files,
                        &ctx,
                        &e,
                    ));
                }
                if let Some(sf) = stop_failure {
                    return Err(match enablement_err {
                        Some(ee) => anyhow::anyhow!("{ee:#}; additionally: {sf:#}"),
                        None => sf,
                    });
                }
                if let Some(ee) = enablement_err {
                    return Err(ee);
                }
                if state.is_enabled()
                    || (!snap.unit_file_state.is_empty()
                        && state.unit_file_state != snap.unit_file_state)
                {
                    anyhow::bail!(
                    "systemd unit {label} enablement drifted ('{}', expected '{}') before accepting inactive restore",
                    state.unit_file_state,
                    snap.unit_file_state
                );
                }
            }
            Ok(ServiceRestoreOutcome::RestoredInactive)
        }
    })();
    finalize_restore_result(restore_res, post_mutation_finalization_errs)
}

#[allow(clippy::too_many_arguments)]
fn install_inner(
    label_prefix: &str,
    dir: &Path,
    exe: &Path,
    args: &[&str],
    log_file: &Path,
    keep_alive: bool,
    restart_previous_on_failure: bool,
    expected_tx: Option<(Option<&ServiceSnapshot>, Option<&ServiceInstallReceipt>)>,
    before_activation: Option<&dyn Fn() -> Result<()>>,
) -> Result<ServiceInstallReceipt> {
    let path_env =
        collect_service_path_env().map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e)))?;
    let xdg_env = collect_xdg_env().map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e)))?;

    let label = service_label(label_prefix, dir);
    let unit_dir =
        systemd_user_unit_dir().map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e)))?;
    let unit_path = unit_dir.join(format!("{label}.service"));

    let existing_before = existing_systemd_units(&label)
        .map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e)))?;

    // Capture local unit identities, exact bytes, legacy unit, and destination
    // absence/presence BEFORE the first blocking `systemctl show` query, then
    // revalidate afterward so an in-place edit arriving during `systemctl show`
    // can never become the trusted baseline (Round 20 P2-1).
    let mut live_before: Vec<(PathBuf, FileIdentity, Vec<u8>)> =
        Vec::with_capacity(existing_before.len());
    let mut live_before_ids: Vec<(PathBuf, FileIdentity)> =
        Vec::with_capacity(existing_before.len());
    let mut live_before_bytes: Vec<(PathBuf, Vec<u8>)> = Vec::with_capacity(existing_before.len());
    for p in &existing_before {
        let (cur_bytes, _, id) =
            read_regular_file_bounded_no_follow_with_id(p, "existing systemd unit")
                .map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e)))?
                .with_context(|| {
                    format!(
                        "existing systemd unit {} disappeared or is not a regular file",
                        p.display()
                    )
                })
                .map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e)))?;
        live_before_ids.push((p.clone(), id));
        live_before_bytes.push((p.clone(), cur_bytes.clone()));
        live_before.push((p.clone(), id, cur_bytes));
    }
    let pre_install_legacy: Option<(PathBuf, FileIdentity, Vec<u8>)> =
        match systemd_legacy_unit_dir_for(&unit_dir, dirs::home_dir().as_deref()) {
            Some(legacy_dir) => {
                let legacy_path = legacy_dir.join(format!("{label}.service"));
                if same_service_path_location(&legacy_path, &unit_path) {
                    None
                } else {
                    read_regular_file_bounded_no_follow_with_id(
                        &legacy_path,
                        "existing legacy systemd unit",
                    )
                    .map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e)))?
                    .map(|(bytes, _, id)| (legacy_path, id, bytes))
                }
            }
            None => None,
        };
    let previous_unit =
        read_regular_file_bounded_no_follow_with_id(&unit_path, "existing systemd unit")
            .map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e)))?;
    let previous_mode = previous_unit.as_ref().map(|(_, mode, _)| *mode);

    let pre_state = systemd_unit_state(&label, true)
        .context("Failed to inspect systemd user service state before installation")
        .map_err(|e| anyhow::Error::new(ServiceInstallCleanError(e)))?;
    // Preserve any `ActiveState=deactivating` observation across EVERY early
    // pre-write failure (including transient foreign FragmentPath during a
    // second transactional install) so outer rollback suppresses reactivation
    // instead of restarting a completed shutdown (Round 49 P2-1).
    let pre_clean_err = |e: anyhow::Error| -> anyhow::Error {
        let clean = anyhow::Error::new(ServiceInstallCleanError(e));
        if pre_state.active_state == "deactivating" {
            wrap_shutdown_err(clean)
        } else {
            clean
        }
    };
    ensure_systemd_unit_provenance(&label, &pre_state, &existing_before).map_err(pre_clean_err)?;
    let mut check_paths = existing_before.clone();
    check_paths.push(unit_path.clone());
    ensure_no_linked_or_symlinked_systemd_unit(&label, &pre_state, &check_paths)
        .map_err(pre_clean_err)?;
    verify_systemd_files_intact(
        &label,
        &live_before_ids,
        &live_before_bytes,
        "pre-install inspection",
    )
    .map_err(pre_clean_err)?;

    std::fs::create_dir_all(&unit_dir).map_err(|e| pre_clean_err(e.into()))?;

    // For transactional installs, verify bidirectionally that EVERY existing
    // local unit file matches the captured snapshot or preceding transaction
    // receipt in BOTH `(dev, ino)` AND exact bytes (P2-3), AND that every
    // expected snapshot/receipt file (not explicitly recorded as removed in
    // `removed_legacy_path`) is still present (P2-4), BEFORE mutating anything!
    let expected_dest = if let Some((exp_snap, exp_receipt)) = expected_tx {
        let verify_tx_file = |p: &Path, cur_id: FileIdentity, cur_bytes: &[u8]| -> Result<()> {
            let receipt_for_p = exp_receipt.and_then(|r| {
                let rp = r.unit_path.as_deref()?;
                same_service_path_location(rp, p).then_some(r)
            });
            let authorized = if let Some(r) = receipt_for_p {
                r.file_id == Some(cur_id) && r.file_bytes.as_deref() == Some(cur_bytes)
            } else {
                exp_snap.is_some_and(|snap| {
                    snap.files
                        .iter()
                        .zip(snap.file_identities.iter())
                        .any(|((sp, sb), sid)| {
                            same_service_path_location(sp, p)
                                && *sid == Some(cur_id)
                                && sb.as_slice() == cur_bytes
                        })
                })
            };
            if !authorized {
                anyhow::bail!(
                    "systemd unit {} was externally created, replaced, or modified in place since transaction snapshot/previous install; refusing to overwrite",
                    p.display()
                );
            }
            Ok(())
        };
        for (p, id, cur_bytes) in &live_before {
            verify_tx_file(p, *id, cur_bytes).map_err(pre_clean_err)?;
        }
        if let Some((ref lp, lid, ref lbytes)) = pre_install_legacy {
            verify_tx_file(lp, lid, lbytes).map_err(pre_clean_err)?;
        }
        // Reverse expected-presence check: every receipt-owned file AND every
        // non-superseded, non-migrated snapshotted file MUST still exist on disk
        // with its exact verified identity and bytes (P2-4).
        if let Some(r) = exp_receipt {
            if let Some(rp) = r.unit_path.as_deref() {
                let (Some(rid), Some(rbytes)) = (r.file_id, r.file_bytes.as_deref()) else {
                    return Err(pre_clean_err(anyhow::anyhow!(
                        "previous transaction receipt for {} lacks verified file identity or contents; refusing to adopt or overwrite",
                        rp.display()
                    )));
                };
                let present = live_before.iter().any(|(lp, lid, lb)| {
                    same_service_path_location(lp, rp) && *lid == rid && lb.as_slice() == rbytes
                });
                if !present {
                    return Err(pre_clean_err(anyhow::anyhow!(
                        "systemd unit {} created by this transaction disappeared before next install step; refusing to recreate or overwrite",
                        rp.display()
                    )));
                }
            }
        }
        if let Some(snap) = exp_snap {
            for ((sp, sbytes), sid_opt) in snap.files.iter().zip(snap.file_identities.iter()) {
                let Some(sid) = *sid_opt else {
                    continue;
                };
                let superseded_by_receipt = exp_receipt
                    .and_then(|r| r.unit_path.as_deref())
                    .is_some_and(|rp| same_service_path_location(rp, sp));
                if superseded_by_receipt {
                    continue;
                }
                let intentionally_migrated_away = exp_receipt
                    .and_then(|r| r.removed_legacy_path.as_deref())
                    .is_some_and(|rem| same_service_path_location(rem, sp));
                if intentionally_migrated_away {
                    continue;
                }
                let present = live_before.iter().any(|(lp, lid, lb)| {
                    same_service_path_location(lp, sp) && *lid == sid && lb == sbytes
                });
                if !present {
                    return Err(pre_clean_err(anyhow::anyhow!(
                        "original systemd unit {} disappeared externally before install; refusing to continue",
                        sp.display()
                    )));
                }
            }
        }

        let expected_primary: Option<(FileIdentity, &[u8])> = if let Some(r) = exp_receipt {
            let matches_path = r
                .unit_path
                .as_deref()
                .is_some_and(|rp| same_service_path_location(rp, &unit_path));
            if matches_path {
                match (r.file_id, r.file_bytes.as_deref()) {
                    (Some(id), Some(bytes)) => Some((id, bytes)),
                    _ => {
                        return Err(pre_clean_err(anyhow::anyhow!(
                            "previous transaction receipt for {} lacks verified file identity or contents; refusing to adopt or overwrite",
                            unit_path.display()
                        )));
                    }
                }
            } else {
                None
            }
        } else {
            exp_snap.and_then(|snap| {
                snap.files
                    .iter()
                    .zip(snap.file_identities.iter())
                    .find(|((sp, _), _)| same_service_path_location(sp, &unit_path))
                    .and_then(|((_, sb), sid)| sid.map(|id| (id, sb.as_slice())))
            })
        };
        match (expected_primary, previous_unit.as_ref()) {
            (Some((exp_id, exp_bytes)), Some((cur_bytes, _, cur_id)))
                if exp_id == *cur_id && exp_bytes == cur_bytes.as_slice() =>
            {
                ExpectedDestIdentity::MustMatch(exp_id, exp_bytes)
            }
            (None, None) => ExpectedDestIdentity::MustBeAbsent,
            (Some(_), _) => {
                return Err(pre_clean_err(anyhow::anyhow!(
                    "systemd unit {} changed, was edited in place, or disappeared since transaction snapshot/previous install; refusing to overwrite",
                    unit_path.display()
                )));
            }
            (None, Some(_)) => {
                return Err(pre_clean_err(anyhow::anyhow!(
                    "unexpected systemd unit {} appeared after absent snapshot; refusing to take ownership or overwrite",
                    unit_path.display()
                )));
            }
        }
    } else {
        previous_unit
            .as_ref()
            .map(|(bytes, _, id)| ExpectedDestIdentity::MustMatch(*id, bytes.as_slice()))
            .unwrap_or(ExpectedDestIdentity::MustBeAbsent)
    };

    let inherited_removed_legacy =
        expected_tx.and_then(|(_, r)| r.and_then(|rec| rec.removed_legacy_path.clone()));
    let orig_unit_file_state = pre_state.unit_file_state.clone();
    let was_enabled = pre_state.is_enabled();
    let was_active_before = pre_state.liveness() == ServiceLiveness::Active;

    // Reject pending definition changes (`NeedDaemonReload=yes`), pre-existing
    // unsafe/unverified drop-ins (both manager-reported AND on-disk pending
    // drop-ins awaiting reload), AND missing/incompatible `busctl --json=short`
    // `Properties.GetAll` schema BEFORE mutating any unit file or reloading
    // systemd (Round 30 P2-1/P2-3/P3-2, Round 31 P2-1/P2-2).
    if pre_state.active_state == "deactivating" {
        return Err(pre_clean_err(anyhow::anyhow!(
            "systemd --user reports {label} is currently deactivating (shutting down); \
             wait for shutdown to complete before installing or replacing the service"
        )));
    }
    if pre_state.need_daemon_reload {
        return Err(pre_clean_err(anyhow::anyhow!(
            "systemd reports NeedDaemonReload=yes for {label} (pending unit or drop-in changes on disk awaiting reload); \
             inspect the unit/drop-ins and run `systemctl --user daemon-reload` before retrying"
        )));
    }
    let manager_unit_paths = query_systemd_manager_unit_paths(true).map_err(pre_clean_err)?;
    let mut preflight_dropins = pre_state.drop_in_paths.clone();
    let on_disk_dropins =
        discover_on_disk_systemd_dropins_with_manager_paths(&label, manager_unit_paths.as_deref())
            .map_err(pre_clean_err)?;
    for dp in on_disk_dropins {
        if !preflight_dropins.contains(&dp) {
            preflight_dropins.push(dp);
        }
    }
    if !preflight_dropins.is_empty() {
        verify_harmless_policy_only_systemd_dropins(&preflight_dropins).map_err(pre_clean_err)?;
    }
    ensure_systemd_unit_dir_in_manager_unit_path_in(&unit_dir, manager_unit_paths.as_deref())
        .map_err(pre_clean_err)?;
    preflight_systemd_busctl_capability(
        label_prefix,
        &label,
        pre_state.load_state == "loaded",
        true,
    )
    .map_err(pre_clean_err)?;

    let exe_str = exe.display().to_string();
    let exec_start = systemd_exec_start(&exe_str, args);
    let mut expected_args = Vec::with_capacity(args.len() + 1);
    expected_args.push(exe_str);
    expected_args.extend(args.iter().map(|s| (*s).to_string()));
    let restart = if keep_alive { "always" } else { "on-failure" };

    let mut service_env = xdg_env;
    if label_prefix != "hub" {
        let canonical_dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        let chamber_dir_str = canonical_dir.to_str().ok_or_else(|| {
            pre_clean_err(anyhow::anyhow!(
                "Chamber directory '{}' contains non-UTF-8 bytes and cannot be serialized into an OS service definition",
                canonical_dir.display()
            ))
        })?;
        service_env.push((crate::CHAMBER_DIR_ENV, chamber_dir_str.to_string()));
    }

    let unit = systemd_unit_string_with_env(
        label_prefix,
        &exec_start,
        &dir.display().to_string(),
        &path_env,
        &service_env,
        restart,
        &log_file.display().to_string(),
    );
    let unit_bytes = unit.as_bytes().to_vec();

    // Capture exact staged-FD `(dev, ino)` BEFORE rename(2) AND verify
    // `expected_dest` immediately before rename(2) so a concurrent replacement
    // during staging is never overwritten. Distinguish:
    // - Verified post-publication finalization failures (e.g., staging unlink or
    //   parent-dir sync failure AFTER our exact unit was cleanly published):
    //   route through checked pre-enable rollback below so neither standalone
    //   nor fresh installs leave a rejected unit installed (Round 37 P2-3).
    // - Genuine concurrent ownership conflicts (`!published_cleanly_before_finalization_failure`):
    //   preserve conservative non-mutating handling with quarantine backup (Round 28 P2-8).
    if let Some(preflight) = before_activation {
        preflight().map_err(pre_clean_err)?;
    }
    let mut initial_write_finalization_err: Option<(anyhow::Error, Option<PathBuf>)> = None;
    let created_identity = match write_file_atomic_checked_no_follow_with_mode(
        &unit_path,
        &unit_bytes,
        previous_mode,
        expected_dest,
    ) {
        Ok(id) => id,
        Err(e) => {
            if let Some(pm) = partial_publish_mismatch(&e) {
                if pm.published_cleanly_before_finalization_failure
                    && pm.staged_still_at_dest.is_some()
                {
                    let staged_id = pm.staged_still_at_dest;
                    let leftover_staging = pm.leftover_staging_path.clone();
                    initial_write_finalization_err = Some((e, leftover_staging));
                    staged_id
                } else {
                    let mut detail = e.to_string();
                    if restart_previous_on_failure {
                        if let Some((ref prev_bytes, _, _)) = previous_unit {
                            match write_unique_quarantine_backup_with_fallback(
                                &unit_path, prev_bytes,
                            ) {
                                Ok(bp) => {
                                    detail.push_str(&format!(
                                        "; original primary unit backup saved to {}",
                                        bp.display()
                                    ));
                                }
                                Err(be) => {
                                    detail.push_str(&format!(
                                        "; also failed to write original primary unit recovery backup: {be}"
                                    ));
                                }
                            }
                        }
                    }
                    return Err(anyhow::Error::new(ServiceInstallPartialError {
                        receipt: ServiceInstallReceipt {
                            unit_path: Some(unit_path),
                            file_id: pm.staged_still_at_dest,
                            file_bytes: pm.staged_still_at_dest.map(|_| unit_bytes),
                            removed_legacy_path: inherited_removed_legacy,
                        },
                        source: anyhow::anyhow!("{detail}"),
                    }));
                }
            } else {
                return Err(anyhow::Error::new(ServiceInstallCleanError(e)));
            }
        }
    };
    let current_owned_id = std::cell::Cell::new(created_identity);
    let current_owned_bytes = std::cell::RefCell::new(Some(unit_bytes.clone()));

    let mut rollback_allowed = vec![unit_path.clone()];
    if let Some((ref lp, _, _)) = pre_install_legacy {
        if !rollback_allowed
            .iter()
            .any(|p| same_service_path_location(p, lp))
        {
            rollback_allowed.push(lp.clone());
        }
    }

    // Re-enumerate the COMPLETE local unit set (both primary and legacy dirs)
    // bidirectionally AND verify exact on-disk bytes for primary + legacy units
    // so any newly appearing, disappearing, replaced, or in-place edited unit
    // is caught before `enable`, before activation, and during rollback (P2-3, P2-4).
    let check_rollback_local_ids = || -> Result<()> {
        let mut trusted = Vec::new();
        let mut expected_bytes = Vec::new();
        if let Some(id) = created_identity {
            trusted.push((unit_path.clone(), id));
            expected_bytes.push((unit_path.clone(), unit_bytes.clone()));
        }
        if let Some((ref lp, lid, ref lbytes)) = pre_install_legacy {
            trusted.push((lp.clone(), lid));
            expected_bytes.push((lp.clone(), lbytes.clone()));
        }
        verify_systemd_files_intact(
            &label,
            &trusted,
            &expected_bytes,
            "install unit verification",
        )
    };

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum InstallRollbackStage {
        BeforeEnable,
        AfterEnable,
        AfterActivate,
    }
    // Set when a refreshed pre-activation checkpoint observes the unit actively
    // shutting down (`ActiveState=deactivating`), so rollback restores the unit
    // definition and enablement WITHOUT stopping/restarting or resurrecting the
    // operator's shutdown (Round 42 P2-2).
    let preserve_observed_shutdown = std::cell::Cell::new(false);

    let restore_unit = |stage: InstallRollbackStage| -> Vec<String> {
        let _suppress = crate::process::enter_rollback_cancel_suppress();
        let activation_attempted = stage != InstallRollbackStage::BeforeEnable;
        let mut preserving_shutdown = preserve_observed_shutdown.get();
        let mut errs = Vec::new();
        let mut stop_disable_confirmed = true;
        let mut primary_restored_ok = false;
        let mut need_contain_rejected = false;
        let mut contain_disable = false;
        // Re-verify BOTH systemd provenance AND BOTH primary + legacy local
        // file identities (checking local IDs AFTER blocking `systemctl show`!)
        // before sending ANY mutating recovery command.
        let mut ownership_ok = true;
        let mut confirmed_ownership_lost = false;
        let mut rollback_confirmed_stopped = false;
        match systemd_unit_state(&label, false) {
            Ok(st) => {
                rollback_confirmed_stopped = st.is_confirmed_stopped();
                // Recognize an operator-initiated shutdown (`deactivating`)
                // observed during rollback inspection across ALL stages (including
                // failed/timed-out `enable` AND post-activation verification) so
                // rollback never issues a blocking `stop` or restarts the
                // shutting-down service while `fail_with_rollback_extra` still
                // retains the dirty `AfterActivate` classification (Round 43 P2-4,
                // Round 45 P2-2).
                if st.active_state == "deactivating" {
                    preserving_shutdown = true;
                    preserve_observed_shutdown.set(true);
                }
                match classify_systemd_provenance(&st, &rollback_allowed) {
                    SystemdProvenance::Foreign(fp) => {
                        ownership_ok = false;
                        confirmed_ownership_lost = true;
                        stop_disable_confirmed = false;
                        errs.push(format!(
                            "refused to stop/disable/restore {label} during install rollback because systemd now resolves external FragmentPath '{fp}'"
                        ));
                    }
                    SystemdProvenance::Owned | SystemdProvenance::InactiveUnowned => {
                        if let Err(e) = check_rollback_local_ids() {
                            ownership_ok = false;
                            confirmed_ownership_lost = true;
                            stop_disable_confirmed = false;
                            errs.push(format!(
                                "refused to stop/disable/restore {label} during install rollback: {e}"
                            ));
                        }
                    }
                }
            }
            Err(e) => {
                ownership_ok = false;
                stop_disable_confirmed = false;
                errs.push(format!(
                    "refused to stop/disable/restore {label} during install rollback because ownership inspection failed: {e}"
                ));
                if restart_previous_on_failure
                    && (activation_attempted || was_enabled || was_active_before)
                {
                    need_contain_rejected = true;
                    contain_disable = was_enabled || activation_attempted;
                }
            }
        }
        // Restore enablement and liveness independently (P2-7):
        // - Originally disabled: `disable --now` and verify disabled + stopped.
        // - Originally enabled AND (transactional OR originally inactive/uncertain):
        //   `stop` and verify stopped (preserving enablement so an originally
        //   inactive service is never left running after a failed `enable --now`).
        if ownership_ok && activation_attempted && !was_enabled {
            // When preserving an in-progress shutdown (`deactivating`), undo
            // `enable` via `disable` WITHOUT `--now` so rollback never issues
            // a blocking stop job or fails unit restoration while shutdown is
            // still completing (Round 43 P2-3).
            let mut disable_cmd = std::process::Command::new("systemctl");
            let disable_desc = if preserving_shutdown {
                disable_cmd.args(["--user", "disable", &label]);
                "systemctl --user disable"
            } else {
                disable_cmd.args(["--user", "disable", "--now", &label]);
                "systemctl --user disable --now"
            };
            let disable_label = if preserving_shutdown {
                "disable"
            } else {
                "disable --now"
            };
            match run_service_cmd(&mut disable_cmd, false, disable_desc) {
                Ok(out) => match systemd_unit_state(&label, false) {
                    Ok(st) => {
                        rollback_confirmed_stopped = st.is_confirmed_stopped();
                        if let SystemdProvenance::Foreign(fp) =
                            classify_systemd_provenance(&st, &rollback_allowed)
                        {
                            ownership_ok = false;
                            confirmed_ownership_lost = true;
                            stop_disable_confirmed = false;
                            errs.push(format!(
                                "stopped install rollback after {disable_label} because systemd now resolves external FragmentPath '{fp}'"
                            ));
                        } else if let Err(e) = check_rollback_local_ids() {
                            ownership_ok = false;
                            confirmed_ownership_lost = true;
                            stop_disable_confirmed = false;
                            errs.push(format!(
                                "stopped install rollback after {disable_label}: {e}"
                            ));
                        } else if !st.is_confirmed_disabled()
                            || (!preserving_shutdown && !st.is_confirmed_stopped())
                        {
                            stop_disable_confirmed = false;
                            if out.status.success() {
                                errs.push(format!(
                                    "unit remained {}/{} (MainPID {}, ControlGroup {:?}, TasksCurrent {:?}) after {disable_label}",
                                    st.unit_file_state,
                                    st.active_state,
                                    st.main_pid,
                                    st.control_group,
                                    st.tasks_current
                                ));
                            } else {
                                errs.push(format!(
                                    "{disable_label} returned exit {:?} and unit remains {}/{} (MainPID {})",
                                    out.status.code(),
                                    st.unit_file_state,
                                    st.active_state,
                                    st.main_pid
                                ));
                            }
                        }
                    }
                    Err(e) => {
                        ownership_ok = false;
                        stop_disable_confirmed = false;
                        errs.push(format!(
                            "state verification after {disable_label} failed (exit {:?}): {e}",
                            out.status.code()
                        ));
                    }
                },
                Err(e) => {
                    stop_disable_confirmed = false;
                    errs.push(format!("{disable_label} failed: {e}"));
                }
            }
            if restart_previous_on_failure && !stop_disable_confirmed && !confirmed_ownership_lost {
                // Unit survived `disable --now` or post-command inspection failed
                // transiently without confirmed ownership loss; invoke the
                // guarded containment helper (which independently re-verifies
                // ownership before stopping/disabling) (Round 28 P2-2).
                need_contain_rejected = true;
                contain_disable = true;
            }
        } else if ownership_ok
            && activation_attempted
            && !preserving_shutdown
            && (!restart_previous_on_failure || !was_active_before)
        {
            let mut stop_cmd = std::process::Command::new("systemctl");
            stop_cmd.args(["--user", "stop", &label]);
            match run_service_cmd(&mut stop_cmd, false, "systemctl --user stop") {
                Ok(_) => match systemd_unit_state(&label, false) {
                    Ok(st) => {
                        rollback_confirmed_stopped = st.is_confirmed_stopped();
                        if let SystemdProvenance::Foreign(fp) =
                            classify_systemd_provenance(&st, &rollback_allowed)
                        {
                            ownership_ok = false;
                            confirmed_ownership_lost = true;
                            stop_disable_confirmed = false;
                            errs.push(format!(
                                "stopped install rollback after stop because systemd now resolves external FragmentPath '{fp}'"
                            ));
                        } else if let Err(e) = check_rollback_local_ids() {
                            ownership_ok = false;
                            confirmed_ownership_lost = true;
                            stop_disable_confirmed = false;
                            errs.push(format!("stopped install rollback after stop: {e}"));
                        } else if !st.is_confirmed_stopped() {
                            stop_disable_confirmed = false;
                            errs.push(format!(
                                "unit remained active ({}, MainPID {}, ControlGroup {:?}, TasksCurrent {:?}) after rollback stop",
                                st.active_state, st.main_pid, st.control_group, st.tasks_current
                            ));
                        }
                    }
                    Err(e) => {
                        ownership_ok = false;
                        stop_disable_confirmed = false;
                        errs.push(format!("state verification after stop failed: {e}"));
                    }
                },
                Err(e) => {
                    stop_disable_confirmed = false;
                    errs.push(format!("stop after failed activation failed: {e}"));
                }
            }
            if restart_previous_on_failure && !stop_disable_confirmed && !confirmed_ownership_lost {
                need_contain_rejected = true;
                contain_disable = true;
            }
        }

        // Only restore/remove files and issue `daemon-reload` when BOTH
        // ownership verification AND post-disable/stop confirmation succeeded.
        let mut restored_file_and_reload_ok = false;
        if ownership_ok
            && stop_disable_confirmed
            && (!activation_attempted || restart_previous_on_failure || preserving_shutdown)
        {
            // Track confirmed on-disk publication/removal independently from
            // post-mutation durability errors so a healthy restored service
            // still runs `daemon-reload` and guarded safety verification before
            // deciding whether containment is necessary (Round 38 P2-2).
            let mut file_published_ok = true;
            match &previous_unit {
                Some((bytes, mode, _)) => {
                    let revert_dest = created_identity
                        .map(|id| ExpectedDestIdentity::MustMatch(id, unit_bytes.as_slice()))
                        .unwrap_or(ExpectedDestIdentity::MustBeAbsent);
                    match write_file_atomic_checked_no_follow_with_mode(
                        &unit_path,
                        bytes,
                        Some(*mode),
                        revert_dest,
                    ) {
                        Ok(reverted_id) => {
                            current_owned_id.set(reverted_id);
                            *current_owned_bytes.borrow_mut() = Some(bytes.clone());
                            primary_restored_ok = true;
                        }
                        Err(e) => {
                            if let Some(pm) = partial_publish_mismatch(&e) {
                                if pm.published_cleanly_before_finalization_failure
                                    && pm.staged_still_at_dest.is_some()
                                {
                                    // Restoration published `bytes` cleanly before
                                    // finalization failed: update tracked ownership,
                                    // mark primary restored, remove any leftover
                                    // staging link, and STILL run `daemon-reload` +
                                    // guarded safety verification while keeping the
                                    // durability error in `errs` (Round 37 P2-4,
                                    // Round 38 P2-2).
                                    let staged_id = pm.staged_still_at_dest;
                                    current_owned_id.set(staged_id);
                                    *current_owned_bytes.borrow_mut() = Some(bytes.clone());
                                    primary_restored_ok = true;
                                    if let (Some(ref staging_path), Some(sid)) =
                                        (&pm.leftover_staging_path, staged_id)
                                    {
                                        if let Err(se) = remove_regular_file_if_owned(
                                            staging_path,
                                            "systemd unit staging file",
                                            sid,
                                            bytes,
                                        ) {
                                            errs.push(format!(
                                                "remove rollback unit staging file failed: {se}"
                                            ));
                                        }
                                    }
                                } else {
                                    file_published_ok = false;
                                }
                            } else {
                                file_published_ok = false;
                            }
                            errs.push(format!("restore previous unit failed: {e}"));
                        }
                    }
                }
                None => {
                    if preserving_shutdown
                        && !rollback_confirmed_stopped
                        && (pre_install_legacy.is_none()
                            || stage == InstallRollbackStage::AfterActivate)
                    {
                        // Require confirmed inactivity before removing a newly
                        // created first-install (or post-activation) unit while
                        // shutdown is completing, keeping the ownership receipt
                        // intact for outer rollback or manual cleanup (Round 49 P3-4).
                        file_published_ok = false;
                        errs.push(format!(
                            "deferred removal of newly created systemd unit {} while shutdown completes; unit disabled and ownership receipt preserved",
                            unit_path.display()
                        ));
                    } else if let Some(expected_id) = created_identity {
                        match remove_regular_file_if_owned(
                            &unit_path,
                            "partial systemd unit",
                            expected_id,
                            &unit_bytes,
                        ) {
                            Ok(true) => {
                                current_owned_id.set(None);
                                *current_owned_bytes.borrow_mut() = None;
                            }
                            Ok(false) => {
                                file_published_ok = false;
                                errs.push(format!(
                                    "partial systemd unit {} disappeared externally during rollback",
                                    unit_path.display()
                                ));
                            }
                            Err(e) => {
                                if is_post_removal_finalization_error(&e) {
                                    // Partial unit was removed from disk before
                                    // post-removal finalization failed: clear the
                                    // receipt and STILL run `daemon-reload` +
                                    // guarded verification while keeping the
                                    // durability error in `errs` (Round 37 P2-4,
                                    // Round 38 P2-2).
                                    current_owned_id.set(None);
                                    *current_owned_bytes.borrow_mut() = None;
                                } else {
                                    file_published_ok = false;
                                }
                                errs.push(format!("remove partial unit failed: {e}"));
                            }
                        }
                    } else {
                        file_published_ok = false;
                        errs.push(format!(
                            "preserved {} because created file identity was unavailable",
                            unit_path.display()
                        ));
                    }
                }
            }
            if file_published_ok {
                let mut reload_cmd = std::process::Command::new("systemctl");
                reload_cmd.args(["--user", "daemon-reload"]);
                let reload_ok =
                    match run_service_cmd(&mut reload_cmd, false, "systemctl --user daemon-reload")
                    {
                        Ok(out) if out.status.success() => true,
                        Ok(_) => {
                            errs.push("daemon-reload after rollback returned non-zero".into());
                            false
                        }
                        Err(e) => {
                            errs.push(format!("daemon-reload after rollback failed: {e}"));
                            false
                        }
                    };
                restored_file_and_reload_ok = reload_ok;
            }
        }
        // In standalone mode, if the service was originally `enabled-runtime`,
        // restore and confirm exact runtime-only enablement (removing any
        // persistent `enabled` symlink created by a failed `enable`) (P2-4).
        // Transactional installs defer enablement restoration to the
        // configuration-aware outer rollback even when shutdown is observed so
        // `systemctl enable --runtime` can never bypass the config reactivation
        // gate (Round 53 P2-5).
        let mut enablement_restored_ok = true;
        if ownership_ok
            && restored_file_and_reload_ok
            && activation_attempted
            && restart_previous_on_failure
            && orig_unit_file_state == "enabled-runtime"
        {
            let mut restored_trusted = Vec::new();
            let mut restored_expected_bytes = Vec::new();
            if let Some(id) = current_owned_id.get() {
                restored_trusted.push((unit_path.clone(), id));
            }
            if let Some((prev_bytes, _, _)) = &previous_unit {
                restored_expected_bytes.push((unit_path.clone(), prev_bytes.clone()));
            }
            if let Some((ref lp, lid, ref lbytes)) = pre_install_legacy {
                restored_trusted.push((lp.clone(), lid));
                restored_expected_bytes.push((lp.clone(), lbytes.clone()));
            }
            match restore_systemd_enablement(
                &label,
                "enabled-runtime",
                &rollback_allowed,
                &restored_trusted,
                &restored_expected_bytes,
                None,
                true,
            ) {
                Err(err) => {
                    if is_shutdown_in_progress_error(&err) {
                        preserving_shutdown = true;
                        preserve_observed_shutdown.set(true);
                    }
                    enablement_restored_ok = false;
                    errs.push(format!(
                        "restore enabled-runtime after rollback failed: {err}"
                    ));
                }
                Ok(en_deact) => {
                    if en_deact {
                        preserving_shutdown = true;
                        preserve_observed_shutdown.set(true);
                    }
                    if !was_active_before && !preserving_shutdown {
                        match systemd_unit_state(&label, false) {
                            Ok(st) if st.is_confirmed_stopped() => {}
                            Ok(st) if st.active_state == "deactivating" => {
                                preserving_shutdown = true;
                                preserve_observed_shutdown.set(true);
                            }
                            Ok(st) => {
                                enablement_restored_ok = false;
                                errs.push(format!(
                                    "unit was not confirmed stopped after restoring enabled-runtime (state: {}, MainPID {})",
                                    st.active_state, st.main_pid
                                ));
                            }
                            Err(e) => {
                                enablement_restored_ok = false;
                                errs.push(format!(
                                    "state verification after restoring enabled-runtime failed: {e}"
                                ));
                            }
                        }
                    }
                }
            }
        }
        let standalone_should_restart_prev = activation_attempted
            && restart_previous_on_failure
            && was_active_before
            && !preserving_shutdown;
        if ownership_ok && standalone_should_restart_prev {
            if !restored_file_and_reload_ok || !enablement_restored_ok {
                if stage == InstallRollbackStage::AfterActivate || was_enabled {
                    need_contain_rejected = true;
                    if was_enabled {
                        contain_disable = true;
                    }
                }
            } else {
                // Select the verified original unit from either the primary or
                // legacy-only location so an originally active legacy-only service
                // is also recovered after removing a failed primary unit (Round 22 P2-4).
                let restored_target: Option<(&PathBuf, &[u8])> =
                    if let Some((prev_bytes, _, _)) = &previous_unit {
                        Some((&unit_path, prev_bytes.as_slice()))
                    } else if let Some((ref lp, _, ref lbytes)) = pre_install_legacy {
                        Some((lp, lbytes.as_slice()))
                    } else {
                        None
                    };
                if let Some((target_path, target_bytes)) = restored_target {
                    let mut restored_trusted = Vec::new();
                    let mut restored_expected_bytes = Vec::new();
                    if let Some((prev_bytes, _, _)) = &previous_unit {
                        if let Some(id) = current_owned_id.get() {
                            restored_trusted.push((unit_path.clone(), id));
                        }
                        restored_expected_bytes.push((unit_path.clone(), prev_bytes.clone()));
                    }
                    if let Some((ref lp, lid, ref lbytes)) = pre_install_legacy {
                        restored_trusted.push((lp.clone(), lid));
                        restored_expected_bytes.push((lp.clone(), lbytes.clone()));
                    }
                    // Verify provenance, surviving drop-ins, effective command
                    // (structured `busctl` proof), AND post-`busctl` full local
                    // unit set + exact bytes before standalone rollback restart so
                    // a rejected drop-in or definition is NEVER restarted (P1-1),
                    // AND preserve any operator-initiated shutdown (`deactivating`)
                    // observed at either `post_reload_st` or post-`busctl`
                    // `verified_pre_restart` without calling `restart` (Round 44 P2-2).
                    let pre_restart_res: Result<(Vec<String>, bool, String)> = (|| {
                        let post_reload_st = verify_owned_systemd_and_local_ids(
                            &label,
                            &rollback_allowed,
                            &restored_trusted,
                            false,
                            "standalone rollback restart",
                        )?;
                        let mut saw_deactivating = post_reload_st.active_state == "deactivating";
                        if saw_deactivating {
                            preserve_observed_shutdown.set(true);
                        }
                        if !matches!(
                            classify_systemd_provenance(&post_reload_st, &rollback_allowed),
                            SystemdProvenance::Owned
                        ) {
                            anyhow::bail!(
                                "systemd does not resolve restored unit {label} from owned unit path"
                            );
                        }
                        if !post_reload_st.fragment_path.as_deref().is_some_and(|fp| {
                            same_existing_service_file_no_follow(Path::new(fp), target_path)
                        }) {
                            anyhow::bail!(
                                "systemd resolved restored unit {label} to '{:?}' instead of expected '{}'",
                                post_reload_st.fragment_path,
                                target_path.display()
                            );
                        }
                        let prev_expected_args =
                            extract_systemd_unit_exec_start_args_standalone(target_bytes)
                                .ok_or_else(|| {
                                    anyhow::anyhow!(
                                        "could not parse expected ExecStart from previous unit before rollback restart"
                                    )
                                })?;
                        let verified_pre_restart = verify_effective_systemd_command(
                            &label,
                            &post_reload_st,
                            target_path,
                            target_bytes,
                            &prev_expected_args,
                            true,
                            false,
                            false,
                        )?;
                        if verified_pre_restart.active_state == "deactivating" {
                            saw_deactivating = true;
                            preserve_observed_shutdown.set(true);
                        }
                        verify_systemd_files_intact(
                            &label,
                            &restored_trusted,
                            &restored_expected_bytes,
                            "standalone rollback restart",
                        )?;
                        Ok((
                            prev_expected_args,
                            saw_deactivating,
                            verified_pre_restart.unit_file_state,
                        ))
                    })(
                    );
                    match pre_restart_res {
                        Err(e) => {
                            if is_shutdown_in_progress_error(&e) {
                                preserve_observed_shutdown.set(true);
                            }
                            errs.push(format!(
                                "refused to restart previous unit {label} after rollback: {e}"
                            ));
                            if stage == InstallRollbackStage::AfterActivate
                                || was_enabled
                                || was_active_before
                            {
                                // Contain the rejected unit whenever activation ran,
                                // the unit remains enabled, OR it was previously active
                                // (including active-but-disabled services!) while
                                // ownership remains verified (Round 26 P2-3, Round 29
                                // P2-1, Round 31 P2-3).
                                need_contain_rejected = true;
                                if was_enabled {
                                    contain_disable = true;
                                }
                            }
                        }
                        Ok((_prev_expected_args, true, verified_ufs)) => {
                            preserve_observed_shutdown.set(true);
                            if (!orig_unit_file_state.is_empty()
                                && verified_ufs != orig_unit_file_state)
                                || (orig_unit_file_state.is_empty()
                                    && matches!(
                                        verified_ufs.as_str(),
                                        "enabled" | "enabled-runtime"
                                    ))
                            {
                                errs.push(format!(
                                    "restored unit {label} enablement drifted during shutdown-preserving rollback verification (expected '{}', got '{}')",
                                    orig_unit_file_state,
                                    verified_ufs
                                ));
                            }
                        }
                        Ok((prev_expected_args, false, _)) => {
                            let mut restart_cmd = std::process::Command::new("systemctl");
                            restart_cmd.args(["--user", "restart", &label]);
                            let rb_restart_err: Option<String> = match run_service_cmd(
                                &mut restart_cmd,
                                false,
                                "systemctl --user restart",
                            ) {
                                Ok(out) if out.status.success() => None,
                                Ok(out) => Some(format!(
                                    "restart previous unit after rollback exited {:?}",
                                    out.status.code()
                                )),
                                Err(e) => Some(format!(
                                    "restart previous unit after rollback failed: {e}"
                                )),
                            };
                            match systemd_unit_state(&label, false) {
                                Err(e) => {
                                    if let Some(re) = rb_restart_err {
                                        errs.push(re);
                                    }
                                    errs.push(format!(
                                        "state verification after restarting previous unit failed: {e}"
                                    ));
                                    // Transient `systemctl show` failure after rollback restart
                                    // cannot confirm safe post-restart state regardless of
                                    // stage or enablement (including active-but-disabled
                                    // services where rollback ran `restart`!); invoke guarded
                                    // containment (which re-establishes ownership independently
                                    // before stopping/disabling) (Round 28 P2-2, Round 30 P2-2,
                                    // Round 31 P2-3).
                                    need_contain_rejected = true;
                                    if was_enabled {
                                        contain_disable = true;
                                    }
                                }
                                Ok(post_st) => {
                                    match classify_systemd_provenance(&post_st, &rollback_allowed) {
                                        SystemdProvenance::Foreign(fp) => {
                                            if let Some(re) = rb_restart_err {
                                                errs.push(re);
                                            }
                                            errs.push(format!(
                                            "restored unit {label} lost owned FragmentPath after rollback restart ('{fp}')"
                                        ));
                                        }
                                        SystemdProvenance::InactiveUnowned => {
                                            if let Err(fe) = verify_systemd_files_intact(
                                                &label,
                                                &restored_trusted,
                                                &restored_expected_bytes,
                                                "post standalone rollback restart",
                                            ) {
                                                if let Some(re) = rb_restart_err {
                                                    errs.push(re);
                                                }
                                                errs.push(format!(
                                                "restored unit {label} failed integrity check after rollback restart: {fe}"
                                            ));
                                            } else if let Some(re) = rb_restart_err {
                                                errs.push(re);
                                            } else {
                                                errs.push(format!(
                                                "restored unit {label} lost owned FragmentPath after rollback restart ({:?})",
                                                post_st.fragment_path
                                            ));
                                            }
                                        }
                                        SystemdProvenance::Owned => {
                                            if post_st.active_state == "deactivating" {
                                                preserve_observed_shutdown.set(true);
                                            }
                                            // Repeat trusted-inode, exact-byte, drop-in,
                                            // and effective-command checks AFTER
                                            // standalone rollback restart so same-path
                                            // replacements or late drop-ins during
                                            // restart are caught (Round 26 P2-4).
                                            if let Err(fe) = verify_systemd_files_intact(
                                                &label,
                                                &restored_trusted,
                                                &restored_expected_bytes,
                                                "post standalone rollback restart",
                                            ) {
                                                if let Some(re) = rb_restart_err {
                                                    errs.push(re);
                                                }
                                                errs.push(format!(
                                                "restored unit {label} failed integrity check after rollback restart: {fe}"
                                            ));
                                            } else {
                                                let rb_restart_unproven = rb_restart_err.is_some()
                                                    || post_st.active_state != "active"
                                                    || post_st.main_pid == 0;
                                                let rb_issue: Option<String> = if let Some(re) =
                                                    rb_restart_err
                                                {
                                                    Some(re)
                                                } else if post_st.active_state != "active"
                                                    || post_st.main_pid == 0
                                                {
                                                    Some(format!(
                                                        "restart previous unit after rollback did not leave {label} active (state: {}, MainPID {})",
                                                        post_st.active_state, post_st.main_pid
                                                    ))
                                                } else if (!orig_unit_file_state.is_empty()
                                                    && post_st.unit_file_state
                                                        != orig_unit_file_state)
                                                    || (orig_unit_file_state.is_empty()
                                                        && post_st.is_enabled())
                                                {
                                                    Some(format!(
                                                        "restored unit {label} enablement drifted after rollback restart (expected '{}', got '{}')",
                                                        orig_unit_file_state,
                                                        post_st.unit_file_state
                                                    ))
                                                } else {
                                                    None
                                                };
                                                if rb_issue.is_none()
                                                    || !post_st.is_confirmed_stopped()
                                                    || post_st.is_enabled()
                                                {
                                                    match verify_effective_systemd_command(
                                                        &label,
                                                        &post_st,
                                                        target_path,
                                                        target_bytes,
                                                        &prev_expected_args,
                                                        true,
                                                        false,
                                                        false,
                                                    ) {
                                                        Err(ve) => {
                                                            if is_shutdown_in_progress_error(&ve) {
                                                                preserve_observed_shutdown
                                                                    .set(true);
                                                            }
                                                            if let Some(msg) = rb_issue {
                                                                errs.push(msg);
                                                            }
                                                            errs.push(format!(
                                                            "post-rollback restart effective-command verification failed for {label}: {ve}"
                                                        ));
                                                            need_contain_rejected = true;
                                                            contain_disable = true;
                                                        }
                                                        Ok(verified_st) => {
                                                            if verified_st.active_state
                                                                == "deactivating"
                                                            {
                                                                preserve_observed_shutdown
                                                                    .set(true);
                                                            }
                                                            if !matches!(
                                                            classify_systemd_provenance(
                                                                &verified_st,
                                                                &rollback_allowed
                                                            ),
                                                            SystemdProvenance::Owned
                                                        ) || !verified_st
                                                            .fragment_path
                                                            .as_deref()
                                                            .is_some_and(|fp| {
                                                                same_existing_service_file_no_follow(
                                                                    Path::new(fp),
                                                                    target_path,
                                                                )
                                                            })
                                                        {
                                                            if let Some(msg) = rb_issue {
                                                                errs.push(msg);
                                                            }
                                                            errs.push(format!(
                                                                "restored unit {label} lost owned FragmentPath during post-rollback restart verification ({:?})",
                                                                verified_st.fragment_path
                                                            ));
                                                        } else if let Err(fe) =
                                                            verify_systemd_files_intact(
                                                                &label,
                                                                &restored_trusted,
                                                                &restored_expected_bytes,
                                                                "accept standalone rollback restart",
                                                            )
                                                        {
                                                            if let Some(msg) = rb_issue {
                                                                errs.push(msg);
                                                            }
                                                            errs.push(format!(
                                                                "restored unit {label} failed final integrity check after rollback restart: {fe}"
                                                            ));
                                                        } else if let Some(msg) = rb_issue {
                                                            errs.push(msg);
                                                            // If activation ran (`AfterActivate`)
                                                            // and rollback restart failed (or did
                                                            // not prove the previous process
                                                            // started), the rejected process may
                                                            // still be running even though the
                                                            // reloaded definition matched; contain
                                                            // it while ownership remains verified
                                                            // (Round 27 P2-1).
                                                            if stage
                                                                == InstallRollbackStage::AfterActivate
                                                                && (rb_restart_unproven
                                                                    || verified_st.active_state
                                                                        != "active"
                                                                    || verified_st.main_pid == 0)
                                                            {
                                                                need_contain_rejected = true;
                                                            }
                                                        } else if verified_st.active_state
                                                            != "active"
                                                            || verified_st.main_pid == 0
                                                        {
                                                            errs.push(format!(
                                                                "restart previous unit after rollback did not stay active after final verification (state: {}, MainPID {})",
                                                                verified_st.active_state,
                                                                verified_st.main_pid
                                                            ));
                                                            if stage
                                                                == InstallRollbackStage::AfterActivate
                                                            {
                                                                need_contain_rejected = true;
                                                            }
                                                        } else if (!orig_unit_file_state.is_empty()
                                                            && verified_st.unit_file_state
                                                                != orig_unit_file_state)
                                                            || (orig_unit_file_state.is_empty()
                                                                && verified_st.is_enabled())
                                                        {
                                                            errs.push(format!(
                                                                "restored unit {label} enablement drifted after final rollback restart verification (expected '{}', got '{}')",
                                                                orig_unit_file_state,
                                                                verified_st.unit_file_state
                                                            ));
                                                        }
                                                        }
                                                    }
                                                } else if let Some(msg) = rb_issue {
                                                    errs.push(msg);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else if stage == InstallRollbackStage::AfterActivate
                    || was_enabled
                    || was_active_before
                {
                    need_contain_rejected = true;
                    if was_enabled {
                        contain_disable = true;
                    }
                }
            }
        } else if ownership_ok
            && ((restart_previous_on_failure && (was_enabled || was_active_before))
                || (!restart_previous_on_failure
                    && (!activation_attempted || preserving_shutdown)
                    && (was_enabled || was_active_before)))
        {
            // Verify restored enabled/active definitions before accepting rollback:
            // - Standalone mode (`restart_previous_on_failure && (was_enabled || was_active_before)`):
            //   verify & contain (disabling when enabled) if unsafe (Round 27 P2-2,
            //   Round 28 P2-3, Round 31 P2-3).
            // - Transactional `BeforeEnable` on an active/enabled unit: require
            //   restored safety verification BEFORE classifying the rollback as
            //   `ServiceInstallCleanError` so newly introduced unsafe drop-ins/hooks/env
            //   trigger outer `restore_service` (Round 29 P2-2).
            if !restored_file_and_reload_ok || !enablement_restored_ok {
                if restart_previous_on_failure {
                    need_contain_rejected = true;
                    if was_enabled {
                        contain_disable = true;
                    }
                } else {
                    errs.push(format!(
                        "restored unit {label} could not be reloaded cleanly before verifying safety"
                    ));
                }
            } else {
                let restored_target: Option<(&PathBuf, &[u8])> =
                    if let Some((prev_bytes, _, _)) = &previous_unit {
                        Some((&unit_path, prev_bytes.as_slice()))
                    } else if let Some((ref lp, _, ref lbytes)) = pre_install_legacy {
                        Some((lp, lbytes.as_slice()))
                    } else {
                        None
                    };
                if let Some((target_path, target_bytes)) = restored_target {
                    let mut restored_trusted = Vec::new();
                    let mut restored_expected_bytes = Vec::new();
                    if let Some((prev_bytes, _, _)) = &previous_unit {
                        if let Some(id) = current_owned_id.get() {
                            restored_trusted.push((unit_path.clone(), id));
                        }
                        restored_expected_bytes.push((unit_path.clone(), prev_bytes.clone()));
                    }
                    if let Some((ref lp, lid, ref lbytes)) = pre_install_legacy {
                        restored_trusted.push((lp.clone(), lid));
                        restored_expected_bytes.push((lp.clone(), lbytes.clone()));
                    }
                    let enabled_verify_res: Result<String> = (|| {
                        let post_reload_st = verify_owned_systemd_and_local_ids(
                            &label,
                            &rollback_allowed,
                            &restored_trusted,
                            false,
                            "rollback restored-unit safety check",
                        )?;
                        // Record shutdown immediately upon observation BEFORE any
                        // subsequent fallible call (`busctl` / integrity check) so
                        // a transient verification error can never lose the
                        // shutdown marker and allow outer rollback to resurrect the
                        // stopped service (Round 46 P2-1).
                        if post_reload_st.active_state == "deactivating" {
                            preserve_observed_shutdown.set(true);
                        }
                        if !matches!(
                            classify_systemd_provenance(&post_reload_st, &rollback_allowed),
                            SystemdProvenance::Owned
                        ) {
                            anyhow::bail!(
                                "systemd does not resolve restored unit {label} from owned unit path"
                            );
                        }
                        if !post_reload_st.fragment_path.as_deref().is_some_and(|fp| {
                            same_existing_service_file_no_follow(Path::new(fp), target_path)
                        }) {
                            anyhow::bail!(
                                "systemd resolved restored unit {label} to '{:?}' instead of expected '{}'",
                                post_reload_st.fragment_path,
                                target_path.display()
                            );
                        }
                        let prev_expected_args =
                            extract_systemd_unit_exec_start_args_standalone(target_bytes)
                                .ok_or_else(|| {
                                    anyhow::anyhow!(
                                        "could not parse expected ExecStart from restored unit"
                                    )
                                })?;
                        let verified_st = verify_effective_systemd_command(
                            &label,
                            &post_reload_st,
                            target_path,
                            target_bytes,
                            &prev_expected_args,
                            true,
                            false,
                            false,
                        )?;
                        if verified_st.active_state == "deactivating" {
                            preserve_observed_shutdown.set(true);
                        }
                        verify_systemd_files_intact(
                            &label,
                            &restored_trusted,
                            &restored_expected_bytes,
                            "rollback restored-unit safety check",
                        )?;
                        Ok(verified_st.unit_file_state)
                    })();
                    match enabled_verify_res {
                        Err(e) => {
                            if is_shutdown_in_progress_error(&e) {
                                preserve_observed_shutdown.set(true);
                            }
                            errs.push(format!(
                                "refused to leave restored unit {label} enabled/active after rollback: {e}"
                            ));
                            if restart_previous_on_failure {
                                need_contain_rejected = true;
                                if was_enabled {
                                    contain_disable = true;
                                }
                            }
                        }
                        Ok(verified_ufs) => {
                            // Verify original enablement before allowing clean
                            // rollback classification so enablement drift (e.g.
                            // enabled -> disabled) forces outer setup rollback
                            // to restore enablement (Round 45 P2-3).
                            if (!orig_unit_file_state.is_empty()
                                && verified_ufs != orig_unit_file_state)
                                || (orig_unit_file_state.is_empty()
                                    && matches!(
                                        verified_ufs.as_str(),
                                        "enabled" | "enabled-runtime"
                                    ))
                            {
                                errs.push(format!(
                                    "restored unit {label} enablement drifted during rollback verification (expected '{}', got '{}')",
                                    orig_unit_file_state, verified_ufs
                                ));
                                if restart_previous_on_failure {
                                    need_contain_rejected = true;
                                    if was_enabled {
                                        contain_disable = true;
                                    }
                                }
                            }
                        }
                    }
                } else if restart_previous_on_failure {
                    need_contain_rejected = true;
                    if was_enabled {
                        contain_disable = true;
                    }
                } else {
                    errs.push(format!(
                        "restored unit {label} target definition unavailable for safety verification"
                    ));
                }
            }
        }

        // Contain a rejected standalone activation or unverified enabled unit
        // whenever rollback could not safely verify/restart the previous
        // service (Round 26 P2-3, Round 27 P2-1/P2-2).
        if need_contain_rejected {
            let mut contain_trusted = Vec::new();
            let mut contain_expected_bytes = Vec::new();
            if primary_restored_ok {
                if let Some(id) = current_owned_id.get() {
                    contain_trusted.push((unit_path.clone(), id));
                }
                if let Some((ref prev_bytes, _, _)) = previous_unit {
                    contain_expected_bytes.push((unit_path.clone(), prev_bytes.clone()));
                }
            } else if let Some(id) = current_owned_id.get() {
                contain_trusted.push((unit_path.clone(), id));
                if let Some(ref cur_bytes) = *current_owned_bytes.borrow() {
                    contain_expected_bytes.push((unit_path.clone(), cur_bytes.clone()));
                }
            }
            if let Some((ref lp, lid, ref lbytes)) = pre_install_legacy {
                contain_trusted.push((lp.clone(), lid));
                contain_expected_bytes.push((lp.clone(), lbytes.clone()));
            }
            contain_systemd_rejected_unit(
                &label,
                &rollback_allowed,
                &contain_trusted,
                &contain_expected_bytes,
                contain_disable,
                preserve_observed_shutdown.get(),
                &mut errs,
            );
        }

        // Standalone installations have no outer snapshot rollback: whenever an
        // overwritten original primary unit is NOT verified intact back on disk
        // at the end of rollback (e.g., ownership inspection failed, foreign
        // takeover occurred, write was skipped/failed, or post-restore tampering
        // occurred), preserve its exact bytes in a recovery backup (Round 26 P2-6).
        if restart_previous_on_failure {
            if let Some((ref prev_bytes, _, _)) = previous_unit {
                let restored_intact = primary_restored_ok
                    && current_owned_id.get().is_some_and(|expected_id| {
                        read_regular_file_bounded_no_follow_with_id(
                            &unit_path,
                            "restored primary systemd unit",
                        )
                        .ok()
                        .flatten()
                        .is_some_and(|(disk_bytes, _, disk_id)| {
                            disk_id == expected_id && disk_bytes == *prev_bytes
                        })
                    });
                if !restored_intact {
                    match write_unique_quarantine_backup_with_fallback(&unit_path, prev_bytes) {
                        Ok(bp) => errs.push(format!(
                            "original primary unit backup saved to {}",
                            bp.display()
                        )),
                        Err(be) => errs.push(format!(
                            "also failed to write original primary unit recovery backup: {be}"
                        )),
                    }
                }
            }
        }
        errs
    };

    let fail_with_rollback_extra =
        |msg: String, stage: InstallRollbackStage, mut extra_errs: Vec<String>| -> anyhow::Error {
            let mut errs = restore_unit(stage);
            errs.append(&mut extra_errs);
            let activation_attempted = stage != InstallRollbackStage::BeforeEnable;
            let preserving_shutdown = preserve_observed_shutdown.get();
            let live_id = current_owned_id.get();
            let live_bytes = current_owned_bytes.borrow().clone();
            let deferred_tx_enablement = !restart_previous_on_failure
                && stage == InstallRollbackStage::AfterEnable
                && orig_unit_file_state == "enabled-runtime";
            let err = if errs.is_empty()
                && (!activation_attempted
                    || (preserving_shutdown
                        && stage != InstallRollbackStage::AfterActivate
                        && !deferred_tx_enablement)
                    || (restart_previous_on_failure
                        && stage == InstallRollbackStage::AfterEnable
                        && !was_active_before))
            {
                if let Some(id) = live_id {
                    anyhow::Error::new(ServiceInstallCleanError(anyhow::Error::new(
                        ServiceInstallPartialError {
                            receipt: ServiceInstallReceipt {
                                unit_path: Some(unit_path.clone()),
                                file_id: Some(id),
                                file_bytes: live_bytes,
                                removed_legacy_path: inherited_removed_legacy.clone(),
                            },
                            source: anyhow::anyhow!("{msg}"),
                        },
                    )))
                } else {
                    anyhow::Error::new(ServiceInstallCleanError(anyhow::anyhow!("{msg}")))
                }
            } else {
                let base = if errs.is_empty() {
                    anyhow::anyhow!("{msg}")
                } else {
                    anyhow::anyhow!("{msg} (service rollback issues: {})", errs.join("; "))
                };
                if let Some(id) = live_id {
                    anyhow::Error::new(ServiceInstallPartialError {
                        receipt: ServiceInstallReceipt {
                            unit_path: Some(unit_path.clone()),
                            file_id: Some(id),
                            file_bytes: live_bytes,
                            removed_legacy_path: inherited_removed_legacy.clone(),
                        },
                        source: base,
                    })
                } else if inherited_removed_legacy.is_some() {
                    anyhow::Error::new(ServiceInstallPartialError {
                        receipt: ServiceInstallReceipt {
                            unit_path: None,
                            file_id: None,
                            file_bytes: None,
                            removed_legacy_path: inherited_removed_legacy.clone(),
                        },
                        source: base,
                    })
                } else {
                    base
                }
            };
            if preserving_shutdown {
                anyhow::Error::new(ServiceShutdownInProgressError(err))
            } else {
                err
            }
        };
    let fail_with_rollback = |msg: String, stage: InstallRollbackStage| -> anyhow::Error {
        fail_with_rollback_extra(msg, stage, Vec::new())
    };

    if let Some((write_err, leftover_staging)) = initial_write_finalization_err {
        let mut extra_errs = Vec::new();
        if let (Some(ref staging_path), Some(id)) = (leftover_staging, created_identity) {
            if let Err(se) = remove_regular_file_if_owned(
                staging_path,
                "systemd unit staging file",
                id,
                &unit_bytes,
            ) {
                extra_errs.push(format!("remove initial unit staging file failed: {se}"));
            }
        }
        return Err(fail_with_rollback_extra(
            format!("{write_err:#}"),
            InstallRollbackStage::BeforeEnable,
            extra_errs,
        ));
    }

    let mut reload_cmd = std::process::Command::new("systemctl");
    reload_cmd.args(["--user", "daemon-reload"]);
    let reload_out = match run_service_cmd(&mut reload_cmd, true, "systemctl --user daemon-reload")
    {
        Ok(o) => o,
        Err(e) => {
            return Err(fail_with_rollback(
                format!("Failed to run systemctl daemon-reload: {e}"),
                InstallRollbackStage::BeforeEnable,
            ))
        }
    };
    if !reload_out.status.success() {
        return Err(fail_with_rollback(
            "systemctl daemon-reload failed".into(),
            InstallRollbackStage::BeforeEnable,
        ));
    }

    let reloaded_state = match systemd_unit_state(&label, true) {
        Ok(st) => st,
        Err(e) => {
            return Err(fail_with_rollback(
                format!("Failed to verify loaded systemd unit FragmentPath: {e}"),
                InstallRollbackStage::BeforeEnable,
            ))
        }
    };
    if reloaded_state.active_state == "deactivating" {
        preserve_observed_shutdown.set(true);
        return Err(fail_with_rollback(
            format!(
                "systemd --user reports {label} entered deactivating (shutting down) after daemon-reload; \
                 aborting installation to preserve shutdown"
            ),
            InstallRollbackStage::BeforeEnable,
        ));
    }
    let post_busctl_reloaded = match verify_effective_systemd_command(
        &label,
        &reloaded_state,
        &unit_path,
        &unit_bytes,
        &expected_args,
        true,
        true,
        true,
    ) {
        Ok(st) => st,
        Err(e) => {
            if is_shutdown_in_progress_error(&e) {
                preserve_observed_shutdown.set(true);
            }
            return Err(fail_with_rollback(
                format!("{e:#}"),
                InstallRollbackStage::BeforeEnable,
            ));
        }
    };
    if post_busctl_reloaded.active_state == "deactivating" {
        preserve_observed_shutdown.set(true);
        return Err(fail_with_rollback(
            format!(
                "systemd --user reports {label} entered deactivating (shutting down) during post-reload verification; \
                 aborting installation to preserve shutdown"
            ),
            InstallRollbackStage::BeforeEnable,
        ));
    }

    let was_active = post_busctl_reloaded.liveness() == ServiceLiveness::Active;

    let verify_unit_bytes_and_ids = |action: &str| -> Result<()> {
        check_rollback_local_ids().with_context(|| {
            format!(
                "refusing to run {action} on {label} because local unit set or contents changed"
            )
        })
    };

    if let Err(e) = verify_unit_bytes_and_ids("enable") {
        return Err(fail_with_rollback(
            format!("refusing to enable {label} before activation: {e}"),
            InstallRollbackStage::BeforeEnable,
        ));
    }
    if let Some(preflight) = before_activation {
        if let Err(e) = preflight() {
            return Err(fail_with_rollback(
                format!("{e:#}"),
                InstallRollbackStage::BeforeEnable,
            ));
        }
    }

    // Separate enablement from activation (P1-1): `systemctl enable` reloads
    // the manager configuration without starting the unit, allowing us to
    // re-verify provenance, effective command, drop-ins, local identities, and
    // exact bytes AFTER enablement's reload immediately before `start` / `try-restart`.
    let mut enable_cmd = std::process::Command::new("systemctl");
    enable_cmd.args(["--user", "enable", &label]);
    let enable_out = match run_service_cmd(&mut enable_cmd, true, "systemctl --user enable") {
        Ok(o) => o,
        Err(e) => {
            return Err(fail_with_rollback(
                format!("Failed to run systemctl enable: {e}"),
                InstallRollbackStage::AfterEnable,
            ))
        }
    };
    if !enable_out.status.success() {
        return Err(fail_with_rollback(
            "systemctl enable failed".into(),
            InstallRollbackStage::AfterEnable,
        ));
    }

    let allowed = [unit_path.clone()];
    let mut trusted = Vec::new();
    if let Some(id) = created_identity {
        trusted.push((unit_path.clone(), id));
    }
    if let Some((ref lp, lid, _)) = pre_install_legacy {
        trusted.push((lp.clone(), lid));
    }
    let pre_activate_state = match verify_owned_systemd_and_local_ids(
        &label,
        &allowed,
        &trusted,
        true,
        "pre-activation",
    ) {
        Ok(st) => st,
        Err(e) => {
            if is_shutdown_in_progress_error(&e) {
                preserve_observed_shutdown.set(true);
            }
            return Err(fail_with_rollback(
                format!("{e:#}"),
                InstallRollbackStage::AfterEnable,
            ));
        }
    };
    if pre_activate_state.active_state == "deactivating" {
        preserve_observed_shutdown.set(true);
        return Err(fail_with_rollback(
            format!(
                "systemd --user reports {label} entered deactivating (shutting down) before activation; \
                 aborting installation to preserve shutdown"
            ),
            InstallRollbackStage::AfterEnable,
        ));
    }
    // Run the second blocking `busctl` command verification BEFORE selecting
    // `try-restart` vs `restart` vs `start`, and confirm persistent `enabled`
    // state on the refreshed post-`busctl` state (Round 22 P2-1).
    let post_busctl_pre_activate = match verify_effective_systemd_command(
        &label,
        &pre_activate_state,
        &unit_path,
        &unit_bytes,
        &expected_args,
        true,
        true,
        true,
    ) {
        Ok(st) => st,
        Err(e) => {
            if is_shutdown_in_progress_error(&e) {
                preserve_observed_shutdown.set(true);
            }
            return Err(fail_with_rollback(
                format!("{e:#}"),
                InstallRollbackStage::AfterEnable,
            ));
        }
    };
    if post_busctl_pre_activate.active_state == "deactivating" {
        preserve_observed_shutdown.set(true);
        return Err(fail_with_rollback(
            format!(
                "systemd --user reports {label} entered deactivating (shutting down) during final pre-activation verification; \
                 aborting installation to preserve shutdown"
            ),
            InstallRollbackStage::AfterEnable,
        ));
    }
    if post_busctl_pre_activate.unit_file_state != "enabled" {
        return Err(fail_with_rollback(
            format!(
                "systemctl enable did not persist enabled state for {label} (got '{}')",
                post_busctl_pre_activate.unit_file_state
            ),
            InstallRollbackStage::AfterEnable,
        ));
    }
    let activate_subcmd =
        if was_active && post_busctl_pre_activate.liveness() == ServiceLiveness::Active {
            "try-restart"
        } else if !was_active && post_busctl_pre_activate.liveness() != ServiceLiveness::Active {
            "start"
        } else {
            "restart"
        };
    if let Err(e) = verify_unit_bytes_and_ids(activate_subcmd) {
        return Err(fail_with_rollback(
            e.to_string(),
            InstallRollbackStage::AfterEnable,
        ));
    }
    if let Err(e) =
        verify_harmless_policy_only_systemd_dropins(&post_busctl_pre_activate.drop_in_paths)
    {
        return Err(fail_with_rollback(
            e.to_string(),
            InstallRollbackStage::AfterEnable,
        ));
    }
    if let Some(preflight) = before_activation {
        if let Err(e) = preflight() {
            return Err(fail_with_rollback(
                format!("{e:#}"),
                InstallRollbackStage::AfterEnable,
            ));
        }
    }

    let mut activate_cmd = std::process::Command::new("systemctl");
    activate_cmd.args(["--user", activate_subcmd, &label]);
    let activate_desc = format!("systemctl --user {activate_subcmd}");
    let activate_out = match run_service_cmd(&mut activate_cmd, true, &activate_desc) {
        Ok(o) => o,
        Err(e) => {
            return Err(fail_with_rollback(
                format!("Failed to run systemctl {activate_subcmd}: {e}"),
                InstallRollbackStage::AfterActivate,
            ))
        }
    };
    if !activate_out.status.success() {
        return Err(fail_with_rollback(
            format!("systemctl {activate_subcmd} failed"),
            InstallRollbackStage::AfterActivate,
        ));
    }
    // Confirm the unit is actually active with a live PID, persistently
    // enabled, owned, AND still matches its verified effective command &
    // policy-only drop-ins after activation (Round 22 P2-1, Round 25 P2-3).
    let post_activate_state = match systemd_unit_state(&label, true) {
        Ok(st) => st,
        Err(e) => {
            return Err(fail_with_rollback(
                format!("Failed to verify post-activation systemd unit state for {label}: {e}"),
                InstallRollbackStage::AfterActivate,
            ))
        }
    };
    if post_activate_state.active_state == "deactivating" {
        preserve_observed_shutdown.set(true);
    }
    if let Err(e) = verify_unit_bytes_and_ids("post-activation") {
        return Err(fail_with_rollback(
            e.to_string(),
            InstallRollbackStage::AfterActivate,
        ));
    }
    if post_activate_state.active_state != "active" || post_activate_state.main_pid == 0 {
        return Err(fail_with_rollback(
            format!(
                "systemctl {activate_subcmd} did not leave {label} active with a live PID \
                 (state: {}, MainPID {})",
                post_activate_state.active_state, post_activate_state.main_pid
            ),
            InstallRollbackStage::AfterActivate,
        ));
    }
    if post_activate_state.unit_file_state != "enabled" {
        return Err(fail_with_rollback(
            format!(
                "systemd unit {label} lost persistent enabled state after activation (got '{}')",
                post_activate_state.unit_file_state
            ),
            InstallRollbackStage::AfterActivate,
        ));
    }
    if !matches!(
        classify_systemd_provenance(&post_activate_state, &allowed),
        SystemdProvenance::Owned
    ) {
        return Err(fail_with_rollback(
            format!(
                "systemd unit {label} lost owned FragmentPath after activation ({:?})",
                post_activate_state.fragment_path
            ),
            InstallRollbackStage::AfterActivate,
        ));
    }
    let post_activate_verified = match verify_effective_systemd_command(
        &label,
        &post_activate_state,
        &unit_path,
        &unit_bytes,
        &expected_args,
        true,
        true,
        true,
    ) {
        Ok(st) => st,
        Err(e) => {
            if is_shutdown_in_progress_error(&e) {
                preserve_observed_shutdown.set(true);
            }
            return Err(fail_with_rollback(
                format!("{e:#}"),
                InstallRollbackStage::AfterActivate,
            ));
        }
    };
    if post_activate_verified.active_state == "deactivating" {
        preserve_observed_shutdown.set(true);
    }
    if post_activate_verified.active_state != "active" || post_activate_verified.main_pid == 0 {
        return Err(fail_with_rollback(
            format!(
                "systemctl {activate_subcmd} did not keep {label} active after post-activation verification \
                 (state: {}, MainPID {})",
                post_activate_verified.active_state, post_activate_verified.main_pid
            ),
            InstallRollbackStage::AfterActivate,
        ));
    }
    if post_activate_verified.unit_file_state != "enabled" {
        return Err(fail_with_rollback(
            format!(
                "systemd unit {label} lost persistent enabled state during post-activation verification (got '{}')",
                post_activate_verified.unit_file_state
            ),
            InstallRollbackStage::AfterActivate,
        ));
    }
    if !matches!(
        classify_systemd_provenance(&post_activate_verified, &allowed),
        SystemdProvenance::Owned
    ) {
        return Err(fail_with_rollback(
            format!(
                "systemd unit {label} lost owned FragmentPath during post-activation verification ({:?})",
                post_activate_verified.fragment_path
            ),
            InstallRollbackStage::AfterActivate,
        ));
    }
    // Unconditionally verify the complete trusted local unit set (identities
    // AND exact bytes) AFTER post-activation `busctl` proof so replacements or
    // in-place edits during activation or proof never return a stale receipt (Round 23 P2-2).
    if let Err(e) = verify_unit_bytes_and_ids("post-activation") {
        return Err(fail_with_rollback(
            e.to_string(),
            InstallRollbackStage::AfterActivate,
        ));
    }

    let mut removed_legacy_path = inherited_removed_legacy;
    if let Some((legacy_path, pre_legacy_id, pre_legacy_bytes)) = pre_install_legacy {
        let mut mig_saw_deactivating = false;
        let migrate_res: Result<()> = (|| {
            if !same_existing_service_file_no_follow(&legacy_path, &unit_path) {
                let primary_ok =
                    read_regular_file_bounded_no_follow_with_id(&unit_path, "systemd unit")?
                        .is_some_and(|(b, _, id)| b == unit_bytes && created_identity == Some(id));
                if !primary_ok {
                    anyhow::bail!(
                        "refusing legacy migration because primary systemd unit {} was replaced or modified during activation",
                        unit_path.display()
                    );
                }
                let legacy_ok = read_regular_file_bounded_no_follow_with_id(
                    &legacy_path,
                    "legacy systemd unit",
                )?
                .is_some_and(|(b, _, id)| b == pre_legacy_bytes && id == pre_legacy_id);
                if !legacy_ok {
                    anyhow::bail!(
                        "refusing legacy migration because legacy systemd unit {} was replaced, modified, or removed during activation",
                        legacy_path.display()
                    );
                }
                let loaded_state = systemd_unit_state(&label, true)
                    .context("Failed to inspect loaded systemd state before legacy migration")?;
                if loaded_state.active_state == "deactivating" {
                    mig_saw_deactivating = true;
                }
                let systemd_loaded_primary =
                    loaded_state.fragment_path.as_deref().is_some_and(|fp| {
                        same_existing_service_file_no_follow(Path::new(fp), &unit_path)
                    });
                // Require active state, nonzero PID, persistent enablement, AND
                // owned primary FragmentPath before deleting the legacy unit
                // (never silently skip foreign/drifted state!) (Round 23 P2-3).
                if !systemd_loaded_primary {
                    anyhow::bail!(
                        "refusing legacy migration because systemd no longer resolves {label} from primary unit '{}' (got {:?})",
                        unit_path.display(),
                        loaded_state.fragment_path
                    );
                }
                if loaded_state.active_state != "active" || loaded_state.main_pid == 0 {
                    anyhow::bail!(
                        "refusing legacy migration because {label} is not active with a live PID (state: {}, MainPID {})",
                        loaded_state.active_state,
                        loaded_state.main_pid
                    );
                }
                if loaded_state.unit_file_state != "enabled" {
                    anyhow::bail!(
                        "refusing legacy migration because {label} lost persistent enabled state (got '{}')",
                        loaded_state.unit_file_state
                    );
                }
                verify_harmless_policy_only_systemd_dropins(&loaded_state.drop_in_paths)?;
                // Re-verify BOTH primary `(created_identity, unit_bytes)` AND
                // legacy `(pre_legacy_id, pre_legacy_bytes)` AFTER `systemctl show`
                // immediately before removing the legacy file and before post-migration reload.
                let primary_still_ok =
                    read_regular_file_bounded_no_follow_with_id(&unit_path, "systemd unit")?
                        .is_some_and(|(b, _, id)| b == unit_bytes && created_identity == Some(id));
                if !primary_still_ok {
                    anyhow::bail!(
                        "refusing legacy migration because primary systemd unit {} changed during provenance inspection",
                        unit_path.display()
                    );
                }
                let legacy_still_ok = read_regular_file_bounded_no_follow_with_id(
                    &legacy_path,
                    "legacy systemd unit",
                )?
                .is_some_and(|(b, _, id)| b == pre_legacy_bytes && id == pre_legacy_id);
                if !legacy_still_ok {
                    anyhow::bail!(
                        "refusing legacy migration because legacy systemd unit {} changed during provenance inspection",
                        legacy_path.display()
                    );
                }
                let removed = match remove_regular_file_if_owned(
                    &legacy_path,
                    "Legacy systemd unit file",
                    pre_legacy_id,
                    &pre_legacy_bytes,
                ) {
                    Ok(r) => r,
                    Err(e) if is_post_removal_finalization_error(&e) => {
                        // Legacy unit WAS deleted cleanly before post-removal
                        // finalization failed: record the deletion receipt so
                        // standalone backup/containment and transactional setup
                        // rollback know the legacy file was intentionally removed
                        // (Round 37 P2-2).
                        removed_legacy_path = Some(legacy_path.clone());
                        return Err(e);
                    }
                    Err(e) => return Err(e),
                };
                if !removed {
                    anyhow::bail!(
                        "refusing legacy migration completion because legacy systemd unit {} disappeared externally before removal",
                        legacy_path.display()
                    );
                }
                removed_legacy_path = Some(legacy_path.clone());
                let primary_post_rm_ok =
                    read_regular_file_bounded_no_follow_with_id(&unit_path, "systemd unit")?
                        .is_some_and(|(b, _, id)| b == unit_bytes && created_identity == Some(id));
                if !primary_post_rm_ok
                    || ensure_regular_or_absent(&legacy_path, "Legacy systemd unit file")?.is_some()
                {
                    anyhow::bail!(
                        "refusing post-migration daemon-reload because unit ownership or contents changed after removing legacy unit {}",
                        legacy_path.display()
                    );
                }
                let mut post_reload = std::process::Command::new("systemctl");
                post_reload.args(["--user", "daemon-reload"]);
                let reload = run_service_cmd(
                    &mut post_reload,
                    true,
                    "systemctl --user daemon-reload after legacy migration",
                )?;
                if !reload.status.success() {
                    anyhow::bail!(
                        "systemctl daemon-reload failed after removing legacy unit {}",
                        legacy_path.display()
                    );
                }
                // Confirm active state, nonzero PID, persistent enablement,
                // owned primary provenance, effective `ExecStartEx` + drop-ins
                // (via `verify_effective_systemd_command`), exact primary
                // bytes/identity, AND legacy absence AFTER final post-migration
                // daemon-reload (Round 23 P2-3, Round 24 P2-3).
                let post_mig_state = systemd_unit_state(&label, true).context(
                    "Failed to verify systemd state after legacy migration daemon-reload",
                )?;
                if post_mig_state.active_state == "deactivating" {
                    mig_saw_deactivating = true;
                }
                let post_mig_verified = verify_effective_systemd_command(
                    &label,
                    &post_mig_state,
                    &unit_path,
                    &unit_bytes,
                    &expected_args,
                    true,
                    true,
                    true,
                )?;
                if post_mig_verified.active_state == "deactivating" {
                    mig_saw_deactivating = true;
                }
                let post_mig_primary =
                    post_mig_verified
                        .fragment_path
                        .as_deref()
                        .is_some_and(|fp| {
                            same_existing_service_file_no_follow(Path::new(fp), &unit_path)
                        });
                if !post_mig_primary {
                    anyhow::bail!(
                        "systemd unit {label} lost primary FragmentPath after legacy migration daemon-reload ({:?})",
                        post_mig_verified.fragment_path
                    );
                }
                if post_mig_verified.active_state != "active" || post_mig_verified.main_pid == 0 {
                    anyhow::bail!(
                        "systemd unit {label} is not active after legacy migration daemon-reload (state: {}, MainPID {})",
                        post_mig_verified.active_state,
                        post_mig_verified.main_pid
                    );
                }
                if post_mig_verified.unit_file_state != "enabled" {
                    anyhow::bail!(
                        "systemd unit {label} lost persistent enabled state after legacy migration daemon-reload (got '{}')",
                        post_mig_verified.unit_file_state
                    );
                }
                let final_primary_ok =
                    read_regular_file_bounded_no_follow_with_id(&unit_path, "systemd unit")?
                        .is_some_and(|(b, _, id)| b == unit_bytes && created_identity == Some(id));
                if !final_primary_ok
                    || ensure_regular_or_absent(&legacy_path, "Legacy systemd unit file")?.is_some()
                {
                    anyhow::bail!(
                        "primary unit changed or legacy unit reappeared after legacy migration daemon-reload"
                    );
                }
            }
            Ok(())
        })();
        if let Err(e) = migrate_res {
            if is_shutdown_in_progress_error(&e) {
                mig_saw_deactivating = true;
            }
            // Standalone installations (`restart_previous_on_failure == true`)
            // have no outer snapshot rollback: contain the rejected active/enabled
            // service while ownership remains verified (respecting intentionally
            // removed legacy file), AND preserve recovery backups of deleted
            // legacy bytes and any overwritten primary unit bytes (Round 25 P2-5,
            // Round 26 P2-6, Round 27 P2-3). Use shutdown-aware containment when
            // an operator-initiated shutdown (`deactivating`) is already in
            // progress so a rejected replacement unit is disabled without issuing
            // a blocking stop (Round 47 P2-3).
            let mut final_err = if restart_previous_on_failure && removed_legacy_path.is_some() {
                match write_unique_quarantine_backup_with_fallback(&legacy_path, &pre_legacy_bytes)
                {
                    Ok(backup_path) => e.context(format!(
                        "legacy migration failed after deleting {}; original legacy unit backup saved to {}",
                        legacy_path.display(),
                        backup_path.display()
                    )),
                    Err(be) => e.context(format!(
                        "legacy migration failed after deleting {} (also failed to write legacy recovery backup: {be})",
                        legacy_path.display()
                    )),
                }
            } else {
                e
            };
            if restart_previous_on_failure {
                let mut mig_allowed = vec![unit_path.clone()];
                let mut mig_trusted = Vec::new();
                let mut mig_expected_bytes = Vec::new();
                if let Some(id) = created_identity {
                    mig_trusted.push((unit_path.clone(), id));
                    mig_expected_bytes.push((unit_path.clone(), unit_bytes.clone()));
                }
                if removed_legacy_path.is_none() {
                    if !mig_allowed
                        .iter()
                        .any(|p| same_service_path_location(p, &legacy_path))
                    {
                        mig_allowed.push(legacy_path.clone());
                    }
                    mig_trusted.push((legacy_path.clone(), pre_legacy_id));
                    mig_expected_bytes.push((legacy_path.clone(), pre_legacy_bytes.clone()));
                }
                let mut contain_errs = Vec::new();
                contain_systemd_rejected_unit(
                    &label,
                    &mig_allowed,
                    &mig_trusted,
                    &mig_expected_bytes,
                    true,
                    mig_saw_deactivating,
                    &mut contain_errs,
                );
                if !contain_errs.is_empty() {
                    final_err = final_err.context(format!(
                        "standalone legacy-migration containment issues: {}",
                        contain_errs.join("; ")
                    ));
                }
                if let Some((ref prev_bytes, _, _)) = previous_unit {
                    final_err = match write_unique_quarantine_backup_with_fallback(
                        &unit_path, prev_bytes,
                    ) {
                        Ok(bp) => final_err.context(format!(
                            "original primary unit backup saved to {}",
                            bp.display()
                        )),
                        Err(be) => final_err.context(format!(
                            "also failed to write original primary unit recovery backup: {be}"
                        )),
                    };
                }
            }
            let partial_err = anyhow::Error::new(ServiceInstallPartialError {
                receipt: ServiceInstallReceipt {
                    unit_path: Some(unit_path),
                    file_id: created_identity,
                    file_bytes: Some(unit_bytes),
                    removed_legacy_path,
                },
                source: final_err,
            });
            if mig_saw_deactivating {
                return Err(anyhow::Error::new(ServiceShutdownInProgressError(
                    partial_err,
                )));
            }
            return Err(partial_err);
        }
    }

    Ok(ServiceInstallReceipt {
        unit_path: Some(unit_path),
        file_id: created_identity,
        file_bytes: Some(unit_bytes),
        removed_legacy_path,
    })
}

pub fn install(
    label_prefix: &str,
    dir: &Path,
    exe: &Path,
    args: &[&str],
    log_file: &Path,
    keep_alive: bool,
) -> Result<()> {
    install_with_preflight(label_prefix, dir, exe, args, log_file, keep_alive, None)
}

#[allow(clippy::too_many_arguments)]
pub fn install_with_preflight(
    label_prefix: &str,
    dir: &Path,
    exe: &Path,
    args: &[&str],
    log_file: &Path,
    keep_alive: bool,
    before_activation: Option<&dyn Fn() -> Result<()>>,
) -> Result<()> {
    let _ = install_inner(
        label_prefix,
        dir,
        exe,
        args,
        log_file,
        keep_alive,
        true,
        None,
        before_activation,
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn install_transactional(
    label_prefix: &str,
    dir: &Path,
    exe: &Path,
    args: &[&str],
    log_file: &Path,
    keep_alive: bool,
    expected_snapshot: Option<&ServiceSnapshot>,
    expected_receipt: Option<&ServiceInstallReceipt>,
) -> Result<ServiceInstallReceipt> {
    install_transactional_with_preflight(
        label_prefix,
        dir,
        exe,
        args,
        log_file,
        keep_alive,
        expected_snapshot,
        expected_receipt,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn install_transactional_with_preflight(
    label_prefix: &str,
    dir: &Path,
    exe: &Path,
    args: &[&str],
    log_file: &Path,
    keep_alive: bool,
    expected_snapshot: Option<&ServiceSnapshot>,
    expected_receipt: Option<&ServiceInstallReceipt>,
    before_activation: Option<&dyn Fn() -> Result<()>>,
) -> Result<ServiceInstallReceipt> {
    install_inner(
        label_prefix,
        dir,
        exe,
        args,
        log_file,
        keep_alive,
        false,
        Some((expected_snapshot, expected_receipt)),
        before_activation,
    )
}

fn uninstall_inner(
    label_prefix: &str,
    dir: &Path,
    abort_on_cancel: bool,
    created_receipt: Option<&ServiceInstallReceipt>,
    require_receipt: bool,
    before_destructive: Option<&dyn Fn() -> Result<()>>,
) -> Result<bool> {
    let label = service_label(label_prefix, dir);
    let existing = existing_systemd_units(&label)?;
    if existing.is_empty() {
        // For ordinary cleanup (when no local unit exists under the current
        // XDG config root), verify systemd --user does not still track an
        // active/enabled/loaded unit under another root while still preserving
        // direct-spawn cleanup on hosts without a user systemd bus (Round 54 P2-8).
        if !require_receipt && created_receipt.is_none() {
            match systemd_unit_state(&label, abort_on_cancel) {
                Ok(st) => {
                    if st.load_state != "not-found"
                        || !st.is_confirmed_stopped()
                        || !st.is_confirmed_disabled()
                    {
                        anyhow::bail!(
                            "Refusing to continue cleanup: no local systemd unit exists for {label} under the current configuration root, \
                             but systemd --user still tracks it (LoadState={}, ActiveState={}, UnitFileState={}, FragmentPath={:?}, MainPID={}); \
                             align XDG_CONFIG_HOME or stop/disable the service before retrying",
                            st.load_state,
                            st.active_state,
                            st.unit_file_state,
                            st.fragment_path,
                            st.main_pid
                        );
                    }
                }
                Err(e) => {
                    let msg = format!("{e:#}");
                    let manager_unavailable = !crate::process::is_mutation_cancelled()
                        && (e.chain().any(|c| {
                            c.downcast_ref::<std::io::Error>()
                                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
                        }) || msg.contains("Failed to connect to bus")
                            || msg.contains("Failed to connect to user scope bus")
                            || msg.contains("System has not been booted with systemd")
                            || msg.contains("Failed to get D-Bus connection"));
                    if !manager_unavailable {
                        return Err(e.context(format!(
                            "cannot confirm systemd --user is not tracking {label} while local unit files are absent"
                        )));
                    }
                }
            }
        }
        return Ok(false);
    }
    // Capture local unit identities and exact bytes BEFORE the first blocking
    // `systemctl show` query so an in-place edit arriving during inspection can
    // never be adopted as trusted for `disable --now` or removal (Round 20 P2-1).
    let mut existing_with_ids: Vec<(PathBuf, FileIdentity)> = Vec::with_capacity(existing.len());
    let mut existing_with_bytes: Vec<(PathBuf, Vec<u8>)> = Vec::with_capacity(existing.len());
    for p in &existing {
        let (bytes, _, id) = read_regular_file_bounded_no_follow_with_id(p, "Systemd unit file")?
            .with_context(|| {
            format!(
                "Systemd unit file {} disappeared or is not a regular file",
                p.display()
            )
        })?;
        if require_receipt || created_receipt.is_some() {
            let matches_receipt = created_receipt.is_some_and(|receipt| {
                receipt.unit_path.as_deref().is_some_and(|rp| {
                    same_service_path_location(rp, p)
                        && receipt.file_id == Some(id)
                        && receipt.file_bytes.as_deref() == Some(bytes.as_slice())
                })
            });
            if !matches_receipt {
                anyhow::bail!(
                    "Refusing to disable or remove systemd unit {} because it was replaced, modified in place, or not created by this setup transaction",
                    p.display()
                );
            }
        }
        existing_with_ids.push((p.clone(), id));
        existing_with_bytes.push((p.clone(), bytes));
    }
    let pre_state = systemd_unit_state(&label, abort_on_cancel)?;
    ensure_systemd_unit_provenance(&label, &pre_state, &existing)?;
    ensure_no_linked_or_symlinked_systemd_unit(&label, &pre_state, &existing)?;
    let mut shutting_down = require_receipt && pre_state.active_state == "deactivating";
    let pre_disable_lbl = if shutting_down {
        "disable"
    } else {
        "disable --now"
    };
    let pre_disable_action = format!("uninstall {pre_disable_lbl}");
    // Re-confirm provenance AND local identities + exact bytes AFTER `systemctl show`
    // so a concurrent replacement or in-place edit during pre-check cannot be disabled.
    let auth_state = verify_owned_systemd_and_local_ids(
        &label,
        &existing,
        &existing_with_ids,
        abort_on_cancel,
        &pre_disable_action,
    )?;
    if require_receipt && auth_state.active_state == "deactivating" {
        shutting_down = true;
    }
    verify_systemd_files_intact(
        &label,
        &existing_with_ids,
        &existing_with_bytes,
        &pre_disable_action,
    )?;
    // Revalidate caller-provided preflight (e.g. cryo.toml + timer.json during
    // direct-spawn restart) AFTER provenance queries and immediately BEFORE
    // destructive `systemctl disable` (Round 58 P2-3).
    if let Some(preflight) = before_destructive {
        preflight()?;
    }

    // During receipt-based rollback (`require_receipt == true`), honor an
    // operator-initiated shutdown (`ActiveState=deactivating`) with nonblocking
    // `disable` (without `--now`) and defer unit file removal until inactivity
    // is confirmed (Round 48 P3-4).
    let no_now = shutting_down
        && (auth_state.active_state == "deactivating" || auth_state.is_confirmed_stopped());
    let disable_lbl = if no_now { "disable" } else { "disable --now" };
    let disable_desc = if no_now {
        "systemctl --user disable"
    } else {
        "systemctl --user disable --now"
    };
    let mut disable_cmd = std::process::Command::new("systemctl");
    if no_now {
        disable_cmd.args(["--user", "disable", &label]);
    } else {
        disable_cmd.args(["--user", "disable", "--now", &label]);
    }
    let disable_out = run_service_cmd(&mut disable_cmd, abort_on_cancel, disable_desc)?;

    let mut state = systemd_unit_state(&label, abort_on_cancel).with_context(|| {
        format!("Failed to verify systemd unit state after {disable_lbl}; unit files preserved")
    })?;
    if require_receipt && state.active_state == "deactivating" {
        shutting_down = true;
    }
    if let SystemdProvenance::Foreign(fp) = classify_systemd_provenance(&state, &existing) {
        anyhow::bail!(
            "Refusing to remove systemd unit files for {label} after {disable_lbl} because systemd --user now resolves external FragmentPath '{fp}'"
        );
    }
    verify_systemd_files_intact(
        &label,
        &existing_with_ids,
        &existing_with_bytes,
        "uninstall remove",
    )?;
    // A runtime-enabled unit (`systemctl enable --runtime`) stays
    // `enabled-runtime` after persistent `disable`; revalidate ownership and
    // issue `disable --runtime` (omitting `--now` when preserving shutdown)
    // before removing unit files (Round 41 P2-4, Round 48 P3-4).
    if state.unit_file_state == "enabled-runtime" {
        let rt_no_now =
            shutting_down && (state.active_state == "deactivating" || state.is_confirmed_stopped());
        let rt_lbl = if rt_no_now {
            "disable --runtime"
        } else {
            "disable --runtime --now"
        };
        let rt_desc = if rt_no_now {
            "systemctl --user disable --runtime"
        } else {
            "systemctl --user disable --runtime --now"
        };
        let mut rt_cmd = std::process::Command::new("systemctl");
        if rt_no_now {
            rt_cmd.args(["--user", "disable", "--runtime", &label]);
        } else {
            rt_cmd.args(["--user", "disable", "--runtime", "--now", &label]);
        }
        // Revalidate caller preflight immediately BEFORE the secondary
        // destructive `disable --runtime [--now]` command (Round 59 P2-2).
        if let Some(preflight) = before_destructive {
            preflight()?;
        }
        let rt_out = run_service_cmd(&mut rt_cmd, abort_on_cancel, rt_desc)?;
        state = systemd_unit_state(&label, abort_on_cancel).with_context(|| {
            format!("Failed to verify systemd unit state after {rt_lbl}; unit files preserved")
        })?;
        if require_receipt && state.active_state == "deactivating" {
            shutting_down = true;
        }
        if let SystemdProvenance::Foreign(fp) = classify_systemd_provenance(&state, &existing) {
            anyhow::bail!(
                "Refusing to remove systemd unit files for {label} after {rt_lbl} because systemd --user now resolves external FragmentPath '{fp}'"
            );
        }
        let rt_remove_action = format!("uninstall remove after {rt_lbl}");
        verify_systemd_files_intact(
            &label,
            &existing_with_ids,
            &existing_with_bytes,
            &rt_remove_action,
        )?;
        if !rt_out.status.success()
            && !matches!(state.load_state.as_str(), "not-found" | "loaded" | "masked")
        {
            anyhow::bail!(
                "systemctl {rt_lbl} failed (exit {:?}) for {label} (state: {}/{}); unit files preserved",
                rt_out.status.code(),
                state.load_state,
                state.active_state
            );
        }
    }
    if shutting_down && state.active_state == "deactivating" && state.is_confirmed_disabled() {
        anyhow::bail!(
            "disabled {label} without blocking stop and deferred unit file removal while operator-initiated shutdown completes \
             (state: {}/{}, MainPID {}); unit files preserved until inactive",
            state.unit_file_state,
            state.active_state,
            state.main_pid
        );
    }
    if !state.is_confirmed_stopped() || !state.is_confirmed_disabled() {
        anyhow::bail!(
            "systemctl {disable_lbl} failed (exit {:?}): service {label} is still {}/{} (MainPID {}, ControlGroup {:?}, TasksCurrent {:?}, unit files preserved)",
            disable_out.status.code(),
            state.unit_file_state,
            state.active_state,
            state.main_pid,
            state.control_group,
            state.tasks_current
        );
    }
    if !disable_out.status.success()
        && !matches!(state.load_state.as_str(), "not-found" | "loaded" | "masked")
    {
        anyhow::bail!(
            "systemctl {disable_lbl} failed (exit {:?}) for {label} (state: {}/{}); unit files preserved",
            disable_out.status.code(),
            state.load_state,
            state.active_state
        );
    }

    let mut post_rm_errs: Vec<anyhow::Error> = Vec::new();
    let remove_and_reload: Result<bool> = (|| {
        for ((unit_path, expected_id), (_, expected_bytes)) in
            existing_with_ids.into_iter().zip(existing_with_bytes)
        {
            match remove_regular_file_if_owned(
                &unit_path,
                "Systemd unit file",
                expected_id,
                &expected_bytes,
            ) {
                Ok(_) => {}
                Err(e) if is_post_removal_finalization_error(&e) => {
                    post_rm_errs.push(e);
                }
                Err(e) => return Err(e),
            }
        }
        let mut reload_cmd = std::process::Command::new("systemctl");
        reload_cmd.args(["--user", "daemon-reload"]);
        let reload_out = run_service_cmd(
            &mut reload_cmd,
            abort_on_cancel,
            "systemctl --user daemon-reload",
        )?;
        if !reload_out.status.success() {
            anyhow::bail!(
                "systemctl daemon-reload exited {:?} after uninstalling {label}",
                reload_out.status.code()
            );
        }
        Ok(true)
    })();
    finalize_mutation_result(remove_and_reload, post_rm_errs, "uninstall")
}

pub fn uninstall(label_prefix: &str, dir: &Path) -> Result<bool> {
    uninstall_with_preflight(label_prefix, dir, None)
}

pub fn uninstall_with_preflight(
    label_prefix: &str,
    dir: &Path,
    before_destructive: Option<&dyn Fn() -> Result<()>>,
) -> Result<bool> {
    uninstall_inner(label_prefix, dir, true, None, false, before_destructive)
}

/// Verify that the proposed systemd user unit directory is present in the
/// running `systemd --user` manager's authoritative `UnitPath` D-Bus property
/// (when the manager reports `UnitPath`) BEFORE mutating config, stopping a
/// running daemon, or writing a unit file (Round 50 P2-3).
fn ensure_systemd_unit_dir_in_manager_unit_path_in(
    unit_dir: &Path,
    manager_paths: Option<&[PathBuf]>,
) -> Result<()> {
    let Some(manager_paths) = manager_paths else {
        return Ok(());
    };
    let in_search_path = manager_paths
        .iter()
        .any(|p| p == unit_dir || same_config_dir_identity(p, unit_dir));
    if !in_search_path {
        anyhow::bail!(
            "systemd --user manager UnitPath does not include target unit directory '{}'; \
             align XDG_CONFIG_HOME with the running systemd --user session before installing a service",
            unit_dir.display()
        );
    }
    Ok(())
}

/// Non-mutating Linux installation preflight checking environment variables,
/// `systemd --user` reachability, unit provenance, shutdown/reload state,
/// policy-only drop-ins, running manager `UnitPath`, and structured `busctl`
/// capability BEFORE callers mutate configuration, stop a healthy daemon, or
/// write runtime state (`cryohub.toml`, `timer.json`, owner tokens)
/// (Round 49 P2-2/P3-5, Round 50 P2-3).
pub fn preflight_install(label_prefix: &str, dir: &Path) -> Result<()> {
    let _ = collect_service_path_env()?;
    let _ = collect_xdg_env()?;
    let label = service_label(label_prefix, dir);
    let unit_dir = systemd_user_unit_dir()?;
    let unit_path = unit_dir.join(format!("{label}.service"));
    let existing_before = existing_systemd_units(&label)?;
    let pre_state = systemd_unit_state(&label, true)
        .context("Failed to inspect systemd user service state before installation")?;
    ensure_systemd_unit_provenance(&label, &pre_state, &existing_before)?;
    let mut check_paths = existing_before;
    check_paths.push(unit_path);
    ensure_no_linked_or_symlinked_systemd_unit(&label, &pre_state, &check_paths)?;
    if pre_state.active_state == "deactivating" {
        return Err(anyhow::Error::new(ServiceShutdownInProgressError(
            anyhow::anyhow!(
                "systemd --user reports {label} is currently deactivating (shutting down); \
                 wait for shutdown to complete before installing or replacing the service"
            ),
        )));
    }
    if pre_state.need_daemon_reload {
        anyhow::bail!(
            "systemd reports NeedDaemonReload=yes for {label} (pending unit or drop-in changes on disk awaiting reload); \
             inspect the unit/drop-ins and run `systemctl --user daemon-reload` before retrying"
        );
    }
    let manager_unit_paths = query_systemd_manager_unit_paths(true)?;
    let mut preflight_dropins = pre_state.drop_in_paths.clone();
    for dp in
        discover_on_disk_systemd_dropins_with_manager_paths(&label, manager_unit_paths.as_deref())?
    {
        if !preflight_dropins.contains(&dp) {
            preflight_dropins.push(dp);
        }
    }
    if !preflight_dropins.is_empty() {
        verify_harmless_policy_only_systemd_dropins(&preflight_dropins)?;
    }
    ensure_systemd_unit_dir_in_manager_unit_path_in(&unit_dir, manager_unit_paths.as_deref())?;
    preflight_systemd_busctl_capability(
        label_prefix,
        &label,
        pre_state.load_state == "loaded",
        true,
    )?;
    Ok(())
}

/// Strictly extract and validate the runtime XDG environment and `cryohub
/// daemon` arguments from an installed systemd unit file before `cryohub
/// restart`:
/// - Fails closed on unparseable directives, `EnvironmentFile`,
///   `UnsetEnvironment`, `PassEnvironment`, extra exec hooks, sandbox/cred
///   overrides, or `HOME` overrides.
/// - Requires an explicit, non-empty, absolute `XDG_CONFIG_HOME` so legacy
///   units cannot silently inherit a different config root from `systemd --user`
///   (Round 50 P2-4).
/// - Requires explicit `XDG_STATE_HOME` and `XDG_DATA_HOME` pins (either `""`
///   or an absolute path) so the service cannot fail startup on relative or
///   manager-inherited state/data paths (Round 50 P2-4/P2-7).
/// - Parses `ExecStart` via [`parse_daemon_args`] so CLI overrides (`--host`,
///   `--port`, `--public`) are overlaid onto `cryohub.toml` before validation
///   (Round 50 P2-7).
fn extract_systemd_unit_installed_daemon_config(
    bytes: &[u8],
) -> Result<(InstalledDaemonConfig, Vec<String>)> {
    let spec = extract_systemd_unit_effective_spec(bytes);
    if !spec.parse_ok {
        anyhow::bail!(
            "installed systemd unit Environment directives could not be strictly parsed; \
             cannot verify effective configuration before restart"
        );
    }
    if spec.has_env_file || spec.has_unset_env || spec.has_pass_env {
        anyhow::bail!(
            "installed systemd unit uses EnvironmentFile, UnsetEnvironment, or PassEnvironment; \
             cannot verify effective configuration before restart (run `cryohub start` to reinstall)"
        );
    }
    if spec.has_extra_exec_hooks || spec.has_sandbox_or_cred_overrides {
        anyhow::bail!(
            "installed systemd unit uses extra Exec hooks or sandbox/credential overrides; \
             cannot verify effective configuration before restart (run `cryohub start` to reinstall)"
        );
    }
    if spec.environment_map.contains_key("HOME") {
        anyhow::bail!(
            "installed systemd unit overrides HOME in Environment; \
             cannot verify effective configuration before restart"
        );
    }
    let xdg_cfg = spec
        .environment_map
        .get("XDG_CONFIG_HOME")
        .map(String::as_str)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "installed systemd unit does not pin an explicit XDG_CONFIG_HOME \
                 (could inherit a different configuration root from systemd --user); run `cryohub start` to reinstall"
            )
        })?;
    let config_root = PathBuf::from(xdg_cfg);
    anyhow::ensure!(
        config_root.is_absolute(),
        "installed systemd unit pins relative XDG_CONFIG_HOME ('{xdg_cfg}'); run `cryohub start` to reinstall"
    );

    for key in ["XDG_STATE_HOME", "XDG_DATA_HOME"] {
        let Some(val) = spec.environment_map.get(key).map(String::as_str) else {
            anyhow::bail!(
                "installed systemd unit does not pin {key} \
                 (could inherit an unvalidated {key} from systemd --user); run `cryohub start` to reinstall"
            );
        };
        anyhow::ensure!(
            val.is_empty() || Path::new(val).is_absolute(),
            "installed systemd unit pins relative {key} ('{val}'); run `cryohub start` to reinstall"
        );
    }

    let exec_args = extract_systemd_unit_exec_start_args_standalone(bytes).ok_or_else(|| {
        anyhow::anyhow!(
            "installed systemd unit ExecStart could not be strictly parsed; run `cryohub start` to reinstall"
        )
    })?;
    let parsed = parse_daemon_args(&exec_args).ok_or_else(|| {
        anyhow::anyhow!(
            "installed systemd unit ExecStart is not a valid `cryohub daemon` invocation; \
             run `cryohub start` to reinstall"
        )
    })?;

    let exe = PathBuf::from(exec_args.first().ok_or_else(|| {
        anyhow::anyhow!(
            "installed systemd unit ExecStart is empty; run `cryohub start` to reinstall"
        )
    })?);
    Ok((
        InstalledDaemonConfig {
            exe,
            config_root,
            host_override: parsed.host_override,
            port_override: parsed.port_override,
            public_override: parsed.has_public.then_some(true),
        },
        exec_args,
    ))
}

fn extract_systemd_unit_exec_env_strict(
    unit_path: &Path,
    bytes: &[u8],
) -> Result<(Vec<String>, InstalledServiceExecEnv)> {
    let exec_args = extract_systemd_unit_exec_start_args_standalone(bytes).ok_or_else(|| {
        anyhow::anyhow!(
            "installed systemd unit {} has unparseable ExecStart; reinstall the chamber service",
            unit_path.display()
        )
    })?;
    let exe = PathBuf::from(exec_args.first().ok_or_else(|| {
        anyhow::anyhow!(
            "installed systemd unit {} has empty ExecStart; reinstall the chamber service",
            unit_path.display()
        )
    })?);
    let spec = extract_systemd_unit_effective_spec(bytes);
    if !spec.parse_ok
        || spec.has_env_file
        || spec.has_unset_env
        || spec.has_pass_env
        || spec.has_extra_exec_hooks
        || spec.has_sandbox_or_cred_overrides
    {
        anyhow::bail!(
            "installed systemd unit {} uses unsupported or unparseable environment/working-directory/hook directives; \
             cannot verify effective service environment for restart",
            unit_path.display()
        );
    }
    let path_env = spec
        .environment_map
        .get("PATH")
        .map(std::ffi::OsString::from);
    let working_dir = spec.working_directory.map(PathBuf::from);
    let chamber_dir_env = spec
        .environment_map
        .get(crate::CHAMBER_DIR_ENV)
        .map(PathBuf::from);
    let xdg_state_home = spec.environment_map.get("XDG_STATE_HOME").cloned();
    let xdg_data_home = spec.environment_map.get("XDG_DATA_HOME").cloned();
    Ok((
        exec_args.clone(),
        InstalledServiceExecEnv {
            exe,
            args: exec_args,
            path_env,
            working_dir,
            chamber_dir_env,
            xdg_state_home,
            xdg_data_home,
        },
    ))
}

pub fn restart(label_prefix: &str, dir: &Path) -> Result<bool> {
    restart_inner(label_prefix, dir, None, None)
}

pub fn restart_with_preflight<F>(label_prefix: &str, dir: &Path, preflight: F) -> Result<bool>
where
    F: Fn(&InstalledServiceExecEnv) -> Result<()>,
{
    restart_inner(label_prefix, dir, None, Some(&preflight))
}

pub fn restart_with_config_check<F>(
    label_prefix: &str,
    dir: &Path,
    validate_config_root: F,
) -> Result<bool>
where
    F: Fn(&InstalledDaemonConfig) -> Result<()>,
{
    restart_inner(label_prefix, dir, Some(&validate_config_root), None)
}

type ConfigRootValidator<'a> = &'a dyn Fn(&InstalledDaemonConfig) -> Result<()>;
type RestartPreflightFn<'a> = &'a dyn Fn(&InstalledServiceExecEnv) -> Result<()>;

fn restart_inner(
    label_prefix: &str,
    dir: &Path,
    validate_config_root: Option<ConfigRootValidator<'_>>,
    before_activate: Option<RestartPreflightFn<'_>>,
) -> Result<bool> {
    let label = service_label(label_prefix, dir);
    let existing = existing_systemd_units(&label)?;
    if existing.is_empty() {
        return Ok(false);
    }
    let mut existing_with_ids = Vec::with_capacity(existing.len());
    let mut existing_with_bytes = Vec::with_capacity(existing.len());
    for p in &existing {
        let (bytes, _, id) = read_regular_file_bounded_no_follow_with_id(p, "Systemd unit file")?
            .with_context(|| {
            format!(
                "Systemd unit file {} disappeared or is not a regular file",
                p.display()
            )
        })?;
        existing_with_ids.push((p.clone(), id));
        existing_with_bytes.push((p.clone(), bytes));
    }
    let mut validated_exec_args: Vec<(PathBuf, Vec<String>)> = Vec::new();
    let mut validated_configs: Vec<(
        InstalledDaemonConfig,
        PinnedDirSnapshot,
        PathBuf,
        Option<crate::persistence::BoundedFileRead>,
    )> = Vec::new();
    if let Some(validate) = validate_config_root {
        let caller_cfg_dir =
            PathBuf::from(crate::hub::paths::resolved_config_root_checked()?).join("cryo");
        for (unit_p, bytes) in &existing_with_bytes {
            let (installed_cfg, exec_args) = extract_systemd_unit_installed_daemon_config(bytes)
                .with_context(|| {
                    format!(
                        "Failed to verify effective runtime config of installed systemd unit {}",
                        unit_p.display()
                    )
                })?;
            // Establish configuration-directory agreement BEFORE capturing or
            // invoking `validate(&installed_cfg)` so a mismatched service root
            // can NEVER run synchronized token-transaction recovery against an
            // unrelated configuration root (Round 68 P2-21).
            let effective_cfg_dir = installed_cfg.config_root.join("cryo");
            if !same_config_dir_identity(&effective_cfg_dir, &caller_cfg_dir) {
                anyhow::bail!(
                    "Installed {label_prefix} service ({label}, unit {}) uses configuration directory '{}' \
                     instead of current '{}'; align XDG_CONFIG_HOME or run `cryohub start` to update the service",
                    unit_p.display(),
                    effective_cfg_dir.display(),
                    caller_cfg_dir.display()
                );
            }
            // Pin the effective configuration directory FD and initial
            // `cryohub.toml` bytes BEFORE invoking `validate(&installed_cfg)`
            // so retargeting or content drift during initial validation is
            // detected and rejected (Round 55 P2-4/P3-2, Round 56 P2-4).
            let pinned_cfg_dir = PinnedDirSnapshot::capture(&effective_cfg_dir)?;
            let cfg_file = effective_cfg_dir.join("cryohub.toml");
            let pre_validate_snapshot = crate::persistence::read_regular_file_bounded(
                &cfg_file,
                "cryohub.toml",
                crate::persistence::MAX_CONFIG_FILE_BYTES,
            )?;
            validate(&installed_cfg)?;
            pinned_cfg_dir.verify_unchanged(&caller_cfg_dir)?;
            let validated_cfg_snapshot = crate::persistence::read_regular_file_bounded(
                &cfg_file,
                "cryohub.toml",
                crate::persistence::MAX_CONFIG_FILE_BYTES,
            )?;
            if validated_cfg_snapshot != pre_validate_snapshot {
                anyhow::bail!(
                    "Configuration file {} changed during initial restart validation; retry `cryohub restart`",
                    cfg_file.display()
                );
            }
            validated_configs.push((
                installed_cfg,
                pinned_cfg_dir,
                cfg_file,
                validated_cfg_snapshot,
            ));
            validated_exec_args.push((unit_p.clone(), exec_args));
        }
    }
    let pre_state = systemd_unit_state(&label, true)?;
    if pre_state.active_state == "deactivating" {
        return Err(anyhow::Error::new(ServiceShutdownInProgressError(
            anyhow::anyhow!(
                "systemd --user reports {label} is currently deactivating (shutting down); \
                 refusing restart to preserve operator-initiated shutdown"
            ),
        )));
    }
    ensure_systemd_unit_provenance(&label, &pre_state, &existing)?;
    ensure_no_linked_or_symlinked_systemd_unit(&label, &pre_state, &existing)?;
    let verify_manager_state = validate_config_root.is_some() || before_activate.is_some();
    let mut verified_chamber_exec_env: Option<InstalledServiceExecEnv> = None;
    if verify_manager_state {
        if pre_state.need_daemon_reload {
            anyhow::bail!(
                "systemd reports NeedDaemonReload=yes for {label} (pending unit or drop-in changes on disk awaiting reload); \
                 inspect the unit/drop-ins and run `systemctl --user daemon-reload` before restarting"
            );
        }
        let manager_unit_paths = query_systemd_manager_unit_paths(true)?;
        let mut restart_dropins = pre_state.drop_in_paths.clone();
        for dp in discover_on_disk_systemd_dropins_with_manager_paths(
            &label,
            manager_unit_paths.as_deref(),
        )? {
            if !restart_dropins.contains(&dp) {
                restart_dropins.push(dp);
            }
        }
        if !restart_dropins.is_empty() {
            verify_harmless_policy_only_systemd_dropins(&restart_dropins)?;
        }
        // Verify systemd's actual manager-loaded `ExecStartEx`, `Environment`,
        // hooks, and sandbox directives against the validated on-disk fragment
        // via `busctl` so a unit restored with a preserved mtime (where
        // `NeedDaemonReload=no` despite stale manager memory) can never restart
        // stale arguments, a stale config root, or a stale `PATH` (Round 51
        // P2-4, Round 63 P2-3).
        if pre_state.load_state == "loaded" {
            let fp = pre_state.fragment_path.as_deref().ok_or_else(|| {
                anyhow::anyhow!(
                    "systemd reported LoadState=loaded for {label} with no FragmentPath"
                )
            })?;
            let fp_path = Path::new(fp);
            let sel_idx = existing_with_bytes
                .iter()
                .position(|(p, _)| same_existing_service_file_no_follow(fp_path, p))
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "systemd FragmentPath '{fp}' for {label} does not match any verified local unit"
                    )
                })?;
            let (ref sel_path, ref sel_bytes) = existing_with_bytes[sel_idx];
            let sel_args_owned;
            let sel_args: &[String] = if validate_config_root.is_some() {
                &validated_exec_args[sel_idx].1
            } else {
                let (args, exec_env) = extract_systemd_unit_exec_env_strict(sel_path, sel_bytes)?;
                verified_chamber_exec_env = Some(exec_env);
                sel_args_owned = args;
                &sel_args_owned
            };
            // Hub restarts require explicit `XDG_CONFIG_HOME` pinning, whereas
            // legacy `main`-format chamber units only pin `PATH` and must
            // continue restarting cleanly after upgrading (Round 64 P2-1).
            let require_cli_config_env = validate_config_root.is_some();
            let refreshed = verify_effective_systemd_command(
                &label,
                &pre_state,
                sel_path,
                sel_bytes,
                sel_args,
                true,
                require_cli_config_env,
                true,
            )
            .with_context(|| {
                format!(
                    "systemd's cached definition for {label} does not match validated unit {}; \
                     run `systemctl --user daemon-reload` or reinstall before restarting",
                    sel_path.display()
                )
            })?;
            // Reject an operator-initiated shutdown observed on the post-`busctl`
            // refresh so `systemctl restart` cannot reverse `deactivating` (Round 54 P2-7).
            if refreshed.active_state == "deactivating" {
                return Err(anyhow::Error::new(ServiceShutdownInProgressError(
                    anyhow::anyhow!(
                        "systemd --user reports {label} entered deactivating (shutting down) during restart verification; \
                         refusing restart to preserve operator-initiated shutdown"
                    ),
                )));
            }
        } else {
            if let Some(parent_dir) = existing.first().and_then(|p| p.parent()) {
                ensure_systemd_unit_dir_in_manager_unit_path_in(
                    parent_dir,
                    manager_unit_paths.as_deref(),
                )?;
            }
            if before_activate.is_some() {
                let (ref sel_path, ref sel_bytes) = existing_with_bytes[0];
                let (_, exec_env) = extract_systemd_unit_exec_env_strict(sel_path, sel_bytes)?;
                verified_chamber_exec_env = Some(exec_env);
            }
        }
        let mut queried_manager_env = false;
        if let Some(ref mut exec_env) = verified_chamber_exec_env {
            // When a chamber unit omits `CRYO_CHAMBER_DIR`, `XDG_STATE_HOME`,
            // or `XDG_DATA_HOME`, inspect `systemd --user` Manager.Environment
            // so inherited values pointing at another chamber or using invalid
            // relative XDG paths cannot bypass restart preflight (Round 65
            // P2-7, Round 66 P2-10).
            if exec_env.chamber_dir_env.is_none()
                || exec_env.xdg_state_home.is_none()
                || exec_env.xdg_data_home.is_none()
            {
                let manager_env = query_systemd_manager_env(true).with_context(|| {
                    format!(
                        "failed to inspect systemd --user Manager.Environment to verify effective \
                         inherited environment for chamber service {label}"
                    )
                })?;
                queried_manager_env = true;
                if exec_env.chamber_dir_env.is_none() {
                    if let Some(inherited) = manager_env.get(crate::CHAMBER_DIR_ENV) {
                        exec_env.chamber_dir_env = Some(PathBuf::from(inherited));
                    }
                }
                if exec_env.xdg_state_home.is_none() {
                    exec_env.xdg_state_home = manager_env.get("XDG_STATE_HOME").cloned();
                }
                if exec_env.xdg_data_home.is_none() {
                    exec_env.xdg_data_home = manager_env.get("XDG_DATA_HOME").cloned();
                }
            }
        }
        // Re-verify validated `cryohub.toml` bytes/identity, pinned original
        // configuration directory identity, and runtime config invariants AFTER
        // all blocking `systemctl`/`busctl` inspections, AND repeat the cheap
        // config identity/bytes check AFTER `validate` returns (since `validate`
        // can block up to 5s in token synchronization) (Round 54 P2-3, Round 55
        // P2-4/P3-2, Round 68 P2-20).
        let recheck_validated_config_files = || -> Result<()> {
            if validate_config_root.is_some() {
                let caller_cfg_dir =
                    PathBuf::from(crate::hub::paths::resolved_config_root_checked()?).join("cryo");
                for (_, pinned_cfg_dir, cfg_file, exp_snapshot) in &validated_configs {
                    pinned_cfg_dir.verify_unchanged(&caller_cfg_dir)?;
                    let cur_snapshot = crate::persistence::read_regular_file_bounded(
                        cfg_file,
                        "cryohub.toml",
                        crate::persistence::MAX_CONFIG_FILE_BYTES,
                    )?;
                    if cur_snapshot != *exp_snapshot {
                        anyhow::bail!(
                            "Configuration file {} changed during restart verification; retry `cryohub restart`",
                            cfg_file.display()
                        );
                    }
                }
            }
            Ok(())
        };
        if let Some(validate) = validate_config_root {
            recheck_validated_config_files()?;
            for (installed_cfg, _, _, _) in &validated_configs {
                validate(installed_cfg)?;
            }
            recheck_validated_config_files()?;
        }
        if let Some(preflight) = before_activate {
            let installed_exec_env = verified_chamber_exec_env.as_ref().ok_or_else(|| {
                anyhow::anyhow!(
                    "failed to verify effective execution environment for installed systemd service {label}"
                )
            })?;
            preflight(installed_exec_env)?;
        }
        // Refresh systemd manager ownership, cached definition, and shutdown
        // (`deactivating`) state AFTER blocking `Manager.Environment` queries
        // or potentially blocking hub token-store validation callbacks so an
        // intervening operator shutdown or loaded-definition change can never
        // be reversed by `systemctl restart` (Round 67 P2-14, Round 68 P2-20,
        // Round 68 P2-22).
        if queried_manager_env || validate_config_root.is_some() {
            let post_env_state = systemd_unit_state(&label, true)?;
            ensure_systemd_unit_provenance(&label, &post_env_state, &existing)?;
            if post_env_state.active_state == "deactivating" {
                return Err(anyhow::Error::new(ServiceShutdownInProgressError(
                    anyhow::anyhow!(
                        "systemd --user reports {label} entered deactivating (shutting down) during restart verification; \
                         refusing restart to preserve operator-initiated shutdown"
                    ),
                )));
            }
            if post_env_state.need_daemon_reload {
                anyhow::bail!(
                    "systemd reports NeedDaemonReload=yes for {label} after restart verification; \
                     run `systemctl --user daemon-reload` before restarting"
                );
            }
            if post_env_state.load_state == "loaded" {
                let fp = post_env_state.fragment_path.as_deref().ok_or_else(|| {
                    anyhow::anyhow!(
                        "systemd reported LoadState=loaded for {label} with no FragmentPath"
                    )
                })?;
                let fp_path = Path::new(fp);
                let sel_idx = existing_with_bytes
                    .iter()
                    .position(|(p, _)| same_existing_service_file_no_follow(fp_path, p))
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "systemd FragmentPath '{fp}' for {label} changed during restart verification"
                        )
                    })?;
                let (ref sel_path, ref sel_bytes) = existing_with_bytes[sel_idx];
                let (sel_args, mut refreshed_exec_env) =
                    extract_systemd_unit_exec_env_strict(sel_path, sel_bytes)?;
                // Query systemd `Manager.Environment` BEFORE the final
                // `verify_effective_systemd_command` / `deactivating` check so
                // no blocking manager query runs after the last shutdown check
                // (Round 68 P2-22, Round 69 P2-16).
                if let Some(ref verified_env) = verified_chamber_exec_env {
                    if queried_manager_env {
                        let mgr_env = query_systemd_manager_env(true)?;
                        if refreshed_exec_env.chamber_dir_env.is_none() {
                            if let Some(val) = mgr_env
                                .get(crate::CHAMBER_DIR_ENV)
                                .filter(|v| !v.is_empty())
                            {
                                refreshed_exec_env.chamber_dir_env = Some(PathBuf::from(val));
                            }
                        }
                        if refreshed_exec_env.xdg_state_home.is_none() {
                            refreshed_exec_env.xdg_state_home =
                                mgr_env.get("XDG_STATE_HOME").cloned();
                        }
                        if refreshed_exec_env.xdg_data_home.is_none() {
                            refreshed_exec_env.xdg_data_home =
                                mgr_env.get("XDG_DATA_HOME").cloned();
                        }
                    }
                    if refreshed_exec_env != *verified_env {
                        anyhow::bail!(
                            "effective systemd execution environment for {label} changed during restart verification; \
                             refusing restart"
                        );
                    }
                }
                let refreshed = verify_effective_systemd_command(
                    &label,
                    &post_env_state,
                    sel_path,
                    sel_bytes,
                    &sel_args,
                    true,
                    validate_config_root.is_some(),
                    true,
                )?;
                if refreshed.active_state == "deactivating" {
                    return Err(anyhow::Error::new(ServiceShutdownInProgressError(
                        anyhow::anyhow!(
                            "systemd --user reports {label} entered deactivating (shutting down) immediately before restart; \
                             refusing restart to preserve operator-initiated shutdown"
                        ),
                    )));
                }
            }
            // Repeat cheap local checks AFTER the final blocking manager
            // refresh so no stale config/chamber/runner window sits before
            // `systemctl restart` (Round 68 P2-20, Round 68 P2-22).
            recheck_validated_config_files()?;
            if let Some(preflight) = before_activate {
                let installed_exec_env = verified_chamber_exec_env.as_ref().ok_or_else(|| {
                    anyhow::anyhow!(
                        "failed to verify effective execution environment for installed systemd service {label}"
                    )
                })?;
                preflight(installed_exec_env)?;
            }
        }
    } else if let Some(preflight) = before_activate {
        let installed_exec_env = verified_chamber_exec_env.as_ref().ok_or_else(|| {
            anyhow::anyhow!(
                "failed to verify effective execution environment for installed systemd service {label}"
            )
        })?;
        preflight(installed_exec_env)?;
    }
    verify_systemd_files_intact(&label, &existing_with_ids, &existing_with_bytes, "restart")?;

    let mut cmd = std::process::Command::new("systemctl");
    cmd.args(["--user", "restart", &label]);
    let out = run_service_cmd(&mut cmd, true, "systemctl --user restart")?;
    if !out.status.success() {
        anyhow::bail!("systemctl restart failed");
    }
    // For hub restarts (`Type=simple` units can exit `systemctl restart` with 0
    // before exec fails or the process exits immediately), confirm bounded,
    // cancellation-aware post-restart ownership and a live running PID
    // (Round 56 P2-5).
    if validate_config_root.is_some() {
        #[cfg(test)]
        let convergence_timeout = std::time::Duration::from_millis(600);
        #[cfg(not(test))]
        let convergence_timeout = std::time::Duration::from_secs(3);
        let deadline = std::time::Instant::now() + convergence_timeout;
        let mut last_observed: Option<(String, u32)> = None;
        loop {
            if crate::process::is_mutation_cancelled() {
                anyhow::bail!(
                    "Interrupted by {} while waiting for restarted service {label} to become active",
                    crate::process::mutation_cancel_signal_name()
                );
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                if let Some((ref st, pid)) = last_observed {
                    anyhow::bail!(
                        "systemctl restart exited 0 for {label}, but service is not running \
                         within {:?} (ActiveState={st}, MainPID={pid})",
                        convergence_timeout
                    );
                }
                anyhow::bail!(
                    "systemctl restart exited 0 for {label}, but no active running service with a live PID was confirmed within {:?}",
                    convergence_timeout
                );
            }
            let remaining = deadline
                .saturating_duration_since(now)
                .min(SERVICE_CMD_TIMEOUT);
            let post_state = match systemd_unit_state_with_timeout(&label, remaining, true) {
                Ok(st) => st,
                Err(e) => {
                    if crate::process::is_mutation_cancelled() {
                        anyhow::bail!(
                            "Interrupted by {} while waiting for restarted service {label} to become active",
                            crate::process::mutation_cancel_signal_name()
                        );
                    }
                    if !is_shutdown_in_progress_error(&e) && std::time::Instant::now() >= deadline {
                        if let Some((ref st, pid)) = last_observed {
                            anyhow::bail!(
                                "systemctl restart exited 0 for {label}, but service is not running \
                                 within {:?} (ActiveState={st}, MainPID={pid}; timed out: {e:#})",
                                convergence_timeout
                            );
                        }
                        anyhow::bail!(
                            "systemctl restart exited 0 for {label}, but post-restart liveness check timed out within {:?}: {e:#}",
                            convergence_timeout
                        );
                    }
                    return Err(e).with_context(|| {
                        format!("Failed to verify post-restart systemd unit state for {label}")
                    });
                }
            };
            last_observed = Some((post_state.active_state.clone(), post_state.main_pid));
            verify_systemd_files_intact(
                &label,
                &existing_with_ids,
                &existing_with_bytes,
                "post-restart verification",
            )?;
            ensure_systemd_unit_provenance(&label, &post_state, &existing)?;
            ensure_no_linked_or_symlinked_systemd_unit(&label, &post_state, &existing)?;
            if post_state.active_state == "deactivating" {
                return Err(anyhow::Error::new(ServiceShutdownInProgressError(
                    anyhow::anyhow!(
                        "systemd --user reports {label} is deactivating after restart; \
                         refusing to report success while shutdown is in progress"
                    ),
                )));
            }
            if post_state.active_state == "failed" {
                anyhow::bail!(
                    "systemctl restart left {label} in failed state (MainPID {})",
                    post_state.main_pid
                );
            }
            if post_state.need_daemon_reload {
                anyhow::bail!(
                    "systemd reports NeedDaemonReload=yes for {label} after restart \
                     (pending unit or drop-in changes appeared during restart)"
                );
            }
            if !post_state.drop_in_paths.is_empty() {
                verify_harmless_policy_only_systemd_dropins(&post_state.drop_in_paths)?;
            }
            if crate::process::is_mutation_cancelled() {
                anyhow::bail!(
                    "Interrupted by {} while waiting for restarted service {label} to become active",
                    crate::process::mutation_cancel_signal_name()
                );
            }
            if std::time::Instant::now() > deadline {
                anyhow::bail!(
                    "systemctl restart exited 0 for {label}, but post-restart liveness check exceeded {:?} \
                     (ActiveState={}, MainPID={})",
                    convergence_timeout,
                    post_state.active_state,
                    post_state.main_pid
                );
            }
            if post_state.active_state == "active" && post_state.main_pid > 0 {
                // Revalidate manager-reported and on-disk drop-ins AND
                // systemd's actual manager-loaded `ExecStartEx`, `Environment`,
                // and hooks via `busctl` under the remaining convergence budget
                // BEFORE accepting success (Round 57 P2-9).
                let post_unit_paths_timeout =
                    remaining_systemd_cmd_timeout(Some(deadline), "busctl Manager UnitPath")?;
                let post_manager_unit_paths =
                    query_systemd_manager_unit_paths_with_timeout(post_unit_paths_timeout, true)?;
                let mut post_dropins = post_state.drop_in_paths.clone();
                for dp in discover_on_disk_systemd_dropins_with_manager_paths(
                    &label,
                    post_manager_unit_paths.as_deref(),
                )? {
                    if !post_dropins.contains(&dp) {
                        post_dropins.push(dp);
                    }
                }
                if !post_dropins.is_empty() {
                    verify_harmless_policy_only_systemd_dropins(&post_dropins)?;
                }
                let fp = post_state.fragment_path.as_deref().ok_or_else(|| {
                    anyhow::anyhow!(
                        "systemd reported ActiveState=active for {label} after restart with no FragmentPath"
                    )
                })?;
                let fp_path = Path::new(fp);
                let sel_idx = existing_with_bytes
                    .iter()
                    .position(|(p, _)| same_existing_service_file_no_follow(fp_path, p))
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "systemd FragmentPath '{fp}' for {label} after restart does not match any verified local unit"
                        )
                    })?;
                let (ref sel_path, ref sel_bytes) = existing_with_bytes[sel_idx];
                let (_, ref sel_args) = validated_exec_args[sel_idx];
                let refreshed = verify_effective_systemd_command_with_mode_and_deadline(
                    &label,
                    &post_state,
                    sel_path,
                    sel_bytes,
                    sel_args,
                    true,
                    ConfigEnvMatchMode::RequirePinned { expected_dir: None },
                    Some(deadline),
                    true,
                )
                .with_context(|| {
                    format!(
                        "post-restart effective systemd definition for {label} no longer matches validated unit {}",
                        sel_path.display()
                    )
                })?;
                if refreshed.active_state == "deactivating" {
                    return Err(anyhow::Error::new(ServiceShutdownInProgressError(
                        anyhow::anyhow!(
                            "systemd --user reports {label} entered deactivating during post-restart verification"
                        ),
                    )));
                }
                if refreshed.active_state == "failed" {
                    anyhow::bail!(
                        "systemctl restart left {label} in failed state during post-restart verification (MainPID {})",
                        refreshed.main_pid
                    );
                }
                verify_systemd_files_intact(
                    &label,
                    &existing_with_ids,
                    &existing_with_bytes,
                    "post-restart final verification",
                )?;
                if crate::process::is_mutation_cancelled() {
                    anyhow::bail!(
                        "Interrupted by {} while verifying restarted service {label}",
                        crate::process::mutation_cancel_signal_name()
                    );
                }
                if std::time::Instant::now() > deadline {
                    anyhow::bail!(
                        "systemctl restart exited 0 for {label}, but post-restart effective-definition verification exceeded {:?} \
                         (ActiveState={}, MainPID={})",
                        convergence_timeout,
                        refreshed.active_state,
                        refreshed.main_pid
                    );
                }
                if refreshed.active_state == "active" && refreshed.main_pid > 0 {
                    break;
                }
                last_observed = Some((refreshed.active_state, refreshed.main_pid));
            }
            let now_after = std::time::Instant::now();
            if now_after >= deadline {
                anyhow::bail!(
                    "systemctl restart exited 0 for {label}, but service is not running \
                     (ActiveState={}, MainPID={})",
                    post_state.active_state,
                    post_state.main_pid
                );
            }
            let sleep_for = std::time::Duration::from_millis(50)
                .min(deadline.saturating_duration_since(now_after));
            std::thread::sleep(sleep_for);
        }
    }
    Ok(true)
}

pub fn active_pid_checked(label_prefix: &str, dir: &Path) -> Result<Option<u32>> {
    let label = service_label(label_prefix, dir);
    let state = systemd_unit_state(&label, true)?;
    if state.active_state == "deactivating" {
        return Err(anyhow::Error::new(ServiceShutdownInProgressError(
            anyhow::anyhow!(
                "systemd --user reports {label} is currently deactivating (shutting down); \
                 aborting readiness verification to preserve shutdown"
            ),
        )));
    }
    if state.active_state == "active" && state.main_pid > 0 {
        Ok(Some(state.main_pid))
    } else {
        Ok(None)
    }
}

pub fn active_pid(label_prefix: &str, dir: &Path) -> Option<u32> {
    active_pid_checked(label_prefix, dir).ok().flatten()
}

pub fn is_active(label_prefix: &str, dir: &Path) -> bool {
    active_pid(label_prefix, dir).is_some()
}

pub fn is_installed(label_prefix: &str, dir: &Path) -> bool {
    let label = service_label(label_prefix, dir);
    find_existing_systemd_unit(&label).ok().flatten().is_some()
}

pub fn list_installed(label_prefix: &str) -> Vec<InstalledService> {
    let Ok(primary) = systemd_user_unit_dir() else {
        return Vec::new();
    };
    let prefix = format!("com.cryo.{label_prefix}.");
    let suffix = ".service";
    let mut out = list_installed_in(&primary, &prefix, suffix, parse_unit_working_directory);
    if let Some(legacy) = systemd_legacy_unit_dir_for(&primary, dirs::home_dir().as_deref()) {
        for svc in list_installed_in(&legacy, &prefix, suffix, parse_unit_working_directory) {
            if !out.iter().any(|existing| existing.label == svc.label) {
                out.push(svc);
            }
        }
        out.sort_by(|a, b| a.label.cmp(&b.label));
    }
    out
}

pub(super) fn parse_unit_working_directory(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("WorkingDirectory=")?;
        Some(rest.trim().replace("%%", "%"))
    })
}
