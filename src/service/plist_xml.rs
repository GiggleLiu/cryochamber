//! Strict Apple XML PropertyList 1.0 parser and `launchctl print` path helper
//! for verifying and patching macOS LaunchAgent plists.

#[cfg(any(target_os = "macos", test))]
use std::path::{Path, PathBuf};

#[cfg(target_os = "macos")]
use super::daemon_args::parse_daemon_args;
#[cfg(any(target_os = "macos", test))]
use super::daemon_args::{unit_config_env_matches_cli, validate_and_ensure_daemon_public_args};
#[cfg(target_os = "macos")]
use super::InstalledDaemonConfig;

/// Top-level properties parsed from `launchctl print gui/<uid>/<label>` at
/// brace depth 1 (plus top-level `arguments = { ... }` and `environment = { ... }`
/// blocks at brace depth 2).
#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct LaunchctlPrintInfo {
    pub(super) path: Option<PathBuf>,
    pub(super) state: Option<String>,
    pub(super) program: Option<String>,
    pub(super) working_directory: Option<PathBuf>,
    pub(super) working_directory_invalid: bool,
    pub(super) arguments: Option<Vec<String>>,
    pub(super) environment: Option<std::collections::BTreeMap<String, String>>,
    pub(super) inherited_environment: Option<std::collections::BTreeMap<String, String>>,
    pub(super) inherited_environment_invalid: bool,
}

#[cfg(any(target_os = "macos", test))]
impl LaunchctlPrintInfo {
    /// True when `launchctl print` explicitly reports a non-running top-level
    /// `state` (such as `not running`, `waiting`, or `spawn scheduled`).
    pub(super) fn reports_not_running(&self) -> bool {
        self.state
            .as_deref()
            .is_some_and(|s| !s.trim().eq_ignore_ascii_case("running"))
    }
}

/// Extract top-level `path`, `state`, `program`, `arguments`, and `environment`
/// properties from `launchctl print gui/<uid>/<label>` so macOS provenance and
/// pre-kickstart/install checks verify local plist ownership, liveness, AND
/// that launchd's cached job environment/arguments/program match the on-disk
/// plist, failing closed on duplicate keys, unclosed blocks, or malformed
/// entries (Round 41 P2-2, Round 50 P2-5, Round 51 P2-6).
#[cfg(any(target_os = "macos", test))]
pub(super) fn parse_launchctl_print_info(output: &str) -> LaunchctlPrintInfo {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum ActiveBlock {
        None,
        Arguments,
        Environment,
        InheritedEnvironment,
    }

    let mut info = LaunchctlPrintInfo::default();
    let mut depth: usize = 0;
    let mut saw_top_block = false;
    let mut block = ActiveBlock::None;
    let mut saw_path = false;
    let mut path_valid = true;
    let mut saw_state = false;
    let mut state_valid = true;
    let mut saw_program = false;
    let mut program_valid = true;
    let mut saw_working_dir = false;
    let mut working_dir_valid = true;
    let mut saw_arguments = false;
    let mut arguments_valid = true;
    let mut arguments_buf: Vec<String> = Vec::new();
    let mut saw_environment = false;
    let mut environment_valid = true;
    let mut environment_buf = std::collections::BTreeMap::new();
    let mut saw_inherited_environment = false;
    let mut inherited_environment_valid = true;
    let mut inherited_environment_buf = std::collections::BTreeMap::new();

    for line in output.lines() {
        let raw_line = line.trim_end_matches('\r');
        let trimmed = raw_line.trim();
        let in_flat_value_block = depth == 2 && block != ActiveBlock::None;
        let is_closing_brace = if in_flat_value_block && raw_line.starts_with("\t\t") {
            false
        } else if trimmed == "}" {
            true
        } else if trimmed.starts_with('}') {
            // Multiple braces or trailing tokens on a structural closing line
            // (e.g. `}}` or `\t}}`) are structurally invalid — fail closed
            // while preserving double-tabbed literal arguments (Round 52 P3-2,
            // Round 53 P3-4).
            path_valid = false;
            state_valid = false;
            program_valid = false;
            working_dir_valid = false;
            arguments_valid = false;
            environment_valid = false;
            inherited_environment_valid = false;
            break;
        } else {
            false
        };
        if is_closing_brace {
            if depth == 0 {
                // Unexpected extra closing brace — fail closed on structural integrity.
                path_valid = false;
                state_valid = false;
                program_valid = false;
                working_dir_valid = false;
                arguments_valid = false;
                environment_valid = false;
                inherited_environment_valid = false;
                break;
            }
            if depth == 2 {
                match block {
                    ActiveBlock::Arguments => {
                        if arguments_valid {
                            info.arguments = Some(std::mem::take(&mut arguments_buf));
                        }
                    }
                    ActiveBlock::Environment => {
                        if environment_valid {
                            info.environment = Some(std::mem::take(&mut environment_buf));
                        }
                    }
                    ActiveBlock::InheritedEnvironment => {
                        if inherited_environment_valid {
                            info.inherited_environment =
                                Some(std::mem::take(&mut inherited_environment_buf));
                        }
                    }
                    ActiveBlock::None => {}
                }
                block = ActiveBlock::None;
            }
            depth = depth.saturating_sub(1);
            continue;
        }
        if depth == 1 {
            let stripped = raw_line.trim_start_matches(['\t', ' ']);
            if let Some(rest) = stripped.strip_prefix("path = ") {
                if saw_path || rest.is_empty() {
                    path_valid = false;
                    info.path = None;
                } else {
                    saw_path = true;
                    info.path = Some(PathBuf::from(rest));
                }
            } else if let Some(rest) = trimmed.strip_prefix("state = ") {
                if saw_state || rest.is_empty() {
                    state_valid = false;
                    info.state = None;
                } else {
                    saw_state = true;
                    info.state = Some(rest.to_string());
                }
            } else if let Some(rest) = stripped.strip_prefix("program = ") {
                if saw_program || rest.is_empty() {
                    program_valid = false;
                    info.program = None;
                } else {
                    saw_program = true;
                    info.program = Some(rest.to_string());
                }
            } else if let Some(rest_raw) = stripped.strip_prefix("working directory =") {
                // Match `working directory =` independently of trailing spaces
                // so empty lines (e.g. `\tworking directory =`) are tracked as
                // invalid instead of silently ignored (Round 66 P3-2).
                let valid_sep = rest_raw.is_empty() || rest_raw.starts_with(' ');
                let rest = rest_raw.strip_prefix(' ').unwrap_or(rest_raw);
                if !valid_sep || saw_working_dir || rest.trim().is_empty() || rest == "(null)" {
                    working_dir_valid = false;
                    info.working_directory = None;
                } else {
                    saw_working_dir = true;
                    info.working_directory = Some(PathBuf::from(rest));
                }
            }
        } else if in_flat_value_block {
            // Entries inside `arguments = { ... }` and `environment = { ... }`
            // are flat string values, so literal `{` / `}` characters (e.g.
            // `PATH => /opt/{stable}/bin` or `--fmt={x}`) are valid data and
            // must NOT be treated as structural braces (Round 52 P3-2).
            match block {
                ActiveBlock::Arguments => {
                    if let Some(arg) = raw_line.strip_prefix("\t\t") {
                        arguments_buf.push(arg.to_string());
                    } else if !trimmed.is_empty() {
                        arguments_buf.push(raw_line.trim_start_matches(['\t', ' ']).to_string());
                    } else {
                        // Unindented blank line inside `arguments = { ... }` is structurally ambiguous.
                        arguments_valid = false;
                    }
                }
                ActiveBlock::Environment | ActiveBlock::InheritedEnvironment => {
                    let entry = raw_line
                        .strip_prefix("\t\t")
                        .unwrap_or_else(|| raw_line.trim_start_matches(['\t', ' ']));
                    let parsed_pair = if let Some((k, v)) = entry.split_once(" => ") {
                        Some((k, v))
                    } else {
                        entry.strip_suffix(" =>").map(|k| (k, ""))
                    };
                    let (target_buf, target_valid) = match block {
                        ActiveBlock::Environment => (&mut environment_buf, &mut environment_valid),
                        ActiveBlock::InheritedEnvironment => (
                            &mut inherited_environment_buf,
                            &mut inherited_environment_valid,
                        ),
                        _ => unreachable!(),
                    };
                    if let Some((key, val)) = parsed_pair {
                        if key.is_empty()
                            || key.chars().any(char::is_whitespace)
                            || target_buf
                                .insert(key.to_string(), val.to_string())
                                .is_some()
                        {
                            *target_valid = false;
                        }
                    } else {
                        *target_valid = false;
                    }
                }
                ActiveBlock::None => {}
            }
            continue;
        }
        if trimmed.ends_with('{') {
            if depth == 0 {
                if saw_top_block {
                    // Second top-level block is structurally ambiguous — fail closed.
                    path_valid = false;
                    state_valid = false;
                    program_valid = false;
                    working_dir_valid = false;
                    arguments_valid = false;
                    environment_valid = false;
                    inherited_environment_valid = false;
                } else {
                    saw_top_block = true;
                }
            } else if depth == 1 {
                if trimmed == "arguments = {" {
                    if saw_arguments {
                        arguments_valid = false;
                        info.arguments = None;
                    } else {
                        saw_arguments = true;
                        block = ActiveBlock::Arguments;
                    }
                } else if trimmed == "environment = {" {
                    if saw_environment {
                        environment_valid = false;
                        info.environment = None;
                    } else {
                        saw_environment = true;
                        block = ActiveBlock::Environment;
                    }
                } else if trimmed == "inherited environment = {" {
                    if saw_inherited_environment {
                        inherited_environment_valid = false;
                        info.inherited_environment = None;
                    } else {
                        saw_inherited_environment = true;
                        block = ActiveBlock::InheritedEnvironment;
                    }
                }
            }
            depth += 1;
        }
    }
    if !saw_top_block || depth != 0 {
        path_valid = false;
        program_valid = false;
        working_dir_valid = false;
        arguments_valid = false;
        environment_valid = false;
        inherited_environment_valid = false;
    }
    if !path_valid {
        info.path = None;
    }
    if !state_valid {
        info.state = None;
    }
    if !program_valid {
        info.program = None;
    }
    if !working_dir_valid {
        info.working_directory = None;
        info.working_directory_invalid = true;
    }
    if !arguments_valid {
        info.arguments = None;
    }
    if !environment_valid {
        info.environment = None;
    }
    if !inherited_environment_valid {
        info.inherited_environment = None;
        info.inherited_environment_invalid = true;
    }
    info
}

/// Extract the top-level `path = <plist_path>` property from
/// `launchctl print gui/<uid>/<label>` so macOS snapshot, install, restart,
/// uninstall, and restore can verify that a tracked job originates from our
/// local LaunchAgent plist.
#[cfg(test)]
pub(super) fn parse_launchctl_print_path(output: &str) -> Option<PathBuf> {
    parse_launchctl_print_info(output).path
}

#[cfg(any(target_os = "macos", test))]
fn xml_unescape_strict(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp..];
        let semi = after.find(';')?;
        let entity = &after[..=semi];
        match entity {
            "&amp;" => out.push('&'),
            "&lt;" => out.push('<'),
            "&gt;" => out.push('>'),
            "&quot;" => out.push('"'),
            "&apos;" => out.push('\''),
            _ => return None,
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    Some(out)
}

#[cfg(any(target_os = "macos", test))]
enum PlistValue {
    String {
        val: String,
        end_offset: usize,
    },
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Bool(bool),
    Array(Vec<PlistValue>),
    Dict(Vec<(String, PlistValue)>),
    Other,
}

#[cfg(any(target_os = "macos", test))]
struct PlistParser<'a> {
    text: &'a str,
    pos: usize,
}

#[cfg(any(target_os = "macos", test))]
impl<'a> PlistParser<'a> {
    fn skip_ws(&mut self) {
        let rem = &self.text[self.pos..];
        let trimmed = rem.trim_start_matches(char::is_whitespace);
        self.pos += rem.len() - trimmed.len();
    }

    fn consume_lit(&mut self, lit: &str) -> bool {
        if self.text[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            true
        } else {
            false
        }
    }

    fn parse_text_element(&mut self, tag: &str) -> Option<(String, usize)> {
        let open = format!("<{tag}>");
        let empty = format!("<{tag}/>");
        if self.consume_lit(&empty) {
            return Some((String::new(), self.pos));
        }
        if !self.consume_lit(&open) {
            return None;
        }
        let close = format!("</{tag}>");
        let rel = self.text[self.pos..].find(&close)?;
        let raw = &self.text[self.pos..self.pos + rel];
        if raw.contains('<') {
            return None;
        }
        let val = xml_unescape_strict(raw)?;
        self.pos += rel + close.len();
        Some((val, self.pos))
    }

    fn parse_dict(&mut self, depth: usize) -> Option<Vec<(String, PlistValue)>> {
        if depth > 32 {
            return None;
        }
        self.skip_ws();
        if self.consume_lit("<dict/>") {
            return Some(Vec::new());
        }
        if !self.consume_lit("<dict>") {
            return None;
        }
        let mut entries = Vec::new();
        loop {
            self.skip_ws();
            if self.consume_lit("</dict>") {
                return Some(entries);
            }
            let (key, _) = self.parse_text_element("key")?;
            let val = self.parse_value(depth + 1)?;
            entries.push((key, val));
        }
    }

    fn parse_array(&mut self, depth: usize) -> Option<Vec<PlistValue>> {
        if depth > 32 {
            return None;
        }
        self.skip_ws();
        if self.consume_lit("<array/>") {
            return Some(Vec::new());
        }
        if !self.consume_lit("<array>") {
            return None;
        }
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            if self.consume_lit("</array>") {
                return Some(items);
            }
            items.push(self.parse_value(depth + 1)?);
        }
    }

    fn parse_value(&mut self, depth: usize) -> Option<PlistValue> {
        if depth > 32 {
            return None;
        }
        self.skip_ws();
        let rem = &self.text[self.pos..];
        if rem.starts_with("<string>") || rem.starts_with("<string/>") {
            let (val, end_offset) = self.parse_text_element("string")?;
            Some(PlistValue::String { val, end_offset })
        } else if rem.starts_with("<array>") || rem.starts_with("<array/>") {
            Some(PlistValue::Array(self.parse_array(depth + 1)?))
        } else if rem.starts_with("<dict>") || rem.starts_with("<dict/>") {
            Some(PlistValue::Dict(self.parse_dict(depth + 1)?))
        } else if self.consume_lit("<true/>") {
            Some(PlistValue::Bool(true))
        } else if self.consume_lit("<false/>") {
            Some(PlistValue::Bool(false))
        } else if rem.starts_with("<integer>") || rem.starts_with("<integer/>") {
            let _ = self.parse_text_element("integer")?;
            Some(PlistValue::Other)
        } else if rem.starts_with("<real>") || rem.starts_with("<real/>") {
            let _ = self.parse_text_element("real")?;
            Some(PlistValue::Other)
        } else if rem.starts_with("<date>") || rem.starts_with("<date/>") {
            let _ = self.parse_text_element("date")?;
            Some(PlistValue::Other)
        } else if rem.starts_with("<data>") || rem.starts_with("<data/>") {
            let _ = self.parse_text_element("data")?;
            Some(PlistValue::Other)
        } else {
            None
        }
    }

    fn parse_top_level_dict(&mut self) -> Option<Vec<(String, PlistValue)>> {
        self.skip_ws();
        if self.consume_lit("<?xml") {
            let end = self.text[self.pos..].find("?>")?;
            self.pos += end + 2;
            self.skip_ws();
        }
        if self.consume_lit("<!DOCTYPE") {
            let end = self.text[self.pos..].find('>')?;
            if self.text[self.pos..self.pos + end].contains('[') {
                return None;
            }
            self.pos += end + 1;
            self.skip_ws();
        }
        if !self.consume_lit("<plist") {
            return None;
        }
        let open_end = self.text[self.pos..].find('>')?;
        if self.text[self.pos..self.pos + open_end].contains('<') {
            return None;
        }
        self.pos += open_end + 1;
        let dict = self.parse_dict(0)?;
        self.skip_ws();
        if !self.consume_lit("</plist>") {
            return None;
        }
        self.skip_ws();
        if self.pos != self.text.len() {
            return None;
        }
        Some(dict)
    }
}

/// Extract top-level `ProgramArguments` string list from a strict XML plist
/// (returning `(args, daemon_end_offset, env_matches_current_config)`),
/// rejecting XML comments/entities/CDATA, duplicate top-level keys, and any
/// top-level `Program` override key.
#[cfg(any(target_os = "macos", test))]
fn parse_launchd_plist_program_args_with_offset(
    bytes: &[u8],
) -> Option<(Vec<String>, Option<usize>, bool)> {
    let text = std::str::from_utf8(bytes).ok()?;
    if text.contains("<!--") || text.contains("<!ENTITY") || text.contains("<![CDATA[") {
        return None;
    }

    let mut parser = PlistParser { text, pos: 0 };
    let top_entries = parser.parse_top_level_dict()?;

    let mut seen_keys = std::collections::HashSet::new();
    let mut program_args_items: Option<&[PlistValue]> = None;
    let mut env_valid = true;
    let mut unit_xdg: Option<&str> = None;
    for (key, val) in &top_entries {
        if !seen_keys.insert(key.as_str()) {
            return None;
        }
        if key == "Program" {
            return None;
        }
        if key == "ProgramArguments" {
            match val {
                PlistValue::Array(items) => program_args_items = Some(items.as_slice()),
                _ => return None,
            }
        }
        if key == "EnvironmentVariables" {
            match val {
                PlistValue::Dict(env_entries) => {
                    let mut seen_env_keys = std::collections::HashSet::new();
                    for (ek, ev) in env_entries {
                        if !seen_env_keys.insert(ek.as_str()) {
                            env_valid = false;
                            break;
                        }
                        if ek == "XDG_CONFIG_HOME" {
                            match ev {
                                PlistValue::String { val, .. } => unit_xdg = Some(val.as_str()),
                                _ => env_valid = false,
                            }
                        } else if ek == "HOME" {
                            env_valid = false;
                        }
                    }
                }
                _ => env_valid = false,
            }
        }
    }
    let env_matches_current_config = env_valid && unit_config_env_matches_cli(unit_xdg);

    let items = program_args_items?;
    let mut args = Vec::with_capacity(items.len());
    let mut daemon_end_offset: Option<usize> = None;
    for (idx, item) in items.iter().enumerate() {
        let PlistValue::String { val, end_offset } = item else {
            return None;
        };
        if idx == 1 {
            daemon_end_offset = Some(*end_offset);
        }
        args.push(val.clone());
    }
    Some((args, daemon_end_offset, env_matches_current_config))
}

/// Return whether a strict XML PropertyList 1.0 launchd plist may automatically
/// start a process when loaded via `launchctl load` (`RunAtLoad = true`,
/// `KeepAlive = true`, or a conditional `KeepAlive` dictionary such as
/// `{SuccessfulExit = false}` which implies `RunAtLoad` per `launchd.plist(5)`).
/// Returns `None` if the plist cannot be parsed strictly so callers can fail
/// closed (Round 57 P2-10, Round 58 P2-6).
#[cfg(target_os = "macos")]
pub(super) fn launchd_plist_auto_starts_on_load(bytes: &[u8]) -> Option<bool> {
    let text = std::str::from_utf8(bytes).ok()?;
    if text.contains("<!--") || text.contains("<!ENTITY") || text.contains("<![CDATA[") {
        return None;
    }
    let mut parser = PlistParser { text, pos: 0 };
    let top_entries = parser.parse_top_level_dict()?;
    let mut seen_keys = std::collections::HashSet::new();
    let mut auto_starts = false;
    for (key, val) in &top_entries {
        if !seen_keys.insert(key.as_str()) {
            return None;
        }
        if key == "RunAtLoad" && !matches!(val, PlistValue::Bool(false)) {
            auto_starts = true;
        }
        if key == "KeepAlive" {
            match val {
                PlistValue::Bool(false) => {}
                PlistValue::Dict(entries) if entries.is_empty() => {}
                _ => auto_starts = true,
            }
        }
    }
    Some(auto_starts)
}

/// Extract top-level `Label` string from a strict XML PropertyList 1.0 launchd
/// plist, rejecting XML comments/entities/CDATA, duplicate top-level keys, and
/// non-string or empty values (Round 27 P2-7).
#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
pub(super) fn extract_launchd_plist_label(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    if text.contains("<!--") || text.contains("<!ENTITY") || text.contains("<![CDATA[") {
        return None;
    }

    let mut parser = PlistParser { text, pos: 0 };
    let top_entries = parser.parse_top_level_dict()?;

    let mut seen_keys = std::collections::HashSet::new();
    let mut label: Option<String> = None;
    for (key, val) in &top_entries {
        if !seen_keys.insert(key.as_str()) {
            return None;
        }
        if key == "Label" {
            match val {
                PlistValue::String { val, .. } if !val.is_empty() => label = Some(val.clone()),
                _ => return None,
            }
        }
    }
    label
}

/// Verify that a launchd XML plist's `EnvironmentVariables` pins an explicit,
/// absolute `XDG_CONFIG_HOME` (without overriding `HOME`) that currently
/// resolves to BOTH the CLI configuration directory AND `expected_cfg_dir`
/// (catching symlink repointing before or after launchd activation)
/// (Round 31 P1-2).
#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LaunchdPlistConfigDirCheck {
    Matched,
    LegacyUnpinned,
    Mismatched,
}

#[cfg(all(test, target_os = "linux"))]
pub(super) fn verify_launchd_plist_config_dir_matches(
    bytes: &[u8],
    expected_cfg_dir: &Path,
) -> bool {
    check_launchd_plist_config_dir(bytes, expected_cfg_dir) == LaunchdPlistConfigDirCheck::Matched
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn check_launchd_plist_config_dir(
    bytes: &[u8],
    expected_cfg_dir: &Path,
) -> LaunchdPlistConfigDirCheck {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return LaunchdPlistConfigDirCheck::Mismatched;
    };
    if text.contains("<!--") || text.contains("<!ENTITY") || text.contains("<![CDATA[") {
        return LaunchdPlistConfigDirCheck::Mismatched;
    }
    let mut parser = PlistParser { text, pos: 0 };
    let Some(top_entries) = parser.parse_top_level_dict() else {
        return LaunchdPlistConfigDirCheck::Mismatched;
    };
    let mut seen_keys = std::collections::HashSet::new();
    let mut unit_xdg: Option<&str> = None;
    for (key, val) in &top_entries {
        if !seen_keys.insert(key.as_str()) {
            return LaunchdPlistConfigDirCheck::Mismatched;
        }
        if key == "EnvironmentVariables" {
            let PlistValue::Dict(env_entries) = val else {
                return LaunchdPlistConfigDirCheck::Mismatched;
            };
            let mut seen_env_keys = std::collections::HashSet::new();
            for (ek, ev) in env_entries {
                if !seen_env_keys.insert(ek.as_str()) {
                    return LaunchdPlistConfigDirCheck::Mismatched;
                }
                if ek == "XDG_CONFIG_HOME" {
                    match ev {
                        PlistValue::String { val, .. } => unit_xdg = Some(val.as_str()),
                        _ => return LaunchdPlistConfigDirCheck::Mismatched,
                    }
                } else if ek == "HOME" {
                    return LaunchdPlistConfigDirCheck::Mismatched;
                }
            }
        }
    }
    if unit_xdg.is_none() {
        return LaunchdPlistConfigDirCheck::LegacyUnpinned;
    }
    if unit_config_env_matches_cli(unit_xdg)
        && super::daemon_args::unit_config_env_matches_dir(unit_xdg, expected_cfg_dir)
    {
        LaunchdPlistConfigDirCheck::Matched
    } else {
        LaunchdPlistConfigDirCheck::Mismatched
    }
}

/// Strictly extract expected `ProgramArguments` and ALL declared
/// `EnvironmentVariables` from a restored launchd XML plist (including legacy
/// `main`-format plists and `--public`-patched plists) so snapshot restoration
/// verifies launchd's cached job definition matches the actual restored plist
/// (Round 53 P2-7).
#[cfg(target_os = "macos")]
pub(super) fn extract_launchd_plist_expected_job(
    bytes: &[u8],
) -> anyhow::Result<(Vec<String>, std::collections::BTreeMap<String, String>)> {
    let (args, env_vars, _) = extract_launchd_plist_expected_job_with_working_dir(bytes)?;
    Ok((args, env_vars))
}

#[cfg(target_os = "macos")]
#[allow(clippy::type_complexity)]
pub(super) fn extract_launchd_plist_expected_job_with_working_dir(
    bytes: &[u8],
) -> anyhow::Result<(
    Vec<String>,
    std::collections::BTreeMap<String, String>,
    Option<PathBuf>,
)> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| anyhow::anyhow!("LaunchAgent plist is not valid UTF-8"))?;
    if text.contains("<!--") || text.contains("<!ENTITY") || text.contains("<![CDATA[") {
        anyhow::bail!("LaunchAgent plist contains unsupported XML comments, entities, or CDATA");
    }
    let mut parser = PlistParser { text, pos: 0 };
    let top_entries = parser
        .parse_top_level_dict()
        .ok_or_else(|| anyhow::anyhow!("LaunchAgent plist is not a valid Apple XML plist"))?;
    let mut seen_keys = std::collections::HashSet::new();
    let mut program_args: Option<Vec<String>> = None;
    let mut env_vars = std::collections::BTreeMap::new();
    let mut working_dir: Option<PathBuf> = None;
    for (key, val) in top_entries {
        if !seen_keys.insert(key.clone()) {
            anyhow::bail!("LaunchAgent plist contains duplicate top-level key '{key}'");
        }
        match key.as_str() {
            "Program" => {
                anyhow::bail!("LaunchAgent plist contains unsupported <key>Program</key> override");
            }
            "WorkingDirectory" => {
                let PlistValue::String { val: wd, .. } = val else {
                    anyhow::bail!("LaunchAgent plist WorkingDirectory is not a string");
                };
                if wd.is_empty() {
                    anyhow::bail!("LaunchAgent plist WorkingDirectory is empty");
                }
                working_dir = Some(PathBuf::from(wd));
            }
            "ProgramArguments" => {
                let PlistValue::Array(items) = val else {
                    anyhow::bail!("LaunchAgent plist ProgramArguments is not an array");
                };
                let mut args = Vec::with_capacity(items.len());
                for item in items {
                    let PlistValue::String { val: s, .. } = item else {
                        anyhow::bail!(
                            "LaunchAgent plist ProgramArguments contains non-string item"
                        );
                    };
                    args.push(s);
                }
                if args.is_empty() {
                    anyhow::bail!("LaunchAgent plist ProgramArguments is empty");
                }
                program_args = Some(args);
            }
            "EnvironmentVariables" => {
                let PlistValue::Dict(env_entries) = val else {
                    anyhow::bail!("LaunchAgent plist EnvironmentVariables is not a dictionary");
                };
                for (ek, ev) in env_entries {
                    let PlistValue::String { val: v, .. } = ev else {
                        anyhow::bail!(
                            "LaunchAgent plist EnvironmentVariables['{ek}'] is not a string"
                        );
                    };
                    if env_vars.insert(ek.clone(), v).is_some() {
                        anyhow::bail!(
                            "LaunchAgent plist EnvironmentVariables contains duplicate key '{ek}'"
                        );
                    }
                }
            }
            _ => {}
        }
    }
    let args = program_args
        .ok_or_else(|| anyhow::anyhow!("LaunchAgent plist is missing ProgramArguments"))?;
    Ok((args, env_vars, working_dir))
}

/// Strict parsed specification of an installed macOS LaunchAgent plist used by
/// `cryohub restart` to validate BOTH the on-disk plist AND launchd's cached
/// job definition before kickstarting (Round 49 P2-3, Round 50 P2-4/P2-5/P2-7,
/// Round 51 P2-6).
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LaunchdInstalledDaemonSpec {
    pub(super) daemon_config: InstalledDaemonConfig,
    pub(super) env_vars: std::collections::BTreeMap<String, String>,
    pub(super) program_args: Vec<String>,
}

/// Strictly extract and validate ALL plist-declared runtime environment entries
/// (`PATH`, `XDG_CONFIG_HOME`, `XDG_STATE_HOME`, `XDG_DATA_HOME`, etc.) and
/// `cryohub daemon` arguments from a launchd XML plist before `cryohub restart`:
/// - Rejects malformed XML, comments/entities/CDATA, duplicate keys, `Program`
///   overrides, non-string `EnvironmentVariables`, and `HOME` overrides.
/// - Requires an explicit, non-empty, absolute `XDG_CONFIG_HOME` so legacy
///   plists cannot silently inherit a different config root from launchd
///   (Round 50 P2-4).
/// - Requires explicit `XDG_STATE_HOME` and `XDG_DATA_HOME` pins (either `""`
///   or an absolute path) so launchd cannot inject relative or conflicting
///   state/data roots (Round 50 P2-4/P2-7).
/// - Retains EVERY declared environment entry (including `PATH`) so pre-kickstart
///   verification catches stale cached `PATH` too (Round 51 P2-6).
/// - Strictly parses `ProgramArguments` via [`parse_daemon_args`] so CLI
///   overrides (`--host`, `--port`, `--public`) are overlaid onto
///   `cryohub.toml` before runtime validation (Round 50 P2-7).
#[cfg(target_os = "macos")]
pub(super) fn extract_launchd_plist_installed_daemon_config(
    bytes: &[u8],
) -> anyhow::Result<LaunchdInstalledDaemonSpec> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| anyhow::anyhow!("LaunchAgent plist is not valid UTF-8"))?;
    if text.contains("<!--") || text.contains("<!ENTITY") || text.contains("<![CDATA[") {
        anyhow::bail!(
            "LaunchAgent plist contains unsupported XML comments, entities, or CDATA; \
             cannot verify effective configuration before restart"
        );
    }
    let mut parser = PlistParser { text, pos: 0 };
    let top_entries = parser.parse_top_level_dict().ok_or_else(|| {
        anyhow::anyhow!(
            "LaunchAgent plist could not be strictly parsed; cannot verify effective configuration before restart"
        )
    })?;
    let mut seen_keys = std::collections::HashSet::new();
    let mut env_vars = std::collections::BTreeMap::new();
    let mut program_args_items: Option<&[PlistValue]> = None;

    for (key, val) in &top_entries {
        if !seen_keys.insert(key.as_str()) {
            anyhow::bail!("LaunchAgent plist contains duplicate top-level key '{key}'");
        }
        if key == "Program" {
            anyhow::bail!(
                "LaunchAgent plist specifies unsupported top-level Program key; run `cryohub start` to reinstall"
            );
        }
        if key == "ProgramArguments" {
            match val {
                PlistValue::Array(items) => program_args_items = Some(items.as_slice()),
                _ => anyhow::bail!("LaunchAgent plist ProgramArguments is not an array"),
            }
        }
        if key == "EnvironmentVariables" {
            let PlistValue::Dict(env_entries) = val else {
                anyhow::bail!("LaunchAgent plist EnvironmentVariables is not a dict");
            };
            let mut seen_env_keys = std::collections::HashSet::new();
            for (ek, ev) in env_entries {
                if !seen_env_keys.insert(ek.as_str()) {
                    anyhow::bail!(
                        "LaunchAgent plist EnvironmentVariables contains duplicate key '{ek}'"
                    );
                }
                if ek == "HOME" {
                    anyhow::bail!(
                        "LaunchAgent plist overrides HOME in EnvironmentVariables; \
                         cannot verify effective configuration before restart"
                    );
                }
                match ev {
                    PlistValue::String { val, .. } => {
                        env_vars.insert(ek.clone(), val.clone());
                    }
                    _ => anyhow::bail!(
                        "LaunchAgent plist EnvironmentVariables '{ek}' is not a string"
                    ),
                }
            }
        }
    }

    let xdg_cfg = env_vars
        .get("XDG_CONFIG_HOME")
        .map(String::as_str)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "LaunchAgent plist does not pin an explicit XDG_CONFIG_HOME \
                 (could inherit a different configuration root from launchd); run `cryohub start` to reinstall"
            )
        })?;
    let config_root = PathBuf::from(xdg_cfg);
    anyhow::ensure!(
        config_root.is_absolute(),
        "LaunchAgent plist pins relative XDG_CONFIG_HOME ('{xdg_cfg}'); run `cryohub start` to reinstall"
    );

    for key in ["XDG_STATE_HOME", "XDG_DATA_HOME"] {
        let Some(val) = env_vars.get(key).map(String::as_str) else {
            anyhow::bail!(
                "LaunchAgent plist does not pin {key} \
                 (could inherit an unvalidated {key} from launchd); run `cryohub start` to reinstall"
            );
        };
        anyhow::ensure!(
            val.is_empty() || Path::new(val).is_absolute(),
            "LaunchAgent plist pins relative {key} ('{val}'); run `cryohub start` to reinstall"
        );
    }

    let items = program_args_items.ok_or_else(|| {
        anyhow::anyhow!(
            "LaunchAgent plist is missing ProgramArguments; run `cryohub start` to reinstall"
        )
    })?;
    let mut program_args = Vec::with_capacity(items.len());
    for item in items {
        let PlistValue::String { val, .. } = item else {
            anyhow::bail!(
                "LaunchAgent plist ProgramArguments contains non-string element; run `cryohub start` to reinstall"
            );
        };
        program_args.push(val.clone());
    }
    let parsed = parse_daemon_args(&program_args).ok_or_else(|| {
        anyhow::anyhow!(
            "LaunchAgent plist ProgramArguments is not a valid `cryohub daemon` invocation; \
             run `cryohub start` to reinstall"
        )
    })?;

    let exe = PathBuf::from(program_args.first().ok_or_else(|| {
        anyhow::anyhow!(
            "LaunchAgent plist ProgramArguments is empty; run `cryohub start` to reinstall"
        )
    })?);
    Ok(LaunchdInstalledDaemonSpec {
        daemon_config: InstalledDaemonConfig {
            exe,
            config_root,
            host_override: parsed.host_override,
            port_override: parsed.port_override,
            public_override: parsed.has_public.then_some(true),
        },
        env_vars,
        program_args,
    })
}

/// Extract top-level `ProgramArguments` string list from a strict XML plist
/// without requiring `XDG_CONFIG_HOME` to match the current CLI environment
/// (used for executable-migration preflight) (Round 41 P2-1).
#[cfg(target_os = "macos")]
pub(super) fn extract_launchd_plist_program_args_raw(bytes: &[u8]) -> Option<Vec<String>> {
    let (args, _, _) = parse_launchd_plist_program_args_with_offset(bytes)?;
    Some(args)
}

/// Extract top-level `ProgramArguments` string list from a strict XML plist,
/// returning `None` if `EnvironmentVariables` overrides `XDG_CONFIG_HOME` or
/// `HOME` away from the current `cryohub.toml` location.
#[cfg(any(target_os = "macos", test))]
pub(super) fn extract_launchd_plist_program_args(bytes: &[u8]) -> Option<Vec<String>> {
    let (args, _, env_ok) = parse_launchd_plist_program_args_with_offset(bytes)?;
    env_ok.then_some(args)
}

/// Structurally parse an Apple XML PropertyList 1.0 launchd plist and ensure
/// its top-level `ProgramArguments` provably invokes `expected_exe` with
/// `daemon` and `--public`.
#[cfg(any(target_os = "macos", test))]
pub(super) fn patch_launchd_plist_force_public(
    bytes: &[u8],
    expected_exe: &Path,
) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(bytes).ok()?;
    let (args, daemon_end_offset, _) = parse_launchd_plist_program_args_with_offset(bytes)?;

    match validate_and_ensure_daemon_public_args(&args, expected_exe)? {
        None => Some(bytes.to_vec()),
        Some(_) => {
            let insert_at = daemon_end_offset?;
            let mut patched = String::with_capacity(text.len() + 32);
            patched.push_str(&text[..insert_at]);
            patched.push_str("\n    <string>--public</string>");
            patched.push_str(&text[insert_at..]);
            Some(patched.into_bytes())
        }
    }
}
