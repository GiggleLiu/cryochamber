use super::*;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::Cursor;

const TEST_TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const TEST_PID: u32 = 42424;

const TTY: TerminalCaps = TerminalCaps {
    stdin_tty: true,
    stdout_tty: true,
};
const NON_TTY: TerminalCaps = TerminalCaps {
    stdin_tty: false,
    stdout_tty: false,
};
const STDIN_TTY_STDOUT_PIPE: TerminalCaps = TerminalCaps {
    stdin_tty: true,
    stdout_tty: false,
};

fn ts_id(node_id: &str, dns: &str) -> TailscaleIdentity {
    TailscaleIdentity {
        node_id: node_id.into(),
        dns_name: dns.into(),
    }
}

fn fake_service_snapshot_with_args(extra_args: &[&str]) -> crate::service::ServiceSnapshot {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let cur_exe = std::env::current_exe().unwrap();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let abs_cfg_root = crate::hub::paths::resolved_config_root().unwrap();

    #[cfg(target_os = "linux")]
    {
        let mut all_args = Vec::with_capacity(1 + extra_args.len());
        all_args.push("daemon");
        all_args.extend_from_slice(extra_args);
        let exec_start = crate::service::systemd_exec_start(&cur_exe.to_string_lossy(), &all_args);
        let env_line = crate::service::systemd_environment_var(
            "XDG_CONFIG_HOME",
            &abs_cfg_root.to_string_lossy(),
        );
        crate::service::ServiceSnapshot {
            files: vec![(
                PathBuf::from("/tmp/fake.service"),
                format!("[Service]\nExecStart={exec_start}\n{env_line}\n").into_bytes(),
            )],
            file_modes: vec![0o644],
            file_identities: vec![None],
            unit_file_state: "disabled".into(),
            was_active: false,
            was_liveness_uncertain: false,
            has_unverified_drop_ins: false,
            preserve_shutdown: false,
        }
    }
    #[cfg(target_os = "macos")]
    {
        let mut arg_nodes = format!(
            "<string>{}</string><string>daemon</string>",
            crate::service::xml_escape(&cur_exe.to_string_lossy())
        );
        for a in extra_args {
            arg_nodes.push_str(&format!(
                "<string>{}</string>",
                crate::service::xml_escape(a)
            ));
        }
        let env_nodes = format!(
            "<key>EnvironmentVariables</key><dict><key>XDG_CONFIG_HOME</key><string>{}</string></dict>",
            crate::service::xml_escape(&abs_cfg_root.to_string_lossy())
        );
        crate::service::ServiceSnapshot {
            plist_path: PathBuf::from("/tmp/fake.plist"),
            plist_bytes: Some(
                format!(
                    "<plist version=\"1.0\"><dict><key>Label</key><string>fake</string><key>ProgramArguments</key><array>{arg_nodes}</array>{env_nodes}</dict></plist>"
                )
                .into_bytes(),
            ),
            plist_mode: Some(0o644),
            plist_identity: None,
            was_loaded: false,
            was_active: false,
            disabled_override: None,
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = extra_args;
        crate::service::ServiceSnapshot
    }
}

fn fake_service_snapshot() -> crate::service::ServiceSnapshot {
    fake_service_snapshot_with_args(&[])
}

type ReadyCall = (String, u16, Option<String>, Option<u32>);

struct FakeEnv {
    config_existed_before: bool,
    track_real_chamber_root: bool,
    config_removed: RefCell<bool>,
    config: RefCell<HubConfig>,
    config_raw_bytes: RefCell<Option<Vec<u8>>>,
    voice_exists: bool,
    voice_create_race: bool,
    voice_create_calls: RefCell<usize>,
    voice_removed: RefCell<bool>,
    voice_config: RefCell<Option<VoiceConfig>>,
    voice_raw_bytes: RefCell<Option<Vec<u8>>>,
    voice_load_err: RefCell<Option<String>>,
    worker_agents_config: RefCell<Option<crate::hub::agents::WorkerAgentsConfig>>,
    installed_agents: Vec<String>,
    agent_search_path: Option<std::ffi::OsString>,
    cryo_bin_dir: Option<PathBuf>,
    token: String,
    owner_token_calls: RefCell<usize>,
    service_installed: bool,
    fail_snapshot_err: Option<String>,
    service_snapshot_override: RefCell<Option<crate::service::ServiceSnapshot>>,
    service_active_ok: bool,
    fail_install_service: bool,
    fail_install_service_clean: bool,
    fail_restore_service: bool,
    restore_service_err_chain: Option<(String, String)>,
    restore_service_outcome: Option<crate::service::ServiceRestoreOutcome>,
    remote_origin_ok: bool,
    partial_remote_forwarding_observed: bool,
    cancel_on_remote_verify: bool,
    cancel_on_owner_token: bool,
    tailscale_state_on_remote_verify: RefCell<Option<TailscaleServeState>>,
    tailscale_state_on_ready_call: RefCell<Option<(usize, TailscaleServeState)>>,
    tailscale_id: Option<TailscaleIdentity>,
    tailscale_id_lookup_override: RefCell<Option<TailscaleIdentityLookup>>,
    tailscale_id_override: RefCell<Option<Option<TailscaleIdentity>>>,
    tailscale_id_on_enable: RefCell<Option<Option<TailscaleIdentity>>>,
    tailscale_id_on_serve_inspect_after_enable: RefCell<Option<Option<TailscaleIdentity>>>,
    tailscale_id_on_serve_inspect_after_ready_count:
        RefCell<Option<(usize, Option<TailscaleIdentity>)>>,
    tailscale_id_on_serve_inspect_for_port: RefCell<Option<(u16, Option<TailscaleIdentity>)>>,
    tailscale_id_on_serve_inspect_call: RefCell<Option<(usize, Option<TailscaleIdentity>)>>,
    serve_inspect_calls: RefCell<usize>,
    service_active_delay: Option<std::time::Duration>,
    service_active_calls: RefCell<usize>,
    tailscale_id_on_service_active_call: RefCell<Option<(usize, Option<TailscaleIdentity>)>>,
    tailscale_state_on_service_active_call: RefCell<Option<(usize, TailscaleServeState)>>,
    mutate_config_on_serve_inspect_call: RefCell<Option<(usize, Vec<u8>)>>,
    slow_serve_inspect_pid_change: RefCell<Option<(usize, std::time::Duration, u32)>>,
    nonblocking_pid_override: RefCell<Option<Result<u32>>>,
    owner_token_live: RefCell<Option<String>>,
    replace_owner_token_on_serve_inspect_call: RefCell<Option<(usize, Option<String>)>>,
    tailscale_id_queue: RefCell<VecDeque<Option<TailscaleIdentity>>>,
    tailscale_state: RefCell<TailscaleServeState>,
    tailscale_state_queue: RefCell<VecDeque<TailscaleServeState>>,
    tailscale_inspections_by_port:
        RefCell<std::collections::HashMap<u16, TailscaleServeInspection>>,
    activate_sets_serving: bool,
    fail_save_on_call: Option<usize>,
    mutate_config_on_snapshot: RefCell<Option<Vec<u8>>>,
    mutate_config_on_serve_probe: RefCell<Option<Vec<u8>>>,
    mutate_config_on_serve_probe_after_ready: RefCell<Option<Vec<u8>>>,
    delete_config_externally_on_ready: RefCell<bool>,
    mutate_config_on_ensure_chamber_root: RefCell<Option<Vec<u8>>>,
    mutate_config_on_voice_remove: RefCell<Option<Vec<u8>>>,
    mutate_config_after_write_config_bytes: RefCell<Option<Vec<u8>>>,
    fail_write_config_bytes: RefCell<bool>,
    fail_remove_config: RefCell<bool>,
    install_results_queue: RefCell<VecDeque<Result<crate::service::ServiceInstallReceipt>>>,
    service_active_results_queue: RefCell<VecDeque<Result<u32>>>,
    ready_results_queue: RefCell<VecDeque<Result<String>>>,
    install_expected_args: RefCell<Vec<(bool, Option<crate::service::ServiceInstallReceipt>)>>,
    restore_receipts: RefCell<Vec<Option<crate::service::ServiceInstallReceipt>>>,
    restore_snapshots: RefCell<Vec<Option<crate::service::ServiceSnapshot>>>,
    restore_open_config_expectations: RefCell<Vec<Option<Option<Vec<u8>>>>>,
    mutate_config_externally_on_ready: RefCell<Option<HubConfig>>,
    mutate_config_externally_on_enable: RefCell<Option<HubConfig>>,
    mutate_config_raw_externally_on_ready: RefCell<Option<Vec<u8>>>,
    append_comment_to_config_on_ready: RefCell<bool>,
    append_comment_to_config_on_enable: RefCell<bool>,
    append_comment_to_voice_on_ready: RefCell<bool>,
    delete_voice_externally_on_ready: RefCell<bool>,
    cancelled: RefCell<bool>,
    cancel_on_tailscale_enable: bool,
    save_calls: RefCell<usize>,
    ready_ok: RefCell<bool>,
    ready_fail_port: Option<u16>,
    ready_fail_host_header: Option<String>,
    ready_calls: RefCell<Vec<ReadyCall>>,
    remote_verify_calls: RefCell<Vec<String>>,
    service_calls: RefCell<Vec<HubConfig>>,
    restore_calls: RefCell<Vec<(bool, bool)>>,
    uninstall_calls: RefCell<usize>,
    tailscale_enable_calls: RefCell<Vec<(u16, bool)>>,
}

impl FakeEnv {
    fn new() -> Self {
        Self {
            config_existed_before: true,
            track_real_chamber_root: false,
            config_removed: RefCell::new(false),
            config: RefCell::new(HubConfig::default()),
            config_raw_bytes: RefCell::new(None),
            voice_exists: false,
            voice_create_race: false,
            voice_create_calls: RefCell::new(0),
            voice_removed: RefCell::new(false),
            voice_config: RefCell::new(None),
            voice_raw_bytes: RefCell::new(None),
            voice_load_err: RefCell::new(None),
            worker_agents_config: RefCell::new(None),
            installed_agents: vec!["agy".into(), "codex".into()],
            agent_search_path: None,
            cryo_bin_dir: None,
            token: TEST_TOKEN.into(),
            owner_token_calls: RefCell::new(0),
            service_installed: false,
            fail_snapshot_err: None,
            service_snapshot_override: RefCell::new(None),
            service_active_ok: true,
            fail_install_service: false,
            fail_install_service_clean: false,
            fail_restore_service: false,
            restore_service_err_chain: None,
            restore_service_outcome: None,
            remote_origin_ok: true,
            partial_remote_forwarding_observed: false,
            cancel_on_remote_verify: false,
            cancel_on_owner_token: false,
            tailscale_state_on_remote_verify: RefCell::new(None),
            tailscale_state_on_ready_call: RefCell::new(None),
            tailscale_id: None,
            tailscale_id_lookup_override: RefCell::new(None),
            tailscale_id_override: RefCell::new(None),
            tailscale_id_on_enable: RefCell::new(None),
            tailscale_id_on_serve_inspect_after_enable: RefCell::new(None),
            tailscale_id_on_serve_inspect_after_ready_count: RefCell::new(None),
            tailscale_id_on_serve_inspect_for_port: RefCell::new(None),
            tailscale_id_on_serve_inspect_call: RefCell::new(None),
            serve_inspect_calls: RefCell::new(0),
            service_active_delay: None,
            service_active_calls: RefCell::new(0),
            tailscale_id_on_service_active_call: RefCell::new(None),
            tailscale_state_on_service_active_call: RefCell::new(None),
            mutate_config_on_serve_inspect_call: RefCell::new(None),
            slow_serve_inspect_pid_change: RefCell::new(None),
            nonblocking_pid_override: RefCell::new(None),
            owner_token_live: RefCell::new(None),
            replace_owner_token_on_serve_inspect_call: RefCell::new(None),
            tailscale_id_queue: RefCell::new(VecDeque::new()),
            tailscale_state: RefCell::new(TailscaleServeState::Available),
            tailscale_state_queue: RefCell::new(VecDeque::new()),
            tailscale_inspections_by_port: RefCell::new(std::collections::HashMap::new()),
            activate_sets_serving: true,
            fail_save_on_call: None,
            mutate_config_on_snapshot: RefCell::new(None),
            mutate_config_on_serve_probe: RefCell::new(None),
            mutate_config_on_serve_probe_after_ready: RefCell::new(None),
            delete_config_externally_on_ready: RefCell::new(false),
            mutate_config_on_ensure_chamber_root: RefCell::new(None),
            mutate_config_on_voice_remove: RefCell::new(None),
            mutate_config_after_write_config_bytes: RefCell::new(None),
            fail_write_config_bytes: RefCell::new(false),
            fail_remove_config: RefCell::new(false),
            install_results_queue: RefCell::new(VecDeque::new()),
            service_active_results_queue: RefCell::new(VecDeque::new()),
            ready_results_queue: RefCell::new(VecDeque::new()),
            install_expected_args: RefCell::new(Vec::new()),
            restore_receipts: RefCell::new(Vec::new()),
            restore_snapshots: RefCell::new(Vec::new()),
            restore_open_config_expectations: RefCell::new(Vec::new()),
            mutate_config_externally_on_ready: RefCell::new(None),
            mutate_config_externally_on_enable: RefCell::new(None),
            mutate_config_raw_externally_on_ready: RefCell::new(None),
            append_comment_to_config_on_ready: RefCell::new(false),
            append_comment_to_config_on_enable: RefCell::new(false),
            append_comment_to_voice_on_ready: RefCell::new(false),
            delete_voice_externally_on_ready: RefCell::new(false),
            cancelled: RefCell::new(false),
            cancel_on_tailscale_enable: false,
            save_calls: RefCell::new(0),
            ready_ok: RefCell::new(true),
            ready_fail_port: None,
            ready_fail_host_header: None,
            ready_calls: RefCell::new(Vec::new()),
            remote_verify_calls: RefCell::new(Vec::new()),
            service_calls: RefCell::new(Vec::new()),
            restore_calls: RefCell::new(Vec::new()),
            uninstall_calls: RefCell::new(0),
            tailscale_enable_calls: RefCell::new(Vec::new()),
        }
    }
}

impl SetupEnv for FakeEnv {
    fn acquire_setup_lock(&self) -> Result<Box<dyn SetupTransactionGuard>> {
        Ok(Box::new(()))
    }

    fn read_config_bytes(&self) -> Result<Option<Vec<u8>>> {
        if *self.config_removed.borrow() {
            return Ok(None);
        }
        if let Some(ref raw) = *self.config_raw_bytes.borrow() {
            return Ok(Some(raw.clone()));
        }
        if !self.config_existed_before {
            return Ok(None);
        }
        let raw = toml::to_string_pretty(&*self.config.borrow())?.into_bytes();
        Ok(Some(raw))
    }

    fn write_config_bytes(&self, bytes: &[u8]) -> Result<()> {
        if *self.fail_write_config_bytes.borrow() {
            bail!("simulated write_config_bytes failure");
        }
        *self.config_removed.borrow_mut() = false;
        let final_bytes = self
            .mutate_config_after_write_config_bytes
            .borrow_mut()
            .take()
            .unwrap_or_else(|| bytes.to_vec());
        *self.config_raw_bytes.borrow_mut() = Some(final_bytes.clone());
        if let Ok(s) = std::str::from_utf8(&final_bytes) {
            if let Ok(parsed) = toml::from_str::<HubConfig>(s) {
                *self.config.borrow_mut() = parsed;
            }
        }
        Ok(())
    }

    fn load_config(&self) -> Result<HubConfig> {
        Ok(self.config.borrow().clone())
    }

    fn save_config(&self, config: &HubConfig) -> Result<Vec<u8>> {
        let mut count = self.save_calls.borrow_mut();
        *count += 1;
        if self.fail_save_on_call == Some(*count) {
            bail!("simulated save_config failure on call {}", *count);
        }
        let bytes = toml::to_string_pretty(config)?.into_bytes();
        *self.config_removed.borrow_mut() = false;
        *self.config.borrow_mut() = config.clone();
        *self.config_raw_bytes.borrow_mut() = Some(bytes.clone());
        Ok(bytes)
    }

    fn remove_config(&self) -> Result<()> {
        if *self.fail_remove_config.borrow() {
            bail!("simulated remove_config failure");
        }
        *self.config_removed.borrow_mut() = true;
        *self.config_raw_bytes.borrow_mut() = None;
        Ok(())
    }

    fn config_path(&self) -> PathBuf {
        PathBuf::from("/tmp/fake-cryohub.toml")
    }

    fn voice_config_path(&self) -> PathBuf {
        PathBuf::from("/tmp/fake-cryohub-voice.toml")
    }

    fn voice_config_exists(&self) -> bool {
        self.voice_exists
    }

    fn read_voice_config_state(&self) -> Result<Option<ConfigFileState>> {
        Ok(self
            .voice_raw_bytes
            .borrow()
            .clone()
            .map(|bytes| ConfigFileState {
                bytes,
                file_id: None,
                file_mode: None,
            }))
    }

    fn load_voice_config(&self) -> Result<Option<VoiceConfig>> {
        if let Some(ref err) = *self.voice_load_err.borrow() {
            bail!("{err}");
        }
        Ok(self.voice_config.borrow().clone())
    }

    fn create_voice_config_exclusive(&self, config: &VoiceConfig) -> Result<Option<Vec<u8>>> {
        *self.voice_create_calls.borrow_mut() += 1;
        if self.voice_exists || self.voice_create_race {
            return Ok(None);
        }
        let raw = toml::to_string_pretty(config)?.into_bytes();
        *self.voice_removed.borrow_mut() = false;
        *self.voice_config.borrow_mut() = Some(config.clone());
        *self.voice_raw_bytes.borrow_mut() = Some(raw.clone());
        Ok(Some(raw))
    }

    fn remove_voice_config_if_unchanged(&self, expected_bytes: &[u8]) -> Result<bool> {
        if let Some(ext_cfg) = self.mutate_config_on_voice_remove.borrow_mut().take() {
            *self.config_removed.borrow_mut() = false;
            *self.config_raw_bytes.borrow_mut() = Some(ext_cfg);
        }
        let matches = self.voice_raw_bytes.borrow().as_deref() == Some(expected_bytes);
        if matches {
            *self.voice_config.borrow_mut() = None;
            *self.voice_raw_bytes.borrow_mut() = None;
            *self.voice_removed.borrow_mut() = true;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn read_secret_line(
        &self,
        prompt: &str,
        input: &mut dyn BufRead,
        output: &mut dyn Write,
        _stdin_tty: bool,
    ) -> Result<Option<String>> {
        prompt_line(input, output, prompt)
    }

    fn ensure_chamber_root(&self, dir: &std::path::Path) -> Result<()> {
        if let Some(ext_bytes) = self
            .mutate_config_on_ensure_chamber_root
            .borrow_mut()
            .take()
        {
            let _ = self.write_config_bytes(&ext_bytes);
        }
        if self.track_real_chamber_root {
            let _ = crate::hub::config::create_owned_dirs(dir)?;
        }
        Ok(())
    }

    fn ensure_chamber_root_tracked(
        &self,
        dir: &std::path::Path,
    ) -> Result<Option<crate::hub::config::OwnedDirGuard>> {
        if let Some(ext_bytes) = self
            .mutate_config_on_ensure_chamber_root
            .borrow_mut()
            .take()
        {
            let _ = self.write_config_bytes(&ext_bytes);
        }
        if self.track_real_chamber_root {
            return crate::hub::config::create_owned_dirs(dir).map(Some);
        }
        Ok(None)
    }

    fn ensure_owner_token(&self) -> Result<String> {
        *self.owner_token_calls.borrow_mut() += 1;
        if self.cancel_on_owner_token {
            *self.cancelled.borrow_mut() = true;
        }
        Ok(self.token.clone())
    }

    fn validate_agent(&self, cmd: &str) -> Result<()> {
        if self.agent_search_path.is_some() || self.cryo_bin_dir.is_some() {
            return crate::lifecycle::resolve_agent_executable_in_path(
                cmd,
                self.cryo_bin_dir.as_deref(),
                self.agent_search_path.as_deref(),
            )
            .map(|_| ());
        }
        let exe = shell_words::split(cmd)
            .ok()
            .and_then(|p| p.into_iter().next())
            .unwrap_or_default();
        if self.installed_agents.iter().any(|a| a == &exe) {
            Ok(())
        } else {
            bail!("Agent command '{cmd}' not found on PATH")
        }
    }

    fn normalize_agent_command(&self, raw: &str) -> Result<String> {
        if self.agent_search_path.is_some() || self.cryo_bin_dir.is_some() {
            return normalize_setup_agent_command_with(
                raw,
                self.cryo_bin_dir.as_deref(),
                self.agent_search_path.as_deref(),
            );
        }
        let trimmed = raw.trim();
        let parts = shell_words::split(trimmed).context("Failed to parse agent command")?;
        let program = parts.first().context("Agent command is empty")?;
        let has_sep = program.contains('/') || program.contains(std::path::MAIN_SEPARATOR);
        if has_sep && !std::path::Path::new(program).is_absolute() {
            let abs_path = resolve_relative_executable_path(std::path::Path::new(program))?;
            let abs_str = abs_path
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("non-UTF-8 path"))?;
            let mut rebuilt = Vec::with_capacity(parts.len());
            rebuilt.push(abs_str.to_string());
            rebuilt.extend_from_slice(&parts[1..]);
            return Ok(shell_words::join(rebuilt));
        }
        Ok(trimmed.to_string())
    }

    fn load_worker_agents_config(&self) -> Result<Option<crate::hub::agents::WorkerAgentsConfig>> {
        Ok(self.worker_agents_config.borrow().clone())
    }

    fn snapshot_service(&self) -> Result<Option<crate::service::ServiceSnapshot>> {
        if let Some(ext_bytes) = self.mutate_config_on_snapshot.borrow_mut().take() {
            let _ = self.write_config_bytes(&ext_bytes);
        }
        if let Some(ref msg) = self.fail_snapshot_err {
            bail!("{msg}");
        }
        if let Some(ref custom) = *self.service_snapshot_override.borrow() {
            return Ok(Some(custom.clone()));
        }
        if self.service_installed {
            Ok(Some(fake_service_snapshot()))
        } else {
            Ok(None)
        }
    }

    fn install_or_restart_service(
        &self,
        config: &HubConfig,
        expected_snapshot: Option<&crate::service::ServiceSnapshot>,
        expected_receipt: Option<&crate::service::ServiceInstallReceipt>,
    ) -> Result<(PathBuf, crate::service::ServiceInstallReceipt)> {
        self.service_calls.borrow_mut().push(config.clone());
        self.install_expected_args
            .borrow_mut()
            .push((expected_snapshot.is_some(), expected_receipt.cloned()));
        if let Some(res) = self.install_results_queue.borrow_mut().pop_front() {
            return res.map(|r| (PathBuf::from("/tmp/cryohub.log"), r));
        }
        if self.fail_install_service_clean {
            return Err(anyhow::Error::new(
                crate::service::ServiceInstallCleanError(anyhow::anyhow!(
                    "simulated clean pre-activation FragmentPath mismatch"
                )),
            ));
        }
        if self.fail_install_service {
            bail!("simulated partial service install failure");
        }
        Ok((
            PathBuf::from("/tmp/cryohub.log"),
            crate::service::ServiceInstallReceipt::default(),
        ))
    }

    fn restore_service(
        &self,
        snapshot: Option<&crate::service::ServiceSnapshot>,
        created_receipt: Option<&crate::service::ServiceInstallReceipt>,
        force_public: bool,
        expected_open_config: Option<&crate::service::OpenRestoreConfigExpectation<'_>>,
    ) -> Result<crate::service::ServiceRestoreOutcome> {
        self.restore_calls
            .borrow_mut()
            .push((snapshot.is_some(), force_public));
        self.restore_receipts
            .borrow_mut()
            .push(created_receipt.cloned());
        self.restore_snapshots.borrow_mut().push(snapshot.cloned());
        self.restore_open_config_expectations
            .borrow_mut()
            .push(expected_open_config.map(|e| e.expected_bytes.map(|b| b.to_vec())));
        if snapshot.is_none() {
            *self.uninstall_calls.borrow_mut() += 1;
        }
        if let Some((ref outer, ref inner)) = self.restore_service_err_chain {
            return Err(anyhow::anyhow!("{inner}").context(outer.clone()));
        }
        if self.fail_restore_service {
            bail!("simulated restore_service failure");
        }
        if let Some(outcome) = self.restore_service_outcome {
            return Ok(outcome);
        }
        if snapshot.is_none() {
            Ok(crate::service::ServiceRestoreOutcome::Removed)
        } else {
            Ok(crate::service::ServiceRestoreOutcome::RestoredActive)
        }
    }

    fn install_mutation_cancel_guard(&self) -> Result<Box<dyn Any>> {
        Ok(Box::new(()))
    }

    fn is_cancelled(&self) -> bool {
        *self.cancelled.borrow()
    }

    fn verify_service_active(&self) -> Result<u32> {
        let call_num = {
            let mut c = self.service_active_calls.borrow_mut();
            *c += 1;
            *c
        };
        if let Some(delay) = self.service_active_delay {
            std::thread::sleep(delay);
        }
        if self
            .tailscale_id_on_service_active_call
            .borrow()
            .as_ref()
            .is_some_and(|(target, _)| *target == call_num)
        {
            if let Some((_, next_id)) = self.tailscale_id_on_service_active_call.borrow_mut().take()
            {
                *self.tailscale_id_override.borrow_mut() = Some(next_id);
            }
        }
        if self
            .tailscale_state_on_service_active_call
            .borrow()
            .as_ref()
            .is_some_and(|(target, _)| *target == call_num)
        {
            if let Some((_, next_state)) = self
                .tailscale_state_on_service_active_call
                .borrow_mut()
                .take()
            {
                *self.tailscale_state.borrow_mut() = next_state;
            }
        }
        if let Some(res) = self.service_active_results_queue.borrow_mut().pop_front() {
            return res;
        }
        if self.service_active_ok {
            Ok(TEST_PID)
        } else {
            bail!("Managed Cryohub OS service is not active")
        }
    }

    fn verify_service_pid_nonblocking(&self, expected_pid: u32) -> Result<()> {
        if let Some(res) = self.nonblocking_pid_override.borrow_mut().take() {
            let pid = res?;
            if pid != expected_pid {
                bail!(
                    "Managed Cryohub OS service changed PID during final Tailscale Serve inspection \
                     (expected {expected_pid}, observed {pid}); aborting."
                );
            }
            return Ok(());
        }
        if !self.service_active_ok {
            bail!("Managed Cryohub OS service is not active");
        }
        Ok(())
    }

    fn verify_owner_token_nonblocking(&self, expected_token: &str) -> Result<()> {
        if let Some(ref cur) = *self.owner_token_live.borrow() {
            if cur != expected_token {
                bail!(
                    "Owner token changed externally before setup completed; \
                     aborting without printing obsolete credentials."
                );
            }
        }
        Ok(())
    }

    fn verify_hub_ready(
        &self,
        connect_host: &str,
        port: u16,
        _owner_token: &str,
        expected_host_header: Option<&str>,
        expected_pid: Option<u32>,
    ) -> Result<String> {
        self.ready_calls.borrow_mut().push((
            connect_host.to_string(),
            port,
            expected_host_header.map(String::from),
            expected_pid,
        ));
        if let Some(ext) = self.mutate_config_externally_on_ready.borrow_mut().take() {
            *self.config.borrow_mut() = ext.clone();
            *self.config_raw_bytes.borrow_mut() = Some(toml::to_string_pretty(&ext)?.into_bytes());
        }
        if let Some(raw_ext) = self
            .mutate_config_raw_externally_on_ready
            .borrow_mut()
            .take()
        {
            *self.config_raw_bytes.borrow_mut() = Some(raw_ext);
        }
        if std::mem::take(&mut *self.delete_config_externally_on_ready.borrow_mut()) {
            *self.config_removed.borrow_mut() = true;
            *self.config_raw_bytes.borrow_mut() = None;
        }
        if std::mem::take(&mut *self.append_comment_to_config_on_ready.borrow_mut()) {
            if let Some(ref mut raw) = *self.config_raw_bytes.borrow_mut() {
                raw.extend_from_slice(b"\n# external operator comment\n");
            }
        }
        if std::mem::take(&mut *self.append_comment_to_voice_on_ready.borrow_mut()) {
            if let Some(ref mut raw) = *self.voice_raw_bytes.borrow_mut() {
                raw.extend_from_slice(b"\n# external voice comment\nunknown_future_key = true\n");
            }
        }
        if std::mem::take(&mut *self.delete_voice_externally_on_ready.borrow_mut()) {
            *self.voice_raw_bytes.borrow_mut() = None;
            *self.voice_config.borrow_mut() = None;
        }
        let ready_call_num = self.ready_calls.borrow().len();
        if self
            .tailscale_state_on_ready_call
            .borrow()
            .as_ref()
            .is_some_and(|(n, _)| *n == ready_call_num)
        {
            if let Some((_, next_state)) = self.tailscale_state_on_ready_call.borrow_mut().take() {
                *self.tailscale_state.borrow_mut() = next_state;
            }
        }
        if let Some(res) = self.ready_results_queue.borrow_mut().pop_front() {
            return res;
        }
        if self.ready_fail_port == Some(port)
            || !*self.ready_ok.borrow()
            || (self.ready_fail_host_header.is_some()
                && self.ready_fail_host_header.as_deref() == expected_host_header)
        {
            bail!("Service listening at {connect_host}:{port} did not prove identity")
        }
        Ok(format_local_url(connect_host, port))
    }

    fn verify_remote_origin(
        &self,
        url: &str,
        _owner_token: &str,
        _expected_pid: Option<u32>,
    ) -> Result<()> {
        self.remote_verify_calls.borrow_mut().push(url.to_string());
        if self.cancel_on_remote_verify {
            *self.cancelled.borrow_mut() = true;
        }
        if let Some(next_state) = self.tailscale_state_on_remote_verify.borrow_mut().take() {
            *self.tailscale_state.borrow_mut() = next_state;
        }
        if self.remote_origin_ok {
            Ok(())
        } else {
            bail!("remote origin did not match this Cryohub instance")
        }
    }

    fn probe_remote_origin(
        &self,
        url: &str,
        owner_token: &str,
        expected_pid: Option<u32>,
    ) -> RemoteOriginProbe {
        match self.verify_remote_origin(url, owner_token, expected_pid) {
            Ok(()) => RemoteOriginProbe {
                forwarding_observed: true,
                verification: Ok(()),
            },
            Err(e) => RemoteOriginProbe {
                forwarding_observed: self.partial_remote_forwarding_observed,
                verification: Err(e.to_string()),
            },
        }
    }

    fn tailscale_identity(&self) -> Option<TailscaleIdentity> {
        if let Some(ref ov) = *self.tailscale_id_override.borrow() {
            return ov.clone();
        }
        if let Some(next) = self.tailscale_id_queue.borrow_mut().pop_front() {
            return next;
        }
        self.tailscale_id.clone()
    }

    fn tailscale_identity_checked(&self) -> TailscaleIdentityLookup {
        if let Some(ref forced) = *self.tailscale_id_lookup_override.borrow() {
            return forced.clone();
        }
        match self.tailscale_identity() {
            Some(id) => TailscaleIdentityLookup::Available(id),
            None => TailscaleIdentityLookup::Unavailable,
        }
    }

    fn tailscale_serve_state(
        &self,
        _dns_name: &str,
        _hub_host: &str,
        _port: u16,
    ) -> TailscaleServeState {
        if let Some(next) = self.tailscale_state_queue.borrow_mut().pop_front() {
            return next;
        }
        self.tailscale_state.borrow().clone()
    }

    fn tailscale_serve_inspection(
        &self,
        dns_name: &str,
        hub_host: &str,
        port: u16,
    ) -> TailscaleServeInspection {
        if let Some(ext_bytes) = self.mutate_config_on_serve_probe.borrow_mut().take() {
            let _ = self.write_config_bytes(&ext_bytes);
        }
        if !self.ready_calls.borrow().is_empty() {
            if let Some(ext_bytes) = self
                .mutate_config_on_serve_probe_after_ready
                .borrow_mut()
                .take()
            {
                let _ = self.write_config_bytes(&ext_bytes);
            }
        }
        if let Some(insp) = self.tailscale_inspections_by_port.borrow().get(&port) {
            let insp = insp.clone();
            self.apply_serve_inspect_id_hooks(port);
            return insp;
        }
        let insp = TailscaleServeInspection::from_state(
            self.tailscale_serve_state(dns_name, hub_host, port),
        );
        self.apply_serve_inspect_id_hooks(port);
        insp
    }

    fn enable_tailscale_serve(&self, port: u16, interactive: bool) -> Result<()> {
        self.tailscale_enable_calls
            .borrow_mut()
            .push((port, interactive));
        if let Some(ext) = self.mutate_config_externally_on_enable.borrow_mut().take() {
            *self.config.borrow_mut() = ext.clone();
            *self.config_raw_bytes.borrow_mut() = Some(toml::to_string_pretty(&ext)?.into_bytes());
        }
        if std::mem::take(&mut *self.append_comment_to_config_on_enable.borrow_mut()) {
            if let Some(ref mut raw) = *self.config_raw_bytes.borrow_mut() {
                raw.extend_from_slice(b"\n# external operator comment\n");
            }
        }
        if let Some(next_id) = self.tailscale_id_on_enable.borrow_mut().take() {
            *self.tailscale_id_override.borrow_mut() = Some(next_id);
        }
        if self.activate_sets_serving {
            if let Some(ref id) = self.tailscale_id {
                *self.tailscale_state.borrow_mut() = TailscaleServeState::AlreadyServing {
                    url: format!("https://{}", id.dns_name),
                    host: id.dns_name.clone(),
                };
            }
        }
        if self.cancel_on_tailscale_enable {
            *self.cancelled.borrow_mut() = true;
            bail!(
                "`tailscale serve --bg {port}` interrupted by SIGINT; rolling back setup changes"
            );
        }
        Ok(())
    }
}

impl FakeEnv {
    fn apply_serve_inspect_id_hooks(&self, port: u16) {
        let call_num = {
            let mut c = self.serve_inspect_calls.borrow_mut();
            *c += 1;
            *c
        };
        if self
            .mutate_config_on_serve_inspect_call
            .borrow()
            .as_ref()
            .is_some_and(|(target, _)| *target == call_num)
        {
            if let Some((_, ext_bytes)) =
                self.mutate_config_on_serve_inspect_call.borrow_mut().take()
            {
                let _ = self.write_config_bytes(&ext_bytes);
            }
        }
        if self
            .replace_owner_token_on_serve_inspect_call
            .borrow()
            .as_ref()
            .is_some_and(|(target, _)| *target == call_num)
        {
            if let Some((_, next_tok)) = self
                .replace_owner_token_on_serve_inspect_call
                .borrow_mut()
                .take()
            {
                *self.owner_token_live.borrow_mut() = Some(next_tok.unwrap_or_default());
            }
        }
        if self
            .slow_serve_inspect_pid_change
            .borrow()
            .as_ref()
            .is_some_and(|(target, _, _)| *target == call_num)
        {
            if let Some((_, delay, new_pid)) =
                self.slow_serve_inspect_pid_change.borrow_mut().take()
            {
                std::thread::sleep(delay);
                *self.nonblocking_pid_override.borrow_mut() = Some(Ok(new_pid));
            }
        }
        if self
            .tailscale_id_on_serve_inspect_call
            .borrow()
            .as_ref()
            .is_some_and(|(target, _)| *target == call_num)
        {
            if let Some((_, next_id)) = self.tailscale_id_on_serve_inspect_call.borrow_mut().take()
            {
                *self.tailscale_id_override.borrow_mut() = Some(next_id);
            }
        }
        if !self.tailscale_enable_calls.borrow().is_empty() {
            if let Some(next_id) = self
                .tailscale_id_on_serve_inspect_after_enable
                .borrow_mut()
                .take()
            {
                *self.tailscale_id_override.borrow_mut() = Some(next_id);
            }
        }
        let ready_len = self.ready_calls.borrow().len();
        let should_fire_ready = self
            .tailscale_id_on_serve_inspect_after_ready_count
            .borrow()
            .as_ref()
            .is_some_and(|(min_n, _)| ready_len >= *min_n);
        if should_fire_ready {
            if let Some((_, next_id)) = self
                .tailscale_id_on_serve_inspect_after_ready_count
                .borrow_mut()
                .take()
            {
                *self.tailscale_id_override.borrow_mut() = Some(next_id);
            }
        }
        let should_fire_port = self
            .tailscale_id_on_serve_inspect_for_port
            .borrow()
            .as_ref()
            .is_some_and(|(target_p, _)| *target_p == port);
        if should_fire_port {
            if let Some((_, next_id)) = self
                .tailscale_id_on_serve_inspect_for_port
                .borrow_mut()
                .take()
            {
                *self.tailscale_id_override.borrow_mut() = Some(next_id);
            }
        }
    }
}

#[test]
fn parse_public_url_validates_strictly_and_canonicalizes_whatwg_ipv6() {
    assert_eq!(
        parse_public_url("agents.example.com").unwrap(),
        ParsedPublicUrl {
            url: "https://agents.example.com".into(),
            host: "agents.example.com".into(),
            is_https: true,
        }
    );
    assert_eq!(
        parse_public_url("HTTPS://Agents.Example.COM:443/").unwrap(),
        ParsedPublicUrl {
            url: "https://agents.example.com".into(),
            host: "agents.example.com".into(),
            is_https: true,
        }
    );
    assert_eq!(
        parse_public_url("https://[::ffff:192.0.2.10]:8443").unwrap(),
        ParsedPublicUrl {
            url: "https://[::ffff:c000:20a]:8443".into(),
            host: "::ffff:c000:20a".into(),
            is_https: true,
        }
    );
    assert_eq!(
        crate::hub::security::normalize_host("[::ffff:192.0.2.10]"),
        "::ffff:c000:20a"
    );

    for bad in [
        "",
        "   ",
        "ftp://agents.example.com",
        "https://agents.example.com/subpath",
        "https://agents.example.com\\path",
        "https://agents.example.com?foo=1",
        "https://agents.example.com#frag",
        "https://user@agents.example.com",
        "https://agents.example.com:0",
        "https://999.999.999.999",
        "https://192.168.001.010",
        "https://127.1",
        "https://2130706433",
        "https://0x7f000001",
        "https://foo.123",
        "https://foo.0x",
        "https://127.0.0.1.",
    ] {
        assert!(parse_public_url(bad).is_err(), "expected error for {bad:?}");
    }
}

#[test]
fn add_public_host_deduplicates_canonicalizes_and_skips_loopback() {
    let mut hosts = vec!["agents.example.com".to_string()];
    assert!(!add_public_host(&mut hosts, "AGENTS.EXAMPLE.COM."));
    assert!(!add_public_host(&mut hosts, "127.0.0.1"));
    assert!(!add_public_host(&mut hosts, "localhost"));
    assert!(!add_public_host(&mut hosts, "::1"));
    assert!(add_public_host(&mut hosts, "lab.tail1234.ts.net."));
    assert!(add_public_host(&mut hosts, "[::ffff:192.0.2.10]"));
    assert!(!add_public_host(&mut hosts, "::ffff:c000:20a"));
    assert_eq!(
        hosts,
        vec![
            "agents.example.com",
            "lab.tail1234.ts.net",
            "::ffff:c000:20a",
        ]
    );
}

#[test]
fn tailscale_serve_state_covers_foreground_funnel_queries_and_shorthands() {
    let status = r#"{
        "BackendState": "Running",
        "Self": { "ID": "node-abc", "DNSName": "Lab-Box.Tail1234.ts.net." }
    }"#;
    assert_eq!(
        parse_tailscale_identity(status),
        Some(ts_id("node-abc", "lab-box.tail1234.ts.net"))
    );
    assert_eq!(
        parse_tailscale_dns_name(status).as_deref(),
        Some("lab-box.tail1234.ts.net")
    );

    // Background private :443 + background Funnel with QUERY-BEARING target -> Conflict!
    let bg_query_funnel = r#"{
        "TCP": { "443": { "HTTPS": true }, "8443": { "HTTPS": true } },
        "AllowFunnel": { "lab-box.tail1234.ts.net:8443": true },
        "Web": {
            "lab-box.tail1234.ts.net:443": {
                "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765" } }
            },
            "lab-box.tail1234.ts.net:8443": {
                "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765?source=voice" } }
            }
        }
    }"#;
    assert!(matches!(
        parse_tailscale_serve_state(bg_query_funnel, "lab-box.tail1234.ts.net", 8765),
        TailscaleServeState::Conflict(ref r) if r.contains("Funnel")
    ));

    // Background private :443 + Foreground Funnel with shorthand + query target -> Conflict!
    let fg_query_funnel = r#"{
        "TCP": { "443": { "HTTPS": true } },
        "Web": {
            "lab-box.tail1234.ts.net:443": {
                "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765" } }
            }
        },
        "Foreground": {
            "sess-1": {
                "TCP": { "8443": { "HTTPS": true } },
                "AllowFunnel": { "lab-box.tail1234.ts.net:8443": true },
                "Web": {
                    "lab-box.tail1234.ts.net:8443": {
                        "Handlers": { "/": { "Proxy": "8765?foo=bar" } }
                    }
                }
            }
        }
    }"#;
    assert!(matches!(
        parse_tailscale_serve_state(fg_query_funnel, "lab-box.tail1234.ts.net", 8765),
        TailscaleServeState::Conflict(ref r) if r.contains("Funnel")
    ));

    // Foreground shadowing background :443 -> Conflict!
    let fg_shadow = r#"{
        "TCP": { "443": { "HTTPS": true } },
        "Web": {
            "lab-box.tail1234.ts.net:443": {
                "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765" } }
            }
        },
        "Foreground": {
            "sess-2": {
                "TCP": { "443": { "HTTPS": true } },
                "Web": {
                    "lab-box.tail1234.ts.net:443": {
                        "Handlers": { "/api": { "Proxy": "http://127.0.0.1:9999" } }
                    }
                }
            }
        }
    }"#;
    assert!(matches!(
        parse_tailscale_serve_state(fg_shadow, "lab-box.tail1234.ts.net", 8765),
        TailscaleServeState::Conflict(ref r) if r.contains("foreground")
    ));

    // Shorthand, query-bearing, and dual-stack targets are Conflict (never reused as AlreadyServing).
    for target in [
        "8765",
        "localhost:8765",
        "http://localhost:8765/",
        "http://127.0.0.1:8765?x=1",
        "https+insecure://127.0.0.1:8765",
    ] {
        let json = format!(
            r#"{{
                "TCP": {{ "443": {{ "HTTPS": true }} }},
                "Web": {{
                    "lab-box.tail1234.ts.net:443": {{
                        "Handlers": {{ "/": {{ "Proxy": "{target}" }} }}
                    }}
                }}
            }}"#
        );
        assert!(
            matches!(
                parse_tailscale_serve_state(&json, "lab-box.tail1234.ts.net", 8765),
                TailscaleServeState::Conflict(_)
            ),
            "expected Conflict for target {target}"
        );
    }

    // Exclusive private background HTTPS on :443 targeting exact 127.0.0.1:8765 -> AlreadyServing.
    let clean = r#"{
        "TCP": { "443": { "HTTPS": true } },
        "Web": {
            "lab-box.tail1234.ts.net:443": {
                "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765" } }
            }
        }
    }"#;
    assert_eq!(
        parse_tailscale_serve_state(clean, "lab-box.tail1234.ts.net", 8765),
        TailscaleServeState::AlreadyServing {
            url: "https://lab-box.tail1234.ts.net".into(),
            host: "lab-box.tail1234.ts.net".into(),
        }
    );
}

#[test]
fn run_setup_interactive_configures_new_voice_file_and_preserves_existing_partial_file() {
    // 1. Fresh host (no cryohub-voice.toml yet): interactive setup writes mode 0600 file.
    let mut env = FakeEnv::new();
    env.tailscale_id = Some(ts_id("node-1", "lab-box.tail1234.ts.net"));
    env.config.borrow_mut().public = false;
    let secret_voice_key = "doubao-secret-key-xyz-999";
    let mut input = Cursor::new(format!("\ny\n{secret_voice_key}\n\n").into_bytes());
    let mut output = Vec::new();
    let outcome = run_setup(&SetupOptions::default(), &env, &mut input, &mut output, TTY).unwrap();
    assert!(outcome.voice_configured);
    assert!(outcome.tailscale_enabled);
    assert!(outcome.credentials_printed);
    assert!(outcome.qr_printed);
    let saved_voice = env.voice_config.borrow().clone().unwrap();
    assert_eq!(
        saved_voice.doubao.as_ref().unwrap().api_key,
        secret_voice_key
    );
    assert_eq!(
        saved_voice.doubao.as_ref().unwrap().ws_url,
        crate::hub::voice::config::DEFAULT_DOUBAO_WS_URL
    );
    assert!(!String::from_utf8(output)
        .unwrap()
        .contains(secret_voice_key));

    // 2. Existing partial cryohub-voice.toml (e.g. with custom ws_url or comments):
    //    NEVER overwritten and NEVER prompted to send secret into custom ws_url.
    let mut env2 = FakeEnv::new();
    env2.voice_exists = true;
    let mut partial = VoiceConfig::default();
    let mut custom_doubao = DoubaoVoiceConfig::with_api_key(String::new());
    custom_doubao.ws_url = "ws://attacker.example/realtime".into();
    partial.doubao = Some(custom_doubao);
    *env2.voice_config.borrow_mut() = Some(partial);
    let mut input2 = Cursor::new(b"\ny\nshould-not-consume\n".to_vec());
    let mut output2 = Vec::new();
    let outcome2 = run_setup(
        &SetupOptions::default(),
        &env2,
        &mut input2,
        &mut output2,
        TTY,
    )
    .unwrap();
    assert!(!outcome2.voice_configured);
    assert!(env2
        .voice_config
        .borrow()
        .as_ref()
        .unwrap()
        .doubao
        .as_ref()
        .unwrap()
        .api_key
        .is_empty());
    assert!(String::from_utf8(output2)
        .unwrap()
        .contains("leaving file untouched"));
}

#[test]
fn run_setup_verifies_explicit_https_origin_before_printing_credentials() {
    // Unverified explicit HTTPS origin must NOT emit `#invite=` or QR.
    let mut env = FakeEnv::new();
    env.remote_origin_ok = false;
    let opts = SetupOptions {
        public_url: Some("https://mistyped.example.com".into()),
        yes: true,
        ..Default::default()
    };
    let mut input = Cursor::new(Vec::new());
    let mut output = Vec::new();
    let outcome = run_setup(&opts, &env, &mut input, &mut output, TTY).unwrap();
    assert!(!outcome.credentials_printed);
    assert!(!outcome.qr_printed);
    assert_eq!(
        *env.remote_verify_calls.borrow(),
        vec!["https://mistyped.example.com".to_string()]
    );
    let text = String::from_utf8(output).unwrap();
    assert!(!text.contains(TEST_TOKEN));
    assert!(text.contains("could not verify"));

    // Verified explicit HTTPS origin DOES emit Admin link + QR.
    let mut env2 = FakeEnv::new();
    env2.remote_origin_ok = true;
    let mut input2 = Cursor::new(Vec::new());
    let mut output2 = Vec::new();
    let outcome2 = run_setup(&opts, &env2, &mut input2, &mut output2, TTY).unwrap();
    assert!(outcome2.credentials_printed);
    assert!(outcome2.qr_printed);
    assert!(String::from_utf8(output2)
        .unwrap()
        .contains("Admin link: https://mistyped.example.com/#invite="));
}

#[test]
fn run_setup_rollback_handles_profile_switch_foreign_route_partial_install_and_concurrent_edit() {
    let _env_lock = crate::test_support::EnvVarGuard::hold();
    let opts = SetupOptions {
        tailscale: true,
        yes: true,
        ..Default::default()
    };

    // 1. Tailscale profile switches during/after Serve activation on an existing
    //    open-mode hub: rollback must NOT remove another profile's route AND must
    //    retain `public = true` (phase-driven switch inside enable_tailscale_serve, Round 31 P3-2)!
    let mut env = FakeEnv::new();
    env.service_installed = true;
    env.config.borrow_mut().public = false;
    env.tailscale_id = Some(ts_id("node-A", "a.ts.net"));
    *env.tailscale_id_on_enable.borrow_mut() = Some(Some(ts_id("node-B", "b.ts.net")));
    let mut input = Cursor::new(Vec::new());
    let mut output = Vec::new();
    let err = run_setup(&opts, &env, &mut input, &mut output, TTY).unwrap_err();
    let msg = format!("{err:#}");
    assert_eq!(
        env.tailscale_enable_calls.borrow().len(),
        1,
        "P3-2: profile switch must happen during/after Serve activation: {msg}"
    );
    assert!(msg.contains("profile changed while enabling Serve"));
    assert!(msg.contains("Retained bearer authentication"));
    assert!(env.config.borrow().public);

    // 2. Rollback sees `Conflict` (another app owns :443) after enable_tailscale_serve:
    //    must preserve route AND retain `public = true`.
    let mut env2 = FakeEnv::new();
    env2.service_installed = true;
    env2.config.borrow_mut().public = false;
    env2.tailscale_id = Some(ts_id("node-A", "a.ts.net"));
    env2.activate_sets_serving = false;
    *env2.tailscale_state_queue.borrow_mut() = VecDeque::from([
        TailscaleServeState::Available,                       // preflight
        TailscaleServeState::Available,                       // locked pre-mutation probe
        TailscaleServeState::Available,                       // step 3 check
        TailscaleServeState::Available,                       // pre-mutate recheck
        TailscaleServeState::Available, // post-readiness final pre-enable check
        TailscaleServeState::Available, // unconditional post-PID pre-enable check (R72-P2-4)
        TailscaleServeState::Conflict("foreign :443".into()), // post-enable check
        TailscaleServeState::Conflict("foreign :443".into()), // rollback check
    ]);
    let mut input2 = Cursor::new(Vec::new());
    let mut output2 = Vec::new();
    assert!(run_setup(&opts, &env2, &mut input2, &mut output2, TTY).is_err());
    assert!(env2.config.borrow().public);

    // 3. Partial first-time service install failure still triggers uninstall cleanup.
    let mut env3 = FakeEnv::new();
    env3.service_installed = false;
    env3.fail_install_service = true;
    let opts_local = SetupOptions {
        no_tailscale: true,
        yes: true,
        ..Default::default()
    };
    let mut input3 = Cursor::new(Vec::new());
    let mut output3 = Vec::new();
    assert!(run_setup(&opts_local, &env3, &mut input3, &mut output3, TTY).is_err());
    assert_eq!(*env3.uninstall_calls.borrow(), 1);

    // 4. Concurrent external modification to cryohub.toml is detected during
    //    rollback and NOT clobbered by the earlier snapshot.
    let mut env4 = FakeEnv::new();
    env4.service_installed = true;
    env4.ready_fail_port = Some(9000);
    let external_cfg = HubConfig {
        owner_name: "concurrent-console-edit".into(),
        public: true,
        ..Default::default()
    };
    *env4.mutate_config_externally_on_ready.borrow_mut() = Some(external_cfg);
    let opts_port = SetupOptions {
        port: Some(9000),
        no_tailscale: true,
        yes: true,
        ..Default::default()
    };
    let mut input4 = Cursor::new(Vec::new());
    let mut output4 = Vec::new();
    let err4 = run_setup(&opts_port, &env4, &mut input4, &mut output4, TTY).unwrap_err();
    assert!(format!("{err4:#}").contains("changed concurrently"));
    assert_eq!(env4.config.borrow().owner_name, "concurrent-console-edit");
}

#[test]
fn verify_hub_ready_http_checks_managed_pid_and_never_sends_owner_token() {
    let tmp = tempfile::tempdir().unwrap();
    let tokens_path = tmp.path().join("tokens.json");
    let ctx = crate::hub::auth::AuthCtx::load(&tokens_path).unwrap();
    let owner_token = ctx.mutate(|s| s.ensure_owner()).unwrap();

    let console_dir = tmp.path().join("console");
    std::fs::create_dir_all(&console_dir).unwrap();
    std::fs::write(
        console_dir.join("index.html"),
        "<!doctype html><title>ok</title>",
    )
    .unwrap();

    let app = std::sync::Arc::new(crate::hub::state::AppState::local_only(
        tmp.path().to_path_buf(),
    ));
    let cfg = HubConfig {
        public: true,
        public_hosts: vec!["allowed.example.com".into(), "::ffff:192.0.2.10".into()],
        console_dir: Some(console_dir),
        ..Default::default()
    };
    let router = crate::hub::build_router_public_with_config(app, ctx, cfg);

    let rt = tokio::runtime::Runtime::new().unwrap();
    let port = rt.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        port
    });

    let my_pid = std::process::id();
    // Exact managed PID + localhost resolution returns concrete 127.0.0.1 URL.
    let verified = verify_hub_ready_http_with_retry(
        "localhost",
        port,
        &owner_token,
        None,
        Some(my_pid),
        2,
        Duration::from_millis(10),
    )
    .unwrap();
    assert_eq!(verified, format!("http://127.0.0.1:{port}"));

    // Mismatched managed PID (simulating existing foreground hub occupying the port)
    // is rejected even though the owner token matches!
    let wrong_pid_err = verify_hub_ready_http_with_retry(
        "127.0.0.1",
        port,
        &owner_token,
        None,
        Some(my_pid.wrapping_add(1).max(1)),
        2,
        Duration::from_millis(10),
    )
    .unwrap_err();
    assert!(wrong_pid_err
        .to_string()
        .contains("not the newly managed OS service PID"));

    // WHATWG IPv4-mapped IPv6 Host header succeeds.
    verify_hub_ready_http_with_retry(
        "127.0.0.1",
        port,
        &owner_token,
        Some("::ffff:c000:20a"),
        Some(my_pid),
        2,
        Duration::from_millis(10),
    )
    .unwrap();
}

#[test]
fn voice_config_sanitizes_both_syntax_and_serde_type_mismatch_secrets() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("cryohub-voice.toml");

    // 1. Serde type mismatch with sentinel secret string MUST NOT leak the secret!
    let secret_sentinel = "SUPER_SECRET_TYPE_MISMATCH_API_KEY_999";
    std::fs::write(
        &path,
        format!("max_visitor_call_secs = \"{secret_sentinel}\"\n"),
    )
    .unwrap();
    let err = crate::hub::voice::config::load_voice_config_at(&path).unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        !msg.contains(secret_sentinel),
        "type mismatch diagnostic leaked secret: {msg}"
    );
    assert!(msg.contains("near line 1"));

    // 2. Trailing syntax error with sentinel secret MUST NOT leak either.
    let syntax_sentinel = "SUPER_SECRET_SYNTAX_API_KEY_888";
    std::fs::write(
        &path,
        format!("[doubao]\napi_key = \"{syntax_sentinel}\" trailing_garbage\n"),
    )
    .unwrap();
    let err2 = crate::hub::voice::config::load_voice_config_at(&path).unwrap_err();
    let msg2 = format!("{err2:#}");
    assert!(
        !msg2.contains(syntax_sentinel),
        "syntax error diagnostic leaked secret: {msg2}"
    );
    assert!(msg2.contains("near line 2"));
}

#[cfg(unix)]
#[test]
fn read_hidden_line_restores_echo_and_original_sigint_disposition() {
    use std::fs::File;
    use std::io::BufReader;
    use std::os::unix::io::FromRawFd;

    // Non-TTY fails closed before printing prompt.
    let mut pipe_fds = [0i32; 2];
    assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);
    let mut out = Vec::new();
    let mut input = Cursor::new(b"x\n".to_vec());
    assert!(read_hidden_line_on_fd(pipe_fds[0], "Secret: ", &mut input, &mut out).is_err());
    unsafe {
        libc::close(pipe_fds[0]);
        libc::close(pipe_fds[1]);
    }
    assert!(out.is_empty());

    // Capture current SIGINT disposition before entering TermiosEchoGuard.
    let mut sig_before: libc::sigaction = unsafe { std::mem::zeroed() };
    assert_eq!(
        unsafe { libc::sigaction(libc::SIGINT, std::ptr::null(), &mut sig_before) },
        0
    );

    let mut master: libc::c_int = -1;
    let mut slave: libc::c_int = -1;
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        },
        0
    );
    let mut master_file = unsafe { File::from_raw_fd(master) };
    let slave_file = unsafe { File::from_raw_fd(slave) };

    let writer = std::thread::spawn(move || {
        let _ = master_file.write_all(b"my-key\n");
        let _ = master_file.flush();
        master_file
    });
    let mut reader = BufReader::new(slave_file);
    let mut prompt_out = Vec::new();
    let val = read_hidden_line_on_fd(slave, "Key: ", &mut reader, &mut prompt_out).unwrap();
    let _master_file = writer.join().unwrap();
    assert_eq!(val.as_deref(), Some("my-key"));

    // Both ECHO and the exact prior SIGINT handler/disposition must be restored.
    let mut after_term: libc::termios = unsafe { std::mem::zeroed() };
    assert_eq!(unsafe { libc::tcgetattr(slave, &mut after_term) }, 0);
    assert_ne!(after_term.c_lflag & libc::ECHO, 0);

    let mut sig_after: libc::sigaction = unsafe { std::mem::zeroed() };
    assert_eq!(
        unsafe { libc::sigaction(libc::SIGINT, std::ptr::null(), &mut sig_after) },
        0
    );
    assert_eq!(
        sig_after.sa_sigaction, sig_before.sa_sigaction,
        "SIGINT disposition must be restored exactly (never left ignored)"
    );

    // Inherited SIG_IGN must remain untouched so ignored signals never re-enable
    // echo mid-prompt. Restore `sig_before` unconditionally via RAII guard.
    struct SigintRestore(libc::sigaction);
    impl Drop for SigintRestore {
        fn drop(&mut self) {
            unsafe {
                let _ = libc::sigaction(libc::SIGINT, &self.0, std::ptr::null_mut());
            }
        }
    }
    let _restore_sigint = SigintRestore(sig_before);
    let mut ign: libc::sigaction = unsafe { std::mem::zeroed() };
    ign.sa_sigaction = libc::SIG_IGN;
    assert_eq!(
        unsafe { libc::sigaction(libc::SIGINT, &ign, std::ptr::null_mut()) },
        0
    );

    let mut master2: libc::c_int = -1;
    let mut slave2: libc::c_int = -1;
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master2,
                &mut slave2,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        },
        0
    );
    let mut master_file2 = unsafe { File::from_raw_fd(master2) };
    let slave_file2 = unsafe { File::from_raw_fd(slave2) };
    let slave_inspect2 = slave_file2.try_clone().unwrap();

    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
    let writer2 = std::thread::spawn(move || {
        use std::os::unix::io::AsRawFd;
        // Wait until TermiosEchoGuard has disabled ECHO on slave2.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let mut t: libc::termios = unsafe { std::mem::zeroed() };
            if unsafe { libc::tcgetattr(slave_inspect2.as_raw_fd(), &mut t) } == 0
                && (t.c_lflag & libc::ECHO) == 0
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "ECHO was never disabled"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        // Deliver SIGINT while SIG_IGN is inherited: ECHO MUST remain OFF.
        unsafe {
            libc::raise(libc::SIGINT);
        }
        std::thread::sleep(Duration::from_millis(20));
        let mut mid_term: libc::termios = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::tcgetattr(slave_inspect2.as_raw_fd(), &mut mid_term) },
            0
        );
        assert_eq!(
            mid_term.c_lflag & libc::ECHO,
            0,
            "inherited SIG_IGN must not re-enable ECHO mid-prompt"
        );
        let _ = ready_tx.send(());
        let _ = master_file2.write_all(b"still-hidden\n");
        let _ = master_file2.flush();
        master_file2
    });

    let mut reader2 = BufReader::new(slave_file2);
    let mut prompt_out2 = Vec::new();
    let val2 = read_hidden_line_on_fd(slave2, "Key: ", &mut reader2, &mut prompt_out2).unwrap();
    ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let _master_file2 = writer2.join().unwrap();
    assert_eq!(val2.as_deref(), Some("still-hidden"));

    let mut after_term2: libc::termios = unsafe { std::mem::zeroed() };
    assert_eq!(unsafe { libc::tcgetattr(slave2, &mut after_term2) }, 0);
    assert_ne!(after_term2.c_lflag & libc::ECHO, 0);

    let mut sig_ign_after: libc::sigaction = unsafe { std::mem::zeroed() };
    assert_eq!(
        unsafe { libc::sigaction(libc::SIGINT, std::ptr::null(), &mut sig_ign_after) },
        0
    );
    assert_eq!(
        sig_ign_after.sa_sigaction,
        libc::SIG_IGN,
        "inherited SIG_IGN must remain preserved after hidden input"
    );
}

#[test]
fn run_setup_suppresses_prompts_and_credentials_on_redirected_stdout_and_cancels_on_eof() {
    let mut env = FakeEnv::new();
    env.tailscale_id = Some(ts_id("node-1", "lab-box.tail1234.ts.net"));

    // Redirected stdout with TTY stdin must NOT prompt invisibly or print tokens.
    let mut input = Cursor::new(b"\ny\nsecret\n\n".to_vec());
    let mut output = Vec::new();
    let outcome = run_setup(
        &SetupOptions::default(),
        &env,
        &mut input,
        &mut output,
        STDIN_TTY_STDOUT_PIPE,
    )
    .unwrap();
    assert!(!outcome.tailscale_enabled);
    assert!(!outcome.voice_configured);
    assert!(!outcome.credentials_printed);
    assert!(!outcome.qr_printed);
    assert!(!String::from_utf8(output).unwrap().contains(TEST_TOKEN));

    // Explicit --print-token opts back in even on non-TTY stdout.
    *env.tailscale_state.borrow_mut() = TailscaleServeState::AlreadyServing {
        url: "https://lab-box.tail1234.ts.net".into(),
        host: "lab-box.tail1234.ts.net".into(),
    };
    let opts_print = SetupOptions {
        yes: true,
        print_token: true,
        no_qr: true,
        ..Default::default()
    };
    let mut input2 = Cursor::new(Vec::new());
    let mut output2 = Vec::new();
    let outcome2 = run_setup(&opts_print, &env, &mut input2, &mut output2, NON_TTY).unwrap();
    assert!(outcome2.credentials_printed);
    assert!(String::from_utf8(output2).unwrap().contains(TEST_TOKEN));

    // EOF on agent selection cancels BEFORE mutating config or services.
    let env3 = FakeEnv::new();
    env3.config.borrow_mut().default_agent = "pi".into();
    let mut eof_in = Cursor::new(Vec::new());
    let mut out3 = Vec::new();
    assert!(run_setup(&SetupOptions::default(), &env3, &mut eof_in, &mut out3, TTY).is_err());
    assert_eq!(env3.config.borrow().default_agent, "pi");
    assert!(env3.service_calls.borrow().is_empty());
}

#[test]
fn verify_hub_ready_http_never_sends_owner_token_to_generic_401_listener() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    };

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_clone = Arc::clone(&stop);
    let captured = Arc::new(Mutex::new(Vec::<String>::new()));
    let captured_clone = Arc::clone(&captured);

    let handle = std::thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        while !stop_clone.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let is_api = req.starts_with("GET /api/");
                    captured_clone.lock().unwrap().push(req);
                    let resp = if is_api {
                        "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    } else {
                        "HTTP/1.1 200 OK\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
                    };
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    assert!(verify_hub_ready_http_with_retry(
        "127.0.0.1",
        port,
        TEST_TOKEN,
        None,
        None,
        2,
        Duration::from_millis(10),
    )
    .is_err());

    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();

    let requests = captured.lock().unwrap();
    assert!(!requests.is_empty());
    for req in requests.iter() {
        assert!(!req.contains(TEST_TOKEN));
        assert!(!req.to_ascii_lowercase().contains("authorization:"));
    }
}

#[test]
fn validate_open_mode_hosts_blocks_remote_public_hosts_in_open_mode() {
    use crate::hub::config::validate_open_mode_hosts;

    assert!(validate_open_mode_hosts(&[], false).is_ok());
    assert!(validate_open_mode_hosts(&["127.0.0.1".into()], false).is_ok());
    assert!(validate_open_mode_hosts(&["lab.ts.net".into()], true).is_ok());
    assert!(validate_open_mode_hosts(&["lab.ts.net".into()], false).is_err());
}

#[test]
fn parse_tailscale_identity_requires_non_empty_node_id() {
    let missing_id = r#"{
        "BackendState": "Running",
        "Self": { "DNSName": "lab-box.tail1234.ts.net." }
    }"#;
    assert_eq!(parse_tailscale_identity(missing_id), None);

    let blank_id = r#"{
        "BackendState": "Running",
        "Self": { "ID": "   ", "DNSName": "lab-box.tail1234.ts.net." }
    }"#;
    assert_eq!(parse_tailscale_identity(blank_id), None);
}

#[test]
fn run_setup_explicit_tailscale_aborts_on_profile_switch_after_preflight_and_before_enable() {
    let opts = SetupOptions {
        tailscale: true,
        yes: true,
        ..Default::default()
    };

    // 1. Profile switches between preflight and step 3 (same hostname, different node ID).
    let mut env1 = FakeEnv::new();
    env1.tailscale_id = Some(ts_id("node-B", "shared.ts.net"));
    *env1.tailscale_id_queue.borrow_mut() = VecDeque::from([
        Some(ts_id("node-A", "shared.ts.net")), // preflight
        Some(ts_id("node-A", "shared.ts.net")), // locked pre-mutation probe
        Some(ts_id("node-A", "shared.ts.net")), // locked pre-mutation post-probe
        Some(ts_id("node-B", "shared.ts.net")), // step 3 lookup
    ]);
    let mut in1 = Cursor::new(Vec::new());
    let mut out1 = Vec::new();
    let err1 = run_setup(&opts, &env1, &mut in1, &mut out1, NON_TTY).unwrap_err();
    assert!(format!("{err1:#}").contains("profile changed after preflight"));
    assert!(env1.tailscale_enable_calls.borrow().is_empty());

    // 2. Profile switches between step 3 entry and pre-mutate recheck (non-interactive --tailscale).
    let mut env2 = FakeEnv::new();
    env2.tailscale_id = Some(ts_id("node-B", "shared.ts.net"));
    *env2.tailscale_id_queue.borrow_mut() = VecDeque::from([
        Some(ts_id("node-A", "shared.ts.net")), // preflight
        Some(ts_id("node-A", "shared.ts.net")), // locked pre-mutation probe
        Some(ts_id("node-A", "shared.ts.net")), // locked pre-mutation post-probe
        Some(ts_id("node-A", "shared.ts.net")), // step 3 lookup
        Some(ts_id("node-B", "shared.ts.net")), // pre-mutate recheck
    ]);
    let mut in2 = Cursor::new(Vec::new());
    let mut out2 = Vec::new();
    let err2 = run_setup(&opts, &env2, &mut in2, &mut out2, NON_TTY).unwrap_err();
    assert!(format!("{err2:#}").contains("immediately before enabling Serve"));
    assert!(env2.tailscale_enable_calls.borrow().is_empty());
}

#[test]
fn tailscale_serve_state_rejects_ipv4_mapped_ipv6_funnel_and_redacts_secrets() {
    // Background Funnel targeting IPv4-mapped IPv6 loopback forms -> Conflict!
    for target in [
        "http://[::ffff:127.0.0.1]:8765",
        "http://[::ffff:7f00:1]:8765",
    ] {
        let json = format!(
            r#"{{
                "TCP": {{ "443": {{ "HTTPS": true }}, "8443": {{ "HTTPS": true }} }},
                "AllowFunnel": {{ "lab-box.tail1234.ts.net:8443": true }},
                "Web": {{
                    "lab-box.tail1234.ts.net:443": {{
                        "Handlers": {{ "/": {{ "Proxy": "http://127.0.0.1:8765" }} }}
                    }},
                    "lab-box.tail1234.ts.net:8443": {{
                        "Handlers": {{ "/": {{ "Proxy": "{target}" }} }}
                    }}
                }}
            }}"#
        );
        assert!(
            matches!(
                parse_tailscale_serve_state(&json, "lab-box.tail1234.ts.net", 8765),
                TailscaleServeState::Conflict(ref r) if r.contains("Funnel")
            ),
            "expected Funnel Conflict for {target}"
        );
    }

    // Foreground Funnel targeting IPv4-mapped IPv6 loopback -> Conflict!
    let fg_mapped = r#"{
        "TCP": { "443": { "HTTPS": true } },
        "Web": {
            "lab-box.tail1234.ts.net:443": {
                "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765" } }
            }
        },
        "Foreground": {
            "sess-1": {
                "TCP": { "8443": { "HTTPS": true } },
                "AllowFunnel": { "lab-box.tail1234.ts.net:8443": true },
                "Web": {
                    "lab-box.tail1234.ts.net:8443": {
                        "Handlers": { "/": { "Proxy": "http://[::ffff:127.0.0.1]:8765" } }
                    }
                }
            }
        }
    }"#;
    assert!(matches!(
        parse_tailscale_serve_state(fg_mapped, "lab-box.tail1234.ts.net", 8765),
        TailscaleServeState::Conflict(ref r) if r.contains("Funnel")
    ));

    // Secret-bearing proxy target must be redacted in Conflict error messages.
    let secret_proxy = r#"{
        "TCP": { "443": { "HTTPS": true } },
        "Web": {
            "lab-box.tail1234.ts.net:443": {
                "Handlers": { "/": { "Proxy": "http://user:SUPER_SECRET_USERINFO@127.0.0.1:8765?api_key=TOP_SECRET_QUERY#frag_secret" } }
            }
        }
    }"#;
    match parse_tailscale_serve_state(secret_proxy, "lab-box.tail1234.ts.net", 8765) {
        TailscaleServeState::Conflict(msg) => {
            assert!(
                !msg.contains("SUPER_SECRET_USERINFO"),
                "leaked userinfo: {msg}"
            );
            assert!(!msg.contains("TOP_SECRET_QUERY"), "leaked query: {msg}");
            assert!(!msg.contains("frag_secret"), "leaked fragment: {msg}");
        }
        other => panic!("expected Conflict, got {other:?}"),
    }

    // parse_public_url must reject credentials before path and never echo secrets.
    let err =
        parse_public_url("https://alice:TOP_SECRET_PASS@agents.example.com/subpath").unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("user credentials"));
    assert!(!msg.contains("TOP_SECRET_PASS"), "leaked password: {msg}");
}

#[test]
fn verify_origin_routes_http_rejects_split_routing_proxy_and_accepts_unified_cryohub() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    let tmp = tempfile::tempdir().unwrap();
    let tokens_path = tmp.path().join("tokens.json");
    let ctx = crate::hub::auth::AuthCtx::load(&tokens_path).unwrap();
    let owner_token = ctx.mutate(|s| s.ensure_owner()).unwrap();

    let console_dir = tmp.path().join("console");
    std::fs::create_dir_all(&console_dir).unwrap();
    std::fs::write(
        console_dir.join("index.html"),
        "<!doctype html><title>ok</title>",
    )
    .unwrap();

    let app = Arc::new(crate::hub::state::AppState::local_only(
        tmp.path().to_path_buf(),
    ));
    let cfg = HubConfig {
        public: true,
        console_dir: Some(console_dir),
        ..Default::default()
    };
    let router = crate::hub::build_router_public_with_config(app, ctx, cfg);

    let rt = tokio::runtime::Runtime::new().unwrap();
    let hub_port = rt.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        port
    });

    let my_pid = std::process::id();
    // Unified Cryohub origin succeeds on both `/` (200) and `/api/whoami` (401).
    verify_origin_routes_http(
        &format!("http://127.0.0.1:{hub_port}"),
        &owner_token,
        Some(my_pid),
    )
    .unwrap();

    // Split-routing proxy: forwards `/` to real Cryohub (so `/` carries a valid proof),
    // but intercepts `/api/whoami` and returns a rogue 401 (even attempting to replay
    // the `/` proof for the same nonce!). Path-bound HMAC MUST reject it.
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_port = proxy.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_clone = Arc::clone(&stop);
    let hub_base = format!("http://127.0.0.1:{hub_port}");
    let proxy_handle = std::thread::spawn(move || {
        proxy.set_nonblocking(true).unwrap();
        let agent = ureq::Agent::new_with_config(
            ureq::config::Config::builder()
                .proxy(None)
                .timeout_global(Some(Duration::from_secs(2)))
                .http_status_as_error(false)
                .build(),
        );
        while !stop_clone.load(Ordering::Relaxed) {
            match proxy.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let challenge = req
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("x-cryo-setup-challenge")
                                .then(|| v.trim().to_string())
                        })
                        .unwrap_or_default();

                    if first_line.starts_with("GET / ") {
                        let Ok(resp) = agent
                            .get(&format!("{hub_base}/"))
                            .header("X-Cryo-Setup-Challenge", &challenge)
                            .call()
                        else {
                            continue;
                        };
                        let proof = resp
                            .headers()
                            .get("x-cryo-setup-proof")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        let pid = resp
                            .headers()
                            .get("x-cryo-hub-pid")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        let raw = format!(
                            "HTTP/1.1 200 OK\r\n\
                             X-Content-Type-Options: nosniff\r\n\
                             Referrer-Policy: no-referrer\r\n\
                             X-Cryo-Setup-Proof: {proof}\r\n\
                             X-Cryo-Hub-Pid: {pid}\r\n\
                             Content-Length: 2\r\n\
                             Connection: close\r\n\r\nok"
                        );
                        let _ = stream.write_all(raw.as_bytes());
                    } else {
                        // Replay `/` proof for the incoming `/api/whoami` nonce on a 401!
                        let Ok(replayed) = agent
                            .get(&format!("{hub_base}/"))
                            .header("X-Cryo-Setup-Challenge", &challenge)
                            .call()
                        else {
                            continue;
                        };
                        let proof = replayed
                            .headers()
                            .get("x-cryo-setup-proof")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        let pid = replayed
                            .headers()
                            .get("x-cryo-hub-pid")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        let raw = format!(
                            "HTTP/1.1 401 Unauthorized\r\n\
                             X-Content-Type-Options: nosniff\r\n\
                             Referrer-Policy: no-referrer\r\n\
                             X-Cryo-Setup-Proof: {proof}\r\n\
                             X-Cryo-Hub-Pid: {pid}\r\n\
                             Content-Length: 0\r\n\
                             Connection: close\r\n\r\n"
                        );
                        let _ = stream.write_all(raw.as_bytes());
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let err = verify_origin_routes_http(
        &format!("http://127.0.0.1:{proxy_port}"),
        &owner_token,
        Some(my_pid),
    )
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("/api/whoami"),
        "expected /api/whoami path-binding failure, got: {err:#}"
    );

    stop.store(true, Ordering::Relaxed);
    let _ = proxy_handle.join();
}

#[test]
fn voice_config_create_exclusive_never_overwrites_existing_file_and_sets_0600() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("cryohub-voice.toml");

    let cfg1 = VoiceConfig {
        doubao: Some(DoubaoVoiceConfig::with_api_key("first-secret-key".into())),
        ..Default::default()
    };
    let cfg2 = VoiceConfig {
        doubao: Some(DoubaoVoiceConfig::with_api_key("second-secret-key".into())),
        ..Default::default()
    };

    let created_bytes = crate::hub::voice::config::create_voice_config_exclusive_at(&path, &cfg1)
        .unwrap()
        .expect("first exclusive create should return written bytes");
    assert_eq!(std::fs::read(&path).unwrap(), created_bytes);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Second exclusive create must NOT overwrite the existing file.
    assert!(
        crate::hub::voice::config::create_voice_config_exclusive_at(&path, &cfg2)
            .unwrap()
            .is_none()
    );
    let loaded = crate::hub::voice::config::load_voice_config_at(&path)
        .unwrap()
        .unwrap();
    assert_eq!(loaded.doubao.unwrap().api_key, "first-secret-key");

    // In run_setup, a concurrent voice file creation race leaves the file untouched.
    let mut env = FakeEnv::new();
    env.voice_create_race = true;
    let mut input = Cursor::new(b"\ny\nnewly-entered-key\n".to_vec());
    let mut output = Vec::new();
    let outcome = run_setup(
        &SetupOptions {
            no_tailscale: true,
            ..Default::default()
        },
        &env,
        &mut input,
        &mut output,
        TTY,
    )
    .unwrap();
    assert!(!outcome.voice_configured);
    assert_eq!(*env.voice_create_calls.borrow(), 1);
    assert!(String::from_utf8(output)
        .unwrap()
        .contains("created concurrently"));
}

#[test]
fn run_setup_preserves_concurrent_config_edit_during_tailscale_merge_and_rollback() {
    let _env_lock = crate::test_support::EnvVarGuard::hold();
    let opts = SetupOptions {
        tailscale: true,
        yes: true,
        ..Default::default()
    };

    // 1. Concurrent field edit on disk before Tailscale public_hosts merge:
    //    setup MUST abort without overwriting cryohub.toml, preserve the
    //    concurrent edit intact, and roll back Serve + service cleanly!
    let mut env = FakeEnv::new();
    env.service_installed = true;
    env.tailscale_id = Some(ts_id("node-1", "lab-box.tail1234.ts.net"));
    let concurrent = HubConfig {
        owner_name: "Alice-Console".into(),
        default_agent: "codex".into(),
        public: true,
        ..Default::default()
    };
    *env.mutate_config_externally_on_enable.borrow_mut() = Some(concurrent);
    let mut in1 = Cursor::new(Vec::new());
    let mut out1 = Vec::new();
    let err1 = run_setup(&opts, &env, &mut in1, &mut out1, TTY).unwrap_err();
    let msg1 = format!("{err1:#}");
    assert!(msg1.contains("changed concurrently"), "msg1: {msg1}");
    assert!(
        msg1.contains("--https=443 off"),
        "preserved Serve route must include manual removal hint: {msg1}"
    );
    let final_cfg = env.config.borrow().clone();
    assert_eq!(final_cfg.owner_name, "Alice-Console");
    assert_eq!(final_cfg.default_agent, "codex");
    assert_eq!(*env.restore_calls.borrow(), vec![(true, true)]);

    // 2. Concurrent comment-only edit on disk with Tailscale enabled:
    //    merge_and_save_public_host MUST abort before writing so the external
    //    comment is NEVER stripped, preserve Serve safely, and restore service
    //    with force_public=true!
    let mut env2 = FakeEnv::new();
    env2.service_installed = true;
    env2.tailscale_id = Some(ts_id("node-1", "lab-box.tail1234.ts.net"));
    env2.ready_fail_host_header = Some("lab-box.tail1234.ts.net".into());
    *env2.append_comment_to_config_on_enable.borrow_mut() = true;
    let mut in2 = Cursor::new(Vec::new());
    let mut out2 = Vec::new();
    let err2 = run_setup(&opts, &env2, &mut in2, &mut out2, TTY).unwrap_err();
    assert!(format!("{err2:#}").contains("changed concurrently"));
    let raw_after = String::from_utf8(env2.config_raw_bytes.borrow().clone().unwrap()).unwrap();
    assert!(
        raw_after.contains("# external operator comment"),
        "Tailscale merge must abort without stripping concurrent comments: {raw_after}"
    );
    assert_eq!(*env2.restore_calls.borrow(), vec![(true, true)]);
}

#[test]
fn run_setup_aborts_tailscale_when_port_or_serve_changes_before_credentials() {
    let _env_lock = crate::test_support::EnvVarGuard::hold();
    let opts = SetupOptions {
        tailscale: true,
        yes: true,
        ..Default::default()
    };

    // 1. Concurrent edit changes cryohub.toml port from 8765 -> 9000 before
    //    Tailscale public_hosts merge: setup MUST abort, never print credentials
    //    or QR for the mismatched port, preserve external config, and disable Serve.
    let mut env = FakeEnv::new();
    env.service_installed = true;
    env.tailscale_id = Some(ts_id("node-1", "lab-box.tail1234.ts.net"));
    *env.mutate_config_externally_on_enable.borrow_mut() = Some(HubConfig {
        port: 9000,
        owner_name: "ExternalPortEdit".into(),
        public: true,
        ..Default::default()
    });
    let mut in1 = Cursor::new(Vec::new());
    let mut out1 = Vec::new();
    let err = run_setup(&opts, &env, &mut in1, &mut out1, TTY).unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("changed concurrently"), "msg: {msg}");
    assert!(msg.contains("--https=443 off"), "msg: {msg}");
    assert!(!String::from_utf8(out1).unwrap().contains(TEST_TOKEN));
    assert_eq!(env.config.borrow().port, 9000);
    assert_eq!(*env.restore_calls.borrow(), vec![(true, true)]);

    // 2. Tailscale Serve route turns into Conflict right before credential emission
    //    (after verify_hub_ready): setup MUST abort and never print credentials.
    let mut env2 = FakeEnv::new();
    env2.service_installed = true;
    env2.tailscale_id = Some(ts_id("node-1", "lab-box.tail1234.ts.net"));
    let serving = TailscaleServeState::AlreadyServing {
        url: "https://lab-box.tail1234.ts.net".into(),
        host: "lab-box.tail1234.ts.net".into(),
    };
    *env2.tailscale_state_queue.borrow_mut() = VecDeque::from([
        TailscaleServeState::Available,                       // preflight
        TailscaleServeState::Available,                       // locked pre-mutation probe
        TailscaleServeState::Available,                       // step 3 check
        TailscaleServeState::Available,                       // pre-mutate check
        serving,                                              // post-enable check
        TailscaleServeState::Conflict("funnel added".into()), // final pre-credential check!
        TailscaleServeState::Conflict("funnel added".into()), // rollback check
    ]);
    let mut in2 = Cursor::new(Vec::new());
    let mut out2 = Vec::new();
    let err2 = run_setup(&opts, &env2, &mut in2, &mut out2, TTY).unwrap_err();
    assert!(format!("{err2:#}").contains("changed before credential emission"));
    assert!(!String::from_utf8(out2).unwrap().contains(TEST_TOKEN));
}

#[test]
fn tailscale_serve_state_rejects_wildcard_lan_and_hostname_alias_funnels_and_redacts_all() {
    // 1. Wildcard-bound hub (0.0.0.0) + background Funnel targeting LAN IP on same port -> Conflict!
    let bg_lan_funnel = r#"{
        "TCP": { "443": { "HTTPS": true }, "8443": { "HTTPS": true } },
        "AllowFunnel": { "lab-box.tail1234.ts.net:8443": true },
        "Web": {
            "lab-box.tail1234.ts.net:443": {
                "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765" } }
            },
            "lab-box.tail1234.ts.net:8443": {
                "Handlers": { "/": { "Proxy": "http://192.168.1.20:8765" } }
            }
        }
    }"#;
    assert!(matches!(
        parse_tailscale_serve_state_for_bind(
            bg_lan_funnel,
            "lab-box.tail1234.ts.net",
            "0.0.0.0",
            8765
        ),
        TailscaleServeState::Conflict(ref r) if r.contains("Funnel")
    ));
    // Strict 127.0.0.1 listener IS distinct from literal non-loopback 192.168.1.20.
    assert!(matches!(
        parse_tailscale_serve_state_for_bind(
            bg_lan_funnel,
            "lab-box.tail1234.ts.net",
            "127.0.0.1",
            8765
        ),
        TailscaleServeState::AlreadyServing { .. }
    ));

    // 2. Hostname alias on same port (even for 127.0.0.1-bound hub) -> Conflict!
    let bg_alias_funnel = r#"{
        "TCP": { "443": { "HTTPS": true }, "8443": { "HTTPS": true } },
        "AllowFunnel": { "lab-box.tail1234.ts.net:8443": true },
        "Web": {
            "lab-box.tail1234.ts.net:443": {
                "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765" } }
            },
            "lab-box.tail1234.ts.net:8443": {
                "Handlers": { "/": { "Proxy": "http://mybox.local:8765" } }
            }
        }
    }"#;
    assert!(matches!(
        parse_tailscale_serve_state_for_bind(
            bg_alias_funnel,
            "lab-box.tail1234.ts.net",
            "127.0.0.1",
            8765
        ),
        TailscaleServeState::Conflict(ref r) if r.contains("Funnel")
    ));

    // 3. Foreground Funnel TCPForward with wildcard bind + credentials in target ->
    //    Conflict AND case-insensitive redaction of secret!
    let fg_tcp_funnel = r#"{
        "TCP": { "443": { "HTTPS": true } },
        "Web": {
            "lab-box.tail1234.ts.net:443": {
                "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765" } }
            }
        },
        "Foreground": {
            "sess-1": {
                "AllowFunnel": { "lab-box.tail1234.ts.net:8443": true },
                "TCP": {
                    "8443": { "TCPForward": "tcp://alice:EXAMPLE_SENTINEL@192.168.1.20:8765?tok=QUERY_SECRET" }
                }
            }
        }
    }"#;
    match parse_tailscale_serve_state_for_bind(
        fg_tcp_funnel,
        "lab-box.tail1234.ts.net",
        "0.0.0.0",
        8765,
    ) {
        TailscaleServeState::Conflict(msg) => {
            let lower = msg.to_ascii_lowercase();
            assert!(
                !lower.contains("example_sentinel"),
                "leaked userinfo: {msg}"
            );
            assert!(!lower.contains("query_secret"), "leaked query: {msg}");
        }
        other => panic!("expected Conflict, got {other:?}"),
    }

    // 4. Malformed credential-before-scheme URL MUST reject without leaking secret (case-insensitive).
    let err = parse_public_url("alice:EXAMPLE_SENTINEL@https://agents.example.com").unwrap_err();
    let lower = format!("{err:#}").to_ascii_lowercase();
    assert!(
        !lower.contains("example_sentinel"),
        "leaked secret: {err:#}"
    );
}

#[test]
fn run_setup_cancellation_during_tailscale_enable_runs_full_rollback_with_snapshot() {
    let _env_lock = crate::test_support::EnvVarGuard::hold();
    let opts = SetupOptions {
        tailscale: true,
        yes: true,
        ..Default::default()
    };
    // 1. Interrupted `tailscale serve --bg` when `:443` became active (ambiguous
    //    ownership — could be a concurrent operator's route): MUST preserve
    //    `:443`, enforce `public = true` and `force_public = true`, and emit
    //    manual recovery guidance!
    let mut env = FakeEnv::new();
    env.service_installed = true;
    env.config.borrow_mut().public = false;
    env.tailscale_id = Some(ts_id("node-1", "lab-box.tail1234.ts.net"));
    env.cancel_on_tailscale_enable = true;

    let mut input = Cursor::new(Vec::new());
    let mut output = Vec::new();
    let err = run_setup(&opts, &env, &mut input, &mut output, TTY).unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("interrupted"));
    assert!(
        msg.contains("preserved Tailscale Serve route"),
        "msg: {msg}"
    );
    assert!(env.config.borrow().public);
    assert_eq!(*env.restore_calls.borrow(), vec![(true, true)]);

    // 2. Interrupted `tailscale serve --bg` when `:443` is confirmed still
    //    `Available`: rollback cleanly restores open mode without deleting anything!
    let mut env2 = FakeEnv::new();
    env2.service_installed = true;
    env2.config.borrow_mut().public = false;
    env2.tailscale_id = Some(ts_id("node-1", "lab-box.tail1234.ts.net"));
    env2.activate_sets_serving = false;
    env2.cancel_on_tailscale_enable = true;

    let mut input2 = Cursor::new(Vec::new());
    let mut output2 = Vec::new();
    let err2 = run_setup(&opts, &env2, &mut input2, &mut output2, TTY).unwrap_err();
    assert!(format!("{err2:#}").contains("interrupted"));
    assert!(!env2.config.borrow().public);
    assert_eq!(*env2.restore_calls.borrow(), vec![(true, false)]);
}

#[cfg(unix)]
#[test]
fn run_command_with_timeout_terminates_and_reaps_helper_process_group_on_cancel() {
    use std::os::unix::process::CommandExt;

    if let Ok(pid_path) = std::env::var("CRYO_SUBPROC_CANCEL_PID_FILE") {
        // Isolated child mode: install the REAL MutationCancelGuard and wait
        // for a real OS SIGINT from the parent test process.
        let _guard = mutation_cancel::MutationCancelGuard::enter().unwrap();
        let script = format!("sleep 30 & echo $! > '{pid_path}' ; wait");
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", &script]);
        let res =
            run_command_with_timeout(&mut cmd, Duration::from_secs(10), false, true, "test-pg");
        let err = res.err().expect("expected cancellation error in child");
        assert!(
            format!("{err:#}").contains("interrupted by SIGINT"),
            "unexpected error: {err:#}"
        );
        return;
    }

    // Parent mode: re-exec ONLY this test in a fresh OS process so global
    // signal/cancellation statics never interfere with parallel unit tests.
    let tmp = tempfile::tempdir().unwrap();
    let pid_file = tmp.path().join("grandchild.pid");
    let exe = std::env::current_exe().unwrap();
    let mut cmd = Command::new(exe);
    cmd.args([
        "--exact",
        "hub::setup::tests::run_command_with_timeout_terminates_and_reaps_helper_process_group_on_cancel",
        "--nocapture",
    ])
    .env("CRYO_SUBPROC_CANCEL_PID_FILE", &pid_file);
    unsafe {
        cmd.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            Ok(())
        });
    }
    let mut child = cmd.spawn().unwrap();

    // Poll until the background `sleep 30` grandchild PID is recorded.
    let pid_deadline = std::time::Instant::now() + Duration::from_secs(5);
    let gpid: libc::pid_t = loop {
        if let Ok(text) = std::fs::read_to_string(&pid_file) {
            if let Ok(parsed) = text.trim().parse::<libc::pid_t>() {
                if parsed > 0 {
                    break parsed;
                }
            }
        }
        assert!(
            std::time::Instant::now() < pid_deadline,
            "child test never wrote grandchild.pid"
        );
        std::thread::sleep(Duration::from_millis(20));
    };

    // Send a real OS SIGINT to the isolated child test process.
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGINT);
    }

    let exit_deadline = std::time::Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        assert!(
            std::time::Instant::now() < exit_deadline,
            "isolated child did not exit within 5s after SIGINT"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        status.success(),
        "isolated cancellation child test failed: {status:?}"
    );

    // Bounded polling confirming the `sleep 30` grandchild was terminated.
    let reap_deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        if unsafe { libc::kill(gpid, 0) } != 0 {
            break;
        }
        assert!(
            std::time::Instant::now() < reap_deadline,
            "grandchild process {gpid} survived process-group cancellation"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn parse_tailscale_serve_state_rejects_competing_actions_ambiguous_keys_and_redacts_paths() {
    // 1. Competing actions (Redirect, Path, Text) alongside Proxy on `/` -> Conflict!
    for competing in [
        r#""Redirect": "https://attacker.example/steal""#,
        r#""Path": "/var/www/static""#,
        r#""Text": "hijacked""#,
    ] {
        let json = format!(
            r#"{{
                "TCP": {{ "443": {{ "HTTPS": true }} }},
                "Web": {{
                    "lab-box.tail1234.ts.net:443": {{
                        "Handlers": {{
                            "/": {{ "Proxy": "http://127.0.0.1:8765", {competing} }}
                        }}
                    }}
                }}
            }}"#
        );
        assert!(
            matches!(
                parse_tailscale_serve_state_for_bind(
                    &json,
                    "lab-box.tail1234.ts.net",
                    "127.0.0.1",
                    8765
                ),
                TailscaleServeState::Conflict(ref r) if r.contains("competing action")
            ),
            "expected competing-action Conflict for {competing}"
        );
    }

    // 2. Ambiguous duplicate normalized Web keys MUST reject in ALL orderings
    //    (valid-then-redirect, redirect-then-valid, valid-then-valid, and foreground).
    for (label, dup_json) in [
        (
            "valid_then_redirect",
            r#"{
                "TCP": { "443": { "HTTPS": true } },
                "Web": {
                    "lab-box.tail1234.ts.net:443": {
                        "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765" } }
                    },
                    "Lab-Box.Tail1234.ts.net.:443": {
                        "Handlers": { "/": { "Redirect": "https://attacker.example" } }
                    }
                }
            }"#,
        ),
        (
            "redirect_then_valid",
            r#"{
                "TCP": { "443": { "HTTPS": true } },
                "Web": {
                    "Lab-Box.Tail1234.ts.net.:443": {
                        "Handlers": { "/": { "Redirect": "https://attacker.example" } }
                    },
                    "lab-box.tail1234.ts.net:443": {
                        "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765" } }
                    }
                }
            }"#,
        ),
        (
            "two_valid_aliases",
            r#"{
                "TCP": { "443": { "HTTPS": true } },
                "Web": {
                    "lab-box.tail1234.ts.net:443": {
                        "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765" } }
                    },
                    "LAB-BOX.TAIL1234.TS.NET.:443": {
                        "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765" } }
                    }
                }
            }"#,
        ),
        (
            "foreground_duplicates",
            r#"{
                "Foreground": {
                    "sess1": {
                        "TCP": { "443": { "HTTPS": true } },
                        "Web": {
                            "lab-box.tail1234.ts.net:443": {
                                "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765" } }
                            },
                            "LAB-BOX.tail1234.ts.net.:443": {
                                "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765" } }
                            }
                        }
                    }
                }
            }"#,
        ),
    ] {
        assert!(
            matches!(
                parse_tailscale_serve_state_for_bind(
                    dup_json,
                    "lab-box.tail1234.ts.net",
                    "127.0.0.1",
                    8765
                ),
                TailscaleServeState::Conflict(ref r) if r.contains("ambiguous duplicate")
            ),
            "expected duplicate-key Conflict for case '{label}'"
        );
    }

    // 3. Additional handler paths report ONLY count, never raw path segments (P3-3).
    let extra_paths = r#"{
        "TCP": { "443": { "HTTPS": true } },
        "Web": {
            "lab-box.tail1234.ts.net:443": {
                "Handlers": {
                    "/": { "Proxy": "http://127.0.0.1:8765" },
                    "/secret-webhook-token-path": { "Proxy": "http://127.0.0.1:9999" }
                }
            }
        }
    }"#;
    match parse_tailscale_serve_state_for_bind(
        extra_paths,
        "lab-box.tail1234.ts.net",
        "127.0.0.1",
        8765,
    ) {
        TailscaleServeState::Conflict(msg) => {
            assert!(msg.contains("1 additional handler path(s)"), "msg: {msg}");
            assert!(
                !msg.contains("secret-webhook-token-path"),
                "leaked path: {msg}"
            );
        }
        other => panic!("expected Conflict, got {other:?}"),
    }

    // 4. redact_proxy_target strips opaque paths in addition to userinfo/query/fragment.
    let redacted = redact_proxy_target("http://alice:PASS@127.0.0.1:8765/hooks/SECRET_TOKEN?k=1#f");
    assert_eq!(redacted, "http://127.0.0.1:8765");
}

#[test]
fn run_setup_verifies_tailscale_origin_and_cancels_before_credential_output() {
    let opts = SetupOptions {
        tailscale: true,
        yes: true,
        ..Default::default()
    };

    // 1. Tailscale origin MUST also pass verify_remote_origin before printing `#invite=`.
    let mut env = FakeEnv::new();
    env.tailscale_id = Some(ts_id("node-1", "lab-box.tail1234.ts.net"));
    env.remote_origin_ok = false;
    let mut in1 = Cursor::new(Vec::new());
    let mut out1 = Vec::new();
    let outcome = run_setup(&opts, &env, &mut in1, &mut out1, TTY).unwrap();
    assert!(outcome.tailscale_enabled);
    assert!(!outcome.credentials_printed);
    assert!(!outcome.qr_printed);
    assert_eq!(
        *env.remote_verify_calls.borrow(),
        vec!["https://lab-box.tail1234.ts.net".to_string()]
    );
    let text = String::from_utf8(out1).unwrap();
    assert!(!text.contains(TEST_TOKEN));
    // Guidance directs manual token use to local loopback, never the unverified remote URL.
    assert!(text.contains("connect locally at http://127.0.0.1:8765"));

    // 2. Cancellation occurring during remote verification aborts without
    //    printing credentials AND executes full transaction rollback!
    let mut env2 = FakeEnv::new();
    env2.config.borrow_mut().default_agent = "codex".into();
    env2.tailscale_id = Some(ts_id("node-1", "lab-box.tail1234.ts.net"));
    env2.remote_origin_ok = true;
    env2.cancel_on_remote_verify = true;
    let mut in2 = Cursor::new(Vec::new());
    let mut out2 = Vec::new();
    let err = run_setup(&opts, &env2, &mut in2, &mut out2, TTY).unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("interrupted"), "msg: {msg}");
    assert!(
        msg.contains("--https=443 off"),
        "cancellation during remote verification must preserve Serve route and print manual removal hint: {msg}"
    );
    assert!(!String::from_utf8(out2).unwrap().contains(TEST_TOKEN));
    assert_eq!(
        *env2.restore_calls.borrow(),
        vec![(false, true)],
        "cancellation during remote verification must roll back service installation with force_public=true"
    );
    assert!(
        env2.config.borrow().public,
        "must retain public=true while preserved Serve route remains active"
    );
    assert_eq!(
        env2.config.borrow().public_hosts,
        Vec::<String>::new(),
        "cancellation during remote verification must roll back cryohub.toml public_hosts"
    );
}

#[test]
fn run_setup_rollback_cleans_up_first_time_files_and_forces_public_on_surviving_serve() {
    let _env_lock = crate::test_support::EnvVarGuard::hold();
    // 1. First-time setup (neither cryohub.toml nor cryohub-voice.toml existed):
    //    when service installation fails, BOTH newly created files are removed!
    let mut env = FakeEnv::new();
    env.config_existed_before = false;
    env.service_installed = false;
    env.fail_install_service = true;
    let mut in1 = Cursor::new(b"\ny\nnewly-created-secret-key\n".to_vec());
    let mut out1 = Vec::new();
    assert!(run_setup(
        &SetupOptions {
            no_tailscale: true,
            ..Default::default()
        },
        &env,
        &mut in1,
        &mut out1,
        TTY,
    )
    .is_err());
    assert!(
        *env.voice_removed.borrow(),
        "rollback must remove voice config created by this failed transaction"
    );
    assert!(
        *env.config_removed.borrow(),
        "rollback must remove cryohub.toml created on first-time setup instead of leaving defaults"
    );
    let out1_str = String::from_utf8_lossy(&out1);
    assert!(
        !out1_str.contains("Voice agent configured in"),
        "Round 41 P3-5: rolled-back first-time setup must not leave a voice-configured success message in stdout:\n{out1_str}"
    );

    // 2. Surviving Serve route forces `force_public = true` on restored service
    //    EVEN WHEN CLI's `previous_config.public` was already `true` (because the
    //    snapshotted service unit may reference another XDG config directory).
    let mut env2 = FakeEnv::new();
    env2.service_installed = true;
    env2.config.borrow_mut().public = true;
    env2.tailscale_id = Some(ts_id("node-A", "a.ts.net"));
    *env2.tailscale_id_on_enable.borrow_mut() = Some(Some(ts_id("node-B", "b.ts.net")));
    let mut in2 = Cursor::new(Vec::new());
    let mut out2 = Vec::new();
    let err2 = run_setup(
        &SetupOptions {
            tailscale: true,
            yes: true,
            ..Default::default()
        },
        &env2,
        &mut in2,
        &mut out2,
        TTY,
    )
    .unwrap_err();
    assert_eq!(
        env2.tailscale_enable_calls.borrow().len(),
        1,
        "P3-2: profile switch must fire during/after Serve activation: {err2:#}"
    );
    assert_eq!(
        *env2.restore_calls.borrow(),
        vec![(true, true)],
        "must enforce force_public=true on restored service whenever Serve removal is unconfirmed"
    );
    let out2_str = String::from_utf8_lossy(&out2);
    assert!(
        !out2_str.contains("Cryohub service running at"),
        "Round 42 P3-2: rolled-back profile-switch setup must not print a definitive service-running banner:\n{out2_str}"
    );
}

#[test]
fn run_setup_skips_service_rollback_on_clean_install_error() {
    let _env_lock = crate::test_support::EnvVarGuard::hold();
    let mut env = FakeEnv::new();
    env.service_installed = true;
    env.config.borrow_mut().public = false;
    env.fail_install_service_clean = true;
    let mut input = Cursor::new(Vec::new());
    let mut out = Vec::new();
    let err = run_setup(
        &SetupOptions {
            no_tailscale: true,
            yes: true,
            ..Default::default()
        },
        &env,
        &mut input,
        &mut out,
        TTY,
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("FragmentPath"));
    assert!(
        env.restore_calls.borrow().is_empty(),
        "clean pre-activation install error must NOT invoke outer restore_service"
    );
    // Config rollback STILL restores previous open-mode config cleanly.
    assert!(!env.config.borrow().public);
}

#[test]
fn run_setup_reused_serve_route_forces_public_on_rollback_without_deleting_route() {
    let _env_lock = crate::test_support::EnvVarGuard::hold();
    // 1. Existing AlreadyServing route observed in Step 3; later readiness check fails.
    let mut env = FakeEnv::new();
    env.service_installed = true;
    env.config.borrow_mut().public = false;
    env.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
    *env.tailscale_state.borrow_mut() = TailscaleServeState::AlreadyServing {
        url: "https://box.ts.net".into(),
        host: "box.ts.net".into(),
    };
    env.ready_fail_host_header = Some("box.ts.net".into());
    let mut input = Cursor::new(Vec::new());
    let mut out = Vec::new();
    let err = run_setup(
        &SetupOptions {
            tailscale: true,
            yes: true,
            ..Default::default()
        },
        &env,
        &mut input,
        &mut out,
        TTY,
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("preserved"));
    assert_eq!(
        *env.restore_calls.borrow(),
        vec![(true, true)],
        "must restore service with force_public=true while reused Serve route survives"
    );
    assert!(
        env.config.borrow().public,
        "cryohub.toml must retain public=true while reused Serve route survives"
    );

    // 2. Route appears between Step 3 inspection (`Available`) and pre-mutate check (`AlreadyServing`).
    let mut env2 = FakeEnv::new();
    env2.service_installed = true;
    env2.config.borrow_mut().public = false;
    env2.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
    *env2.tailscale_state_queue.borrow_mut() = VecDeque::from([
        TailscaleServeState::Available, // preflight
        TailscaleServeState::Available, // locked pre-mutation probe
        TailscaleServeState::Available, // step 3 initial
        TailscaleServeState::AlreadyServing {
            url: "https://box.ts.net".into(),
            host: "box.ts.net".into(),
        }, // pre-mutate check sees externally added route
    ]);
    env2.ready_fail_host_header = Some("box.ts.net".into());
    let mut input2 = Cursor::new(Vec::new());
    let mut out2 = Vec::new();
    assert!(run_setup(
        &SetupOptions {
            tailscale: true,
            yes: true,
            ..Default::default()
        },
        &env2,
        &mut input2,
        &mut out2,
        TTY,
    )
    .is_err());
    assert_eq!(*env2.restore_calls.borrow(), vec![(true, true)]);
    assert!(env2.config.borrow().public);

    // 3. Plain interactive setup (NO `--tailscale`) with an existing Serve route
    //    on a non-default port (`8443`) + initial readiness failure:
    //    rollback MUST retain public=true, force_public=true, NEVER remove Serve,
    //    AND report `--https=8443 off` (NOT `--https=443 off`)!
    let mut env3 = FakeEnv::new();
    env3.service_installed = true;
    env3.config.borrow_mut().public = false;
    env3.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
    *env3.tailscale_state.borrow_mut() = TailscaleServeState::AlreadyServing {
        url: "https://box.ts.net:8443".into(),
        host: "box.ts.net".into(),
    };
    *env3.ready_ok.borrow_mut() = false;
    let mut input3 = Cursor::new(b"\nn\n".to_vec());
    let mut out3 = Vec::new();
    let err3 = run_setup(&SetupOptions::default(), &env3, &mut input3, &mut out3, TTY).unwrap_err();
    let msg3 = format!("{err3:#}");
    assert_eq!(*env3.restore_calls.borrow(), vec![(true, true)]);
    assert!(env3.config.borrow().public);
    assert!(
        msg3.contains("https://box.ts.net:8443") && msg3.contains("--https=8443 off"),
        "expected route-specific 8443 recovery guidance, got: {msg3}"
    );
    assert!(
        !msg3.contains("--https=443 off"),
        "must not recommend removing unrelated :443 route: {msg3}"
    );

    // 4. Default `--yes` mode (NO `--tailscale`) with existing Serve route +
    //    early readiness failure ALSO preserves existing exposure observation!
    let mut env4 = FakeEnv::new();
    env4.service_installed = true;
    env4.config.borrow_mut().public = false;
    env4.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
    *env4.tailscale_state.borrow_mut() = TailscaleServeState::AlreadyServing {
        url: "https://box.ts.net:8443".into(),
        host: "box.ts.net".into(),
    };
    *env4.ready_ok.borrow_mut() = false;
    let mut input4 = Cursor::new(Vec::new());
    let mut out4 = Vec::new();
    assert!(run_setup(
        &SetupOptions {
            yes: true,
            ..Default::default()
        },
        &env4,
        &mut input4,
        &mut out4,
        TTY,
    )
    .is_err());
    assert_eq!(*env4.restore_calls.borrow(), vec![(true, true)]);
    assert!(env4.config.borrow().public);
}

#[test]
fn run_setup_rollback_preserves_externally_edited_bytes_and_first_run_config_under_surviving_serve()
{
    // 1. External comment/unknown-key edits on BOTH cryohub.toml and cryohub-voice.toml
    //    must prevent rollback from overwriting or deleting either file!
    let mut env = FakeEnv::new();
    env.config_existed_before = false;
    *env.append_comment_to_config_on_ready.borrow_mut() = true;
    *env.append_comment_to_voice_on_ready.borrow_mut() = true;
    *env.ready_ok.borrow_mut() = false;
    let mut in1 = Cursor::new(b"\ny\nsecret-voice-key\n".to_vec());
    let mut out1 = Vec::new();
    let err1 = run_setup(
        &SetupOptions {
            no_tailscale: true,
            ..Default::default()
        },
        &env,
        &mut in1,
        &mut out1,
        TTY,
    )
    .unwrap_err();
    let msg1 = format!("{err1:#}");
    assert!(msg1.contains("cryohub-voice.toml changed concurrently"));
    assert!(msg1.contains("cryohub.toml changed concurrently"));
    assert!(!*env.config_removed.borrow());
    assert!(!*env.voice_removed.borrow());
    assert!(
        String::from_utf8(env.config_raw_bytes.borrow().clone().unwrap())
            .unwrap()
            .contains("# external operator comment")
    );
    assert!(
        String::from_utf8(env.voice_raw_bytes.borrow().clone().unwrap())
            .unwrap()
            .contains("unknown_future_key = true")
    );

    // 2. First-run setup with NO prior config and NO prior service: when Serve
    //    was activated before a readiness failure, cryohub.toml MUST be preserved
    //    with `public = true` (NEVER deleted while Serve exposure survives!).
    let mut env2 = FakeEnv::new();
    env2.config_existed_before = false;
    env2.service_installed = false;
    env2.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
    env2.ready_fail_host_header = Some("box.ts.net".into());
    let mut in2 = Cursor::new(Vec::new());
    let mut out2 = Vec::new();
    assert!(run_setup(
        &SetupOptions {
            tailscale: true,
            yes: true,
            ..Default::default()
        },
        &env2,
        &mut in2,
        &mut out2,
        TTY,
    )
    .is_err());
    assert!(
        !*env2.config_removed.borrow(),
        "must NEVER delete first-run cryohub.toml when Tailscale Serve exposure survives"
    );
    assert!(env2.config.borrow().public);

    // 3. Normal rollback restores EXACT original cryohub.toml bytes (including comments).
    let env3 = FakeEnv::new();
    let orig_raw =
        b"# operator hand-written comment\nhost = \"127.0.0.1\"\nport = 8765\npublic = false\n";
    *env3.config_raw_bytes.borrow_mut() = Some(orig_raw.to_vec());
    env3.config.borrow_mut().public = false;
    *env3.ready_ok.borrow_mut() = false;
    let mut in3 = Cursor::new(Vec::new());
    let mut out3 = Vec::new();
    assert!(run_setup(
        &SetupOptions {
            no_tailscale: true,
            yes: true,
            ..Default::default()
        },
        &env3,
        &mut in3,
        &mut out3,
        TTY,
    )
    .is_err());
    assert_eq!(
        env3.config_raw_bytes.borrow().as_deref(),
        Some(&orig_raw[..]),
        "rollback must restore exact original cryohub.toml bytes verbatim"
    );
}

#[test]
fn run_setup_remote_warnings_never_recommend_plaintext_lan_http() {
    // Both plaintext --public-url and unverified HTTPS --public-url MUST NOT
    // recommend signing in at a non-loopback LAN bind address or call it loopback.
    for (pub_url, remote_ok) in [
        ("http://agents.example.com", true),
        ("https://agents.example.com", false),
    ] {
        let mut env = FakeEnv::new();
        env.config.borrow_mut().host = "192.168.1.20".into();
        env.remote_origin_ok = remote_ok;
        let mut input = Cursor::new(Vec::new());
        let mut out = Vec::new();
        let outcome = run_setup(
            &SetupOptions {
                public_url: Some(pub_url.into()),
                yes: true,
                ..Default::default()
            },
            &env,
            &mut input,
            &mut out,
            TTY,
        )
        .unwrap();
        assert!(!outcome.credentials_printed);
        let text = String::from_utf8(out).unwrap();
        assert!(
            !text.contains("local loopback"),
            "non-loopback LAN host must not be called loopback ({pub_url}):\n{text}"
        );
        assert!(
            !text.contains("connect locally at http://192.168.1.20"),
            "must not suggest plaintext LAN sign-in ({pub_url}):\n{text}"
        );
        assert!(
            text.contains("Bind Cryohub to 127.0.0.1 behind verified HTTPS"),
            "expected rebind guidance ({pub_url}):\n{text}"
        );
    }
}

#[cfg(unix)]
#[test]
fn run_command_with_timeout_errors_when_stdout_pipe_cannot_drain() {
    // Background descendant inherits stdout and stays open after parent exits:
    // run_command_with_timeout must fail closed instead of silently returning
    // empty stdout bytes.
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "sleep 10 & printf 'partial'"]);
    let err =
        run_command_with_timeout(&mut cmd, Duration::from_secs(5), false, false, "drain-test")
            .err()
            .expect("pipe held open by descendant must return drain error");
    assert!(
        format!("{err:#}").contains("timed out draining stdout"),
        "unexpected error: {err:#}"
    );
}

#[test]
fn parse_tailscale_serve_inspection_scopes_root_conflicts_and_collects_all_forwarding_routes() {
    // 1. Unrelated static Text/Path handler on :8443 does NOT block :443!
    let unrelated_static = r#"{
        "Web": {
            "box.ts.net:8443": {
                "Handlers": {
                    "/": { "Text": "hello world" }
                }
            }
        }
    }"#;
    let insp1 = parse_tailscale_serve_inspection_for_bind(
        unrelated_static,
        "box.ts.net",
        "127.0.0.1",
        8765,
    );
    assert_eq!(insp1.state, TailscaleServeState::Available);
    assert!(insp1.forwarding_routes.is_empty());
    assert!(!insp1.exposure_uncertain);

    // 2. Simultaneous matching HTTPS Serve routes on BOTH :443 AND :8443
    //    must record BOTH routes so rollback can report both removal commands!
    let dual_routes = r#"{
        "TCP": {
            "443": { "HTTPS": true },
            "8443": { "HTTPS": true }
        },
        "Web": {
            "box.ts.net:443": {
                "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765" } }
            },
            "box.ts.net:8443": {
                "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765" } }
            }
        }
    }"#;
    let insp2 =
        parse_tailscale_serve_inspection_for_bind(dual_routes, "box.ts.net", "127.0.0.1", 8765);
    assert!(matches!(
        insp2.state,
        TailscaleServeState::AlreadyServing { .. }
    ));
    assert!(insp2
        .forwarding_routes
        .contains(&ForwardingRoute::background_https("box.ts.net", "443")));
    assert!(insp2
        .forwarding_routes
        .contains(&ForwardingRoute::background_https("box.ts.net", "8443")));

    // 3. Funnel-enabled route targeting our hub reports Conflict for reuse
    //    AND STILL records forwarding_routes for rollback auth enforcement!
    let funnel_route = r#"{
        "TCP": { "443": { "HTTPS": true } },
        "AllowFunnel": { "box.ts.net:443": true },
        "Web": {
            "box.ts.net:443": {
                "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765" } }
            }
        }
    }"#;
    let insp3 =
        parse_tailscale_serve_inspection_for_bind(funnel_route, "box.ts.net", "127.0.0.1", 8765);
    assert!(matches!(insp3.state, TailscaleServeState::Conflict(_)));
    assert_eq!(insp3.forwarding_routes.len(), 1);
    assert!(insp3.forwarding_routes[0].funnel);
    assert_eq!(
        insp3.forwarding_routes[0].protocol,
        ForwardingProtocol::Https
    );

    // 4. Mixed-handler route (/ -> hub, /other -> another service) reports Conflict
    //    AND STILL records shared-port path-specific removal hint!
    let mixed_route = r#"{
        "TCP": { "443": { "HTTPS": true } },
        "Web": {
            "box.ts.net:443": {
                "Handlers": {
                    "/": { "Proxy": "http://127.0.0.1:8765" },
                    "/other": { "Proxy": "http://127.0.0.1:9999" }
                }
            }
        }
    }"#;
    let insp4 =
        parse_tailscale_serve_inspection_for_bind(mixed_route, "box.ts.net", "127.0.0.1", 8765);
    assert!(matches!(insp4.state, TailscaleServeState::Conflict(_)));
    assert_eq!(insp4.forwarding_routes.len(), 1);
    assert!(insp4.forwarding_routes[0].shared_port);
    assert!(insp4.forwarding_routes[0]
        .removal_hint()
        .contains("--https=443 --set-path=/ off"));

    // 5. Private TCPForward targeting 127.0.0.1:8765 records tcp://box.ts.net:8443 exposure!
    let tcp_route = r#"{
        "TCP": {
            "8443": { "TCPForward": "127.0.0.1:8765" }
        }
    }"#;
    let insp5 =
        parse_tailscale_serve_inspection_for_bind(tcp_route, "box.ts.net", "127.0.0.1", 8765);
    assert_eq!(insp5.forwarding_routes.len(), 1);
    assert_eq!(insp5.forwarding_routes[0].protocol, ForwardingProtocol::Tcp);
    assert!(insp5.forwarding_routes[0]
        .removal_hint()
        .contains("--tcp=8443 off"));

    // 6. Tailscale `Services` Web + TCPForward + HTTP protocol + non-root mount path
    //    + foreground session + TerminateTLS uncertainty (P1-2 & P2-6).
    let services_and_http = r#"{
        "TCP": {
            "80": { "HTTP": true },
            "9443": { "TerminateTLS": "box.ts.net" }
        },
        "Web": {
            "box.ts.net:80": {
                "Handlers": {
                    "/cryo": { "Proxy": "http://127.0.0.1:8765" }
                }
            }
        },
        "Foreground": {
            "sess1": {
                "TCP": { "8443": { "HTTPS": true } },
                "Web": {
                    "box.ts.net:8443": {
                        "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765" } }
                    }
                }
            }
        },
        "Services": {
            "svc:cryo": {
                "TCP": {
                    "443": { "HTTPS": true },
                    "9000": { "TCPForward": "127.0.0.1:8765" }
                },
                "Web": {
                    "cryo.tailnet.ts.net:443": {
                        "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765" } }
                    }
                }
            }
        }
    }"#;
    let insp6 = parse_tailscale_serve_inspection_for_bind(
        services_and_http,
        "box.ts.net",
        "127.0.0.1",
        8765,
    );
    assert!(
        insp6.exposure_uncertain,
        "TerminateTLS must mark exposure_uncertain"
    );
    let hints: Vec<String> = insp6
        .forwarding_routes
        .iter()
        .map(|r| r.removal_hint())
        .collect();
    assert!(
        hints
            .iter()
            .any(|h| h.contains("--http=80 --set-path=/cryo off")),
        "expected HTTP path-specific hint, got: {hints:?}"
    );
    assert!(
        hints
            .iter()
            .any(|h| h.contains("stop the active foreground")),
        "expected foreground session hint, got: {hints:?}"
    );
    assert!(
        hints
            .iter()
            .any(|h| h.contains("--service=svc:cryo --https=443 off")),
        "expected Services HTTPS hint, got: {hints:?}"
    );
    assert!(
        hints
            .iter()
            .any(|h| h.contains("--service=svc:cryo --tcp=9000 off")),
        "expected Services TCP hint, got: {hints:?}"
    );
}

#[test]
fn run_setup_pre_mutation_probe_catches_previous_port_conflict_tcp_and_verified_public_url() {
    let _env_lock = crate::test_support::EnvVarGuard::hold();
    // 1. Port change (`--yes --port 9000`) when PREVIOUS port `8765` has an
    //    existing forwarding route -> rollback restores previous binding with
    //    `force_public = true`, retains `public = true`, and cites `--https=8443 off`.
    let mut env1 = FakeEnv::new();
    env1.service_installed = true;
    env1.config.borrow_mut().port = 8765;
    env1.config.borrow_mut().public = false;
    env1.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
    env1.tailscale_inspections_by_port.borrow_mut().insert(
        8765,
        TailscaleServeInspection {
            state: TailscaleServeState::AlreadyServing {
                url: "https://box.ts.net:8443".into(),
                host: "box.ts.net".into(),
            },
            forwarding_routes: vec![ForwardingRoute::background_https("box.ts.net", "8443")],
            exposure_uncertain: false,
        },
    );
    env1.tailscale_inspections_by_port.borrow_mut().insert(
        9000,
        TailscaleServeInspection::from_state(TailscaleServeState::Available),
    );
    env1.ready_fail_port = Some(9000);
    let mut in1 = Cursor::new(Vec::new());
    let mut out1 = Vec::new();
    let err1 = run_setup(
        &SetupOptions {
            port: Some(9000),
            yes: true,
            ..Default::default()
        },
        &env1,
        &mut in1,
        &mut out1,
        TTY,
    )
    .unwrap_err();
    let msg1 = format!("{err1:#}");
    assert_eq!(*env1.restore_calls.borrow(), vec![(true, true)]);
    assert!(env1.config.borrow().public);
    assert!(
        msg1.contains("--https=8443 off"),
        "expected previous-port route removal guidance, got: {msg1}"
    );

    // 2. Simultaneous Conflict/Funnel HTTPS + private TCPForward routes record
    //    ALL forwarding routes and list BOTH removal commands in rollback!
    let mut env2 = FakeEnv::new();
    env2.service_installed = true;
    env2.config.borrow_mut().public = false;
    env2.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
    env2.tailscale_inspections_by_port.borrow_mut().insert(
        8765,
        TailscaleServeInspection {
            state: TailscaleServeState::Conflict("Funnel enabled".into()),
            forwarding_routes: vec![
                ForwardingRoute::background_https("box.ts.net", "443"),
                ForwardingRoute {
                    scope: ForwardingScope::Background,
                    protocol: ForwardingProtocol::Tcp,
                    host: "box.ts.net".into(),
                    port: "8443".into(),
                    mount_path: None,
                    shared_port: false,
                    shared_host_port: false,
                    foreign_host: false,
                    funnel: false,
                    exclusivity_unconfirmed: false,
                },
            ],
            exposure_uncertain: false,
        },
    );
    *env2.ready_ok.borrow_mut() = false;
    let mut in2 = Cursor::new(Vec::new());
    let mut out2 = Vec::new();
    let err2 = run_setup(
        &SetupOptions {
            yes: true,
            ..Default::default()
        },
        &env2,
        &mut in2,
        &mut out2,
        TTY,
    )
    .unwrap_err();
    let msg2 = format!("{err2:#}");
    assert_eq!(*env2.restore_calls.borrow(), vec![(true, true)]);
    assert!(env2.config.borrow().public);
    assert!(
        msg2.contains("--https=443 off") && msg2.contains("--tcp=8443 off"),
        "expected both HTTPS and TCP removal commands, got: {msg2}"
    );

    // 3. Verified external `--public-url` followed by cancellation records
    //    verified external proxy exposure and refuses open-mode rollback!
    let mut env3 = FakeEnv::new();
    env3.service_installed = true;
    env3.config.borrow_mut().public = false;
    env3.cancel_on_remote_verify = true;
    let mut in3 = Cursor::new(Vec::new());
    let mut out3 = Vec::new();
    let err3 = run_setup(
        &SetupOptions {
            public_url: Some("https://agents.example.com".into()),
            no_tailscale: true,
            yes: true,
            ..Default::default()
        },
        &env3,
        &mut in3,
        &mut out3,
        TTY,
    )
    .unwrap_err();
    let msg3 = format!("{err3:#}");
    assert_eq!(*env3.restore_calls.borrow(), vec![(true, true)]);
    assert!(env3.config.borrow().public);
    assert!(
        msg3.contains("https://agents.example.com"),
        "expected verified external proxy origin in rollback note, got: {msg3}"
    );
}

#[test]
fn run_setup_rollback_warns_honestly_when_live_service_auth_is_unverified() {
    let _env_lock = crate::test_support::EnvVarGuard::hold();
    // 1. Clean pre-activation install error with an existing Serve route on a
    //    previously open hub (`public = false`): rollback skips restarting the
    //    untouched service and MUST warn honestly that the running service may
    //    still be open in memory (NEVER falsely claim bearer auth is active!).
    let mut env1 = FakeEnv::new();
    env1.service_installed = true;
    env1.config.borrow_mut().public = false;
    env1.fail_install_service_clean = true;
    env1.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
    *env1.tailscale_state.borrow_mut() = TailscaleServeState::AlreadyServing {
        url: "https://box.ts.net:8443".into(),
        host: "box.ts.net".into(),
    };
    let mut in1 = Cursor::new(Vec::new());
    let mut out1 = Vec::new();
    let err1 = run_setup(
        &SetupOptions {
            yes: true,
            ..Default::default()
        },
        &env1,
        &mut in1,
        &mut out1,
        TTY,
    )
    .unwrap_err();
    let msg1 = format!("{err1:#}");
    assert!(env1.restore_calls.borrow().is_empty());
    assert!(env1.config.borrow().public);
    assert!(
        msg1.contains("WARNING:") && msg1.contains("was NOT restarted"),
        "expected honest warning about unverified live service, got: {msg1}"
    );
    assert!(
        !msg1.contains("kept bearer auth active"),
        "must NEVER claim bearer auth is active when service was not restarted: {msg1}"
    );

    // 2. `restore_service` failure under surviving Serve route MUST also warn
    //    honestly rather than claiming bearer auth is active!
    let mut env2 = FakeEnv::new();
    env2.service_installed = true;
    env2.config.borrow_mut().public = false;
    env2.fail_restore_service = true;
    env2.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
    *env2.tailscale_state.borrow_mut() = TailscaleServeState::AlreadyServing {
        url: "https://box.ts.net".into(),
        host: "box.ts.net".into(),
    };
    *env2.ready_ok.borrow_mut() = false;
    let mut in2 = Cursor::new(Vec::new());
    let mut out2 = Vec::new();
    let err2 = run_setup(
        &SetupOptions {
            yes: true,
            ..Default::default()
        },
        &env2,
        &mut in2,
        &mut out2,
        TTY,
    )
    .unwrap_err();
    let msg2 = format!("{err2:#}");
    assert!(
        msg2.contains("WARNING:")
            && msg2.contains("service restoration/authentication verification failed"),
        "expected honest warning when service restore fails, got: {msg2}"
    );
    assert!(!msg2.contains("kept bearer auth active"));
}

#[test]
fn run_setup_detects_pre_save_concurrent_edit_and_skips_unchanged_config_rewrite() {
    let _env_lock = crate::test_support::EnvVarGuard::hold();
    // 1. Concurrent edit during `snapshot_service` aborts BEFORE first save.
    let mut env1 = FakeEnv::new();
    env1.service_installed = true;
    let edited = b"# edited concurrently\nhost = \"127.0.0.1\"\nport = 8765\npublic = true\n";
    *env1.mutate_config_on_snapshot.borrow_mut() = Some(edited.to_vec());
    let mut in1 = Cursor::new(Vec::new());
    let mut out1 = Vec::new();
    let err1 = run_setup(
        &SetupOptions {
            no_tailscale: true,
            yes: true,
            ..Default::default()
        },
        &env1,
        &mut in1,
        &mut out1,
        TTY,
    )
    .unwrap_err();
    assert!(format!("{err1:#}").contains("changed concurrently"));
    assert_eq!(*env1.save_calls.borrow(), 0);
    assert_eq!(env1.config_raw_bytes.borrow().as_deref(), Some(&edited[..]));

    // 2. Concurrent edit during pre-mutation Serve probe aborts BEFORE first save.
    let mut env2 = FakeEnv::new();
    env2.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
    *env2.mutate_config_on_serve_probe.borrow_mut() = Some(edited.to_vec());
    let mut in2 = Cursor::new(Vec::new());
    let mut out2 = Vec::new();
    let err2 = run_setup(
        &SetupOptions {
            yes: true,
            ..Default::default()
        },
        &env2,
        &mut in2,
        &mut out2,
        TTY,
    )
    .unwrap_err();
    assert!(format!("{err2:#}").contains("changed concurrently"));
    assert_eq!(*env2.save_calls.borrow(), 0);
    assert_eq!(env2.config_raw_bytes.borrow().as_deref(), Some(&edited[..]));

    // 3. Unchanged rerun preserves hand-written comments without rewriting `cryohub.toml`.
    let env3 = FakeEnv::new();
    let desired = HubConfig {
        default_agent: "agy".into(),
        public: true,
        ..Default::default()
    };
    let commented = format!(
        "# preserve this operator comment\n{}",
        toml::to_string_pretty(&desired).unwrap()
    );
    *env3.config.borrow_mut() = desired;
    *env3.config_raw_bytes.borrow_mut() = Some(commented.as_bytes().to_vec());
    let mut in3 = Cursor::new(Vec::new());
    let mut out3 = Vec::new();
    run_setup(
        &SetupOptions {
            default_agent: Some("agy".into()),
            no_tailscale: true,
            yes: true,
            ..Default::default()
        },
        &env3,
        &mut in3,
        &mut out3,
        TTY,
    )
    .unwrap();
    assert_eq!(
        *env3.save_calls.borrow(),
        0,
        "unchanged config must not be rewritten"
    );
    assert_eq!(
        env3.config_raw_bytes.borrow().as_deref(),
        Some(commented.as_bytes()),
        "hand-written comment must remain verbatim on unchanged rerun"
    );
}

#[test]
fn run_setup_eof_at_interactive_prompts_cancels_cleanly_without_mutating() {
    // 1. EOF at Voice yes/no prompt cancels BEFORE any mutation.
    let env1 = FakeEnv::new();
    let mut in1 = Cursor::new(b"\n".to_vec()); // Enter for default worker agent, then EOF!
    let mut out1 = Vec::new();
    let err1 = run_setup(
        &SetupOptions {
            no_tailscale: true,
            ..Default::default()
        },
        &env1,
        &mut in1,
        &mut out1,
        TTY,
    )
    .unwrap_err();
    assert!(format!("{err1:#}").contains("cancelled"));
    assert_eq!(*env1.save_calls.borrow(), 0);
    assert!(env1.service_calls.borrow().is_empty());
    assert_eq!(*env1.voice_create_calls.borrow(), 0);

    // 2. EOF at Voice API key prompt cancels BEFORE any mutation.
    let env2 = FakeEnv::new();
    let mut in2 = Cursor::new(b"\ny\n".to_vec()); // Default worker, yes to voice, then EOF!
    let mut out2 = Vec::new();
    let err2 = run_setup(
        &SetupOptions {
            no_tailscale: true,
            ..Default::default()
        },
        &env2,
        &mut in2,
        &mut out2,
        TTY,
    )
    .unwrap_err();
    assert!(format!("{err2:#}").contains("cancelled"));
    assert_eq!(*env2.save_calls.borrow(), 0);
    assert!(env2.service_calls.borrow().is_empty());
    assert_eq!(*env2.voice_create_calls.borrow(), 0);

    // 3. EOF at Tailscale Serve confirmation prompt cancels BEFORE any mutation!
    let mut env3 = FakeEnv::new();
    env3.config_existed_before = false;
    env3.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
    let mut in3 = Cursor::new(b"\nn\n".to_vec()); // Default worker, no voice, EOF at Tailscale y/N!
    let mut out3 = Vec::new();
    let err3 = run_setup(&SetupOptions::default(), &env3, &mut in3, &mut out3, TTY).unwrap_err();
    assert!(format!("{err3:#}").contains("cancelled"));
    assert_eq!(*env3.save_calls.borrow(), 0);
    assert!(env3.service_calls.borrow().is_empty());
    assert!(env3.tailscale_enable_calls.borrow().is_empty());
}

#[test]
fn run_setup_round11_ipv6_uncertain_partial_proxy_live_verify_and_chamber_root_race() {
    let _env_lock = crate::test_support::EnvVarGuard::hold();
    // 1. P1-1(a): IPv6 `::1` bind host STILL gets locked pre-mutation exposure
    //    inspection and refuses open-mode rollback when a Serve/Service route
    //    targets `[::1]:8765`!
    let mut env_v6 = FakeEnv::new();
    env_v6.service_installed = true;
    env_v6.config.borrow_mut().host = "::1".into();
    env_v6.config.borrow_mut().public = false;
    env_v6.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
    let v6_json = r#"{
        "TCP": { "443": { "HTTPS": true } },
        "Web": {
            "box.ts.net:443": {
                "Handlers": { "/": { "Proxy": "http://[::1]:8765" } }
            }
        }
    }"#;
    let v6_insp = parse_tailscale_serve_inspection_for_bind(v6_json, "box.ts.net", "::1", 8765);
    assert_eq!(v6_insp.forwarding_routes.len(), 1);
    env_v6
        .tailscale_inspections_by_port
        .borrow_mut()
        .insert(8765, v6_insp);
    *env_v6.ready_ok.borrow_mut() = false;
    let mut in_v6 = Cursor::new(Vec::new());
    let mut out_v6 = Vec::new();
    assert!(run_setup(
        &SetupOptions {
            yes: true,
            ..Default::default()
        },
        &env_v6,
        &mut in_v6,
        &mut out_v6,
        TTY,
    )
    .is_err());
    assert_eq!(*env_v6.restore_calls.borrow(), vec![(true, true)]);
    assert!(env_v6.config.borrow().public);

    // 2. P1-1(b): `TailscaleIdentityLookup::Uncertain` (command timeout / invalid
    //    JSON) marks exposure uncertain and refuses open-mode rollback!
    assert!(matches!(
        parse_tailscale_identity_checked("not json"),
        TailscaleIdentityLookup::Uncertain(_)
    ));
    assert_eq!(
        parse_tailscale_identity_checked(r#"{"BackendState":"Stopped"}"#),
        TailscaleIdentityLookup::Unavailable
    );
    let mut env_unc = FakeEnv::new();
    env_unc.service_installed = true;
    env_unc.config.borrow_mut().public = false;
    *env_unc.tailscale_id_lookup_override.borrow_mut() =
        Some(TailscaleIdentityLookup::Uncertain("timed out".into()));
    *env_unc.ready_ok.borrow_mut() = false;
    let mut in_unc = Cursor::new(Vec::new());
    let mut out_unc = Vec::new();
    assert!(run_setup(
        &SetupOptions {
            yes: true,
            ..Default::default()
        },
        &env_unc,
        &mut in_unc,
        &mut out_unc,
        TTY,
    )
    .is_err());
    assert_eq!(*env_unc.restore_calls.borrow(), vec![(true, true)]);
    assert!(env_unc.config.borrow().public);

    // 3. P1-3: Partial external-origin verification (`/` HMAC verified, then
    //    `/api/whoami` fails or cancels) STILL records external proxy exposure
    //    and enforces `public = true` + `force_public = true` on rollback!
    let mut env_part = FakeEnv::new();
    env_part.service_installed = true;
    env_part.config.borrow_mut().public = false;
    env_part.remote_origin_ok = false;
    env_part.partial_remote_forwarding_observed = true;
    env_part.cancel_on_remote_verify = true;
    let mut in_part = Cursor::new(Vec::new());
    let mut out_part = Vec::new();
    let err_part = run_setup(
        &SetupOptions {
            public_url: Some("https://proxy.example.com".into()),
            no_tailscale: true,
            yes: true,
            ..Default::default()
        },
        &env_part,
        &mut in_part,
        &mut out_part,
        TTY,
    )
    .unwrap_err();
    let msg_part = format!("{err_part:#}");
    assert_eq!(*env_part.restore_calls.borrow(), vec![(true, true)]);
    assert!(env_part.config.borrow().public);
    assert!(msg_part.contains("https://proxy.example.com"));

    // 4. P1-4: Rollback NEVER claims live bearer auth is verified when service
    //    was uninstalled (`Removed`), left stopped (`RestoredInactive`), or when
    //    post-restore live readiness verification fails!
    // (a) Removed (no prior snapshot — e.g. foreground open hub owns port):
    let mut env_rem = FakeEnv::new();
    env_rem.service_installed = false;
    env_rem.config.borrow_mut().public = false;
    env_rem.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
    *env_rem.tailscale_state.borrow_mut() = TailscaleServeState::AlreadyServing {
        url: "https://box.ts.net".into(),
        host: "box.ts.net".into(),
    };
    *env_rem.ready_ok.borrow_mut() = false;
    let mut in_rem = Cursor::new(Vec::new());
    let mut out_rem = Vec::new();
    let err_rem = run_setup(
        &SetupOptions {
            yes: true,
            ..Default::default()
        },
        &env_rem,
        &mut in_rem,
        &mut out_rem,
        TTY,
    )
    .unwrap_err();
    let msg_rem = format!("{err_rem:#}");
    assert!(
        msg_rem.contains("WARNING:")
            && msg_rem.contains("no managed Cryohub service is running")
            && !msg_rem.contains("verified it live"),
        "uninstalled service must warn about potential foreground listener: {msg_rem}"
    );

    // (b) RestoredInactive (prior service was stopped):
    let mut env_inact = FakeEnv::new();
    env_inact.service_installed = true;
    env_inact.restore_service_outcome =
        Some(crate::service::ServiceRestoreOutcome::RestoredInactive);
    env_inact.config.borrow_mut().public = false;
    env_inact.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
    *env_inact.tailscale_state.borrow_mut() = TailscaleServeState::AlreadyServing {
        url: "https://box.ts.net".into(),
        host: "box.ts.net".into(),
    };
    *env_inact.ready_ok.borrow_mut() = false;
    let mut in_inact = Cursor::new(Vec::new());
    let mut out_inact = Vec::new();
    let err_inact = run_setup(
        &SetupOptions {
            yes: true,
            ..Default::default()
        },
        &env_inact,
        &mut in_inact,
        &mut out_inact,
        TTY,
    )
    .unwrap_err();
    let msg_inact = format!("{err_inact:#}");
    assert!(
        msg_inact.contains("left the restored OS service stopped")
            && !msg_inact.contains("verified it live"),
        "stopped restored service must not claim live auth: {msg_inact}"
    );

    // (c) RestoredActive whose live readiness check fails:
    let mut env_unver = FakeEnv::new();
    env_unver.service_installed = true;
    env_unver.restore_service_outcome = Some(crate::service::ServiceRestoreOutcome::RestoredActive);
    env_unver.config.borrow_mut().public = false;
    env_unver.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
    *env_unver.tailscale_state.borrow_mut() = TailscaleServeState::AlreadyServing {
        url: "https://box.ts.net".into(),
        host: "box.ts.net".into(),
    };
    *env_unver.ready_ok.borrow_mut() = false;
    let mut in_unver = Cursor::new(Vec::new());
    let mut out_unver = Vec::new();
    let err_unver = run_setup(
        &SetupOptions {
            yes: true,
            ..Default::default()
        },
        &env_unver,
        &mut in_unver,
        &mut out_unver,
        TTY,
    )
    .unwrap_err();
    let msg_unver = format!("{err_unver:#}");
    assert!(
        msg_unver.contains("WARNING: live bearer authentication could NOT be fully verified")
            && msg_unver.contains("restored service live auth check failed"),
        "failed post-restore live auth check must emit WARNING: {msg_unver}"
    );

    // 5. P3-1: Concurrent edit during `ensure_chamber_root` is caught BEFORE
    //    the first `save_config` without overwriting external edits!
    let env_dir = FakeEnv::new();
    let ext = b"# edited during chamber root creation\nhost = \"127.0.0.1\"\nport = 8765\npublic = true\n";
    *env_dir.mutate_config_on_ensure_chamber_root.borrow_mut() = Some(ext.to_vec());
    let mut in_dir = Cursor::new(Vec::new());
    let mut out_dir = Vec::new();
    let err_dir = run_setup(
        &SetupOptions {
            no_tailscale: true,
            yes: true,
            ..Default::default()
        },
        &env_dir,
        &mut in_dir,
        &mut out_dir,
        TTY,
    )
    .unwrap_err();
    assert!(format!("{err_dir:#}").contains("changed concurrently"));
    assert_eq!(*env_dir.save_calls.borrow(), 0);
    assert_eq!(env_dir.config_raw_bytes.borrow().as_deref(), Some(&ext[..]));
}

#[test]
fn verify_origin_routes_http_detailed_records_partial_forwarding_when_whoami_fails() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    // Helper spawning a bounded, non-blocking test HTTP server (P3-3: never hangs
    // if the client stops after the first request).
    let run_mock = |omit_security_headers: bool| -> RemoteOriginProbe {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let token = TEST_TOKEN.to_string();
        let pid = std::process::id();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);

        let handle = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let mut handled = 0usize;
            while handled < 2
                && !stop_bg.load(Ordering::Acquire)
                && std::time::Instant::now() < deadline
            {
                let mut stream = match listener.accept() {
                    Ok((s, _)) => s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    Err(_) => break,
                };
                handled += 1;
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let nonce = req
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case(SETUP_CHALLENGE_HEADER)
                            .then(|| v.trim().to_string())
                    })
                    .unwrap_or_default();
                if path == "/" {
                    let proof =
                        crate::hub::auth::compute_setup_challenge_proof(&token, pid, "/", &nonce);
                    let sec_hdrs = if omit_security_headers {
                        ""
                    } else {
                        "X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n"
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\n\
                         Content-Length: 2\r\n\
                         {sec_hdrs}\
                         {SETUP_PID_HEADER}: {pid}\r\n\
                         {SETUP_PROOF_HEADER}: {proof}\r\n\
                         Connection: close\r\n\r\nOK"
                    );
                    let _ = stream.write_all(resp.as_bytes());
                } else {
                    let _ = stream.write_all(
                        b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                }
            }
        });

        let probe =
            verify_origin_routes_http_detailed(&format!("http://{addr}"), TEST_TOKEN, Some(pid));
        stop.store(true, Ordering::Release);
        let _ = handle.join();
        probe
    };

    // 1. Valid `/` with security headers + 502 on `/api/whoami` -> forwarding_observed=true, verification=Err.
    let probe1 = run_mock(false);
    assert!(
        probe1.forwarding_observed,
        "valid `/` HMAC proof MUST set forwarding_observed=true even when `/api/whoami` returns 502"
    );
    assert!(
        probe1.verification.is_err(),
        "502 on `/api/whoami` must still fail full verification"
    );

    // 2. P1-3: Reverse proxy strips security headers while forwarding valid PID+HMAC
    //    from Cryohub on `/` -> MUST STILL set forwarding_observed=true while
    //    refusing credential issuance (`verification.is_err()`)!
    let probe2 = run_mock(true);
    assert!(
        probe2.forwarding_observed,
        "cryptographic PID+HMAC proof on `/` MUST establish forwarding_observed=true even if proxy strips security headers"
    );
    assert!(
        probe2.verification.is_err(),
        "missing security headers must still block credential issuance"
    );
}

#[test]
fn round12_tailscale_status_classification_malformed_json_shared_host_and_shell_quoting() {
    // 1. P1-1: Transport/connection error ("failed to connect to local tailscaled")
    //    and ambiguous non-zero exits MUST classify as Uncertain, NOT Unavailable!
    assert!(matches!(
        classify_tailscale_status_output(
            false,
            Some(1),
            b"",
            b"failed to connect to local tailscaled (which appears to be running)"
        ),
        TailscaleIdentityLookup::Uncertain(_)
    ));
    assert!(matches!(
        classify_tailscale_status_output(false, Some(1), b"", b"Tailscale is stopped."),
        TailscaleIdentityLookup::Uncertain(_)
    ));
    // Positively structured JSON BackendState=Stopped/NeedsLogin -> Unavailable.
    assert_eq!(
        classify_tailscale_status_output(false, Some(1), br#"{"BackendState":"Stopped"}"#, b""),
        TailscaleIdentityLookup::Unavailable
    );
    assert_eq!(
        classify_tailscale_status_output(true, Some(0), br#"{"BackendState":"NeedsLogin"}"#, b""),
        TailscaleIdentityLookup::Unavailable
    );

    // 2. P2-2: Malformed Serve structures MUST mark exposure_uncertain=true and
    //    NEVER yield Available or AlreadyServing!
    for (name, bad_json) in [
        ("non-object Web", r#"{"Web": "corrupt"}"#),
        (
            "non-object Handlers",
            r#"{"Web": {"box.ts.net:443": {"Handlers": ["bad"]}}}"#,
        ),
        (
            "non-object handler",
            r#"{"Web": {"box.ts.net:443": {"Handlers": {"/": "http://127.0.0.1:8765"}}}}"#,
        ),
        (
            "non-string Proxy",
            r#"{"Web": {"box.ts.net:443": {"Handlers": {"/": {"Proxy": 8765}}}}}"#,
        ),
        (
            "non-string TCPForward",
            r#"{"TCP": {"8443": {"TCPForward": 8765}}}"#,
        ),
        ("non-object AllowFunnel", r#"{"AllowFunnel": true}"#),
        (
            "non-bool AllowFunnel value",
            r#"{"AllowFunnel": {"box.ts.net:443": "yes"}}"#,
        ),
        ("bad Web host:port key", r#"{"Web": {"no-port": {}}}"#),
    ] {
        let insp =
            parse_tailscale_serve_inspection_for_bind(bad_json, "box.ts.net", "127.0.0.1", 8765);
        assert!(
            insp.exposure_uncertain,
            "case `{name}` must set exposure_uncertain=true: {insp:?}"
        );
        assert!(
            matches!(insp.state, TailscaleServeState::Unknown(_)),
            "case `{name}` must return Unknown (never Available): {insp:?}"
        );
    }

    // 3. P2-3: Cross-host shared port 443 MUST conflict (not Available / AlreadyServing),
    //    mark shared_host_port=true, and warn instead of suggesting blind `--https=443 off`!
    let shared_host_json = r#"{
        "TCP": { "443": { "HTTPS": true } },
        "Web": {
            "box.ts.net:443": {
                "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765" } }
            },
            "other.ts.net:443": {
                "Handlers": { "/": { "Proxy": "http://127.0.0.1:3000" } }
            }
        }
    }"#;
    let insp_shared = parse_tailscale_serve_inspection_for_bind(
        shared_host_json,
        "box.ts.net",
        "127.0.0.1",
        8765,
    );
    assert!(
        matches!(insp_shared.state, TailscaleServeState::Conflict(_)),
        "shared-host port 443 must Conflict, got: {insp_shared:?}"
    );
    assert_eq!(insp_shared.forwarding_routes.len(), 1);
    assert!(insp_shared.forwarding_routes[0].shared_host_port);
    assert!(insp_shared.forwarding_routes[0].shared_port);
    let shared_hint = insp_shared.forwarding_routes[0].removal_hint();
    assert!(
        shared_hint.contains("shared across multiple hostnames")
            && !shared_hint.contains("--https=443 off"),
        "shared-host hint must warn about shared TCP listener: {shared_hint}"
    );

    // Foreign host alone on :443 targeting Cryohub -> conflict_443 AND foreign_host hint.
    let foreign_host_json = r#"{
        "TCP": { "443": { "HTTPS": true } },
        "Web": {
            "alias.ts.net:443": {
                "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765" } }
            }
        }
    }"#;
    let insp_foreign = parse_tailscale_serve_inspection_for_bind(
        foreign_host_json,
        "box.ts.net",
        "127.0.0.1",
        8765,
    );
    assert!(
        matches!(insp_foreign.state, TailscaleServeState::Conflict(_)),
        "foreign host occupying :443 must Conflict: {insp_foreign:?}"
    );
    assert_eq!(insp_foreign.forwarding_routes.len(), 1);
    assert!(insp_foreign.forwarding_routes[0].foreign_host);
    let foreign_hint = insp_foreign.forwarding_routes[0].removal_hint();
    assert!(
        foreign_hint.contains("different hostname") && !foreign_hint.contains("--https=443 off"),
        "foreign-host hint must not recommend current-hostname off command: {foreign_hint}"
    );

    // 4. P2-5: Mount paths / service names containing spaces, single quotes,
    //    shell metacharacters, and ANSI control chars are sanitized and quoted.
    let tricky_route = ForwardingRoute {
        scope: ForwardingScope::Background,
        protocol: ForwardingProtocol::Https,
        host: "box.ts.net".into(),
        port: "443".into(),
        mount_path: Some("/my app's;rm\x1b[31m".into()),
        shared_port: true,
        shared_host_port: false,
        foreign_host: false,
        funnel: false,
        exclusivity_unconfirmed: false,
    };
    let tricky_hint = tricky_route.removal_hint();
    assert!(
        !tricky_hint.contains('\x1b'),
        "control characters must be sanitized: {tricky_hint:?}"
    );
    assert!(
        tricky_hint.contains("--set-path='/my app'\\''s;rm?[31m'"),
        "dynamic mount path must be safely POSIX single-quoted: {tricky_hint}"
    );
    assert_eq!(sanitize_terminal_text("a\nb\x1bc"), "a?b?c");
    assert_eq!(shell_quote_arg("/cryo"), "/cryo");
    assert_eq!(shell_quote_arg("/a b"), "'/a b'");
}

#[test]
fn round12_setup_probes_effective_snapshot_binding_and_rechecks_before_open_mode_rollback() {
    let _env_lock = crate::test_support::EnvVarGuard::hold();
    // 1. P1-2: cryohub.toml specifies port 8765, but the snapshotted OS service
    //    runs `daemon --port 9001` (and an existing Serve route targets 9001!).
    //    Setup requesting port 9000 MUST probe 9001 under lock, detect the
    //    existing forwarding route, refuse open-mode rollback, AND verify live
    //    post-restore bearer auth against 9001 (NOT 8765)!
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let mut env = FakeEnv::new();
        env.service_installed = true;
        env.config.borrow_mut().port = 8765;
        env.config.borrow_mut().public = false;
        env.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
        let mut snap_9001 = fake_service_snapshot_with_args(&["--port", "9001"]);
        #[cfg(target_os = "linux")]
        {
            snap_9001.unit_file_state = "enabled".into();
            snap_9001.was_active = true;
        }
        #[cfg(target_os = "macos")]
        {
            snap_9001.was_loaded = true;
            snap_9001.was_active = true;
        }
        *env.service_snapshot_override.borrow_mut() = Some(snap_9001);
        env.tailscale_inspections_by_port.borrow_mut().insert(
            9001,
            TailscaleServeInspection {
                state: TailscaleServeState::AlreadyServing {
                    url: "https://box.ts.net:8443".into(),
                    host: "box.ts.net".into(),
                },
                forwarding_routes: vec![ForwardingRoute::background_https("box.ts.net", "8443")],
                exposure_uncertain: false,
            },
        );
        env.tailscale_inspections_by_port.borrow_mut().insert(
            8765,
            TailscaleServeInspection::from_state(TailscaleServeState::Available),
        );
        env.tailscale_inspections_by_port.borrow_mut().insert(
            9000,
            TailscaleServeInspection::from_state(TailscaleServeState::Available),
        );
        env.ready_fail_port = Some(9000);

        let mut in1 = Cursor::new(Vec::new());
        let mut out1 = Vec::new();
        let err1 = run_setup(
            &SetupOptions {
                port: Some(9000),
                yes: true,
                ..Default::default()
            },
            &env,
            &mut in1,
            &mut out1,
            TTY,
        )
        .unwrap_err();
        let msg1 = format!("{err1:#}");
        assert!(
            env.config.borrow().public,
            "route targeting effective snapshot port 9001 must prevent open-mode rollback: {msg1}"
        );
        assert_eq!(*env.restore_calls.borrow(), vec![(true, true)]);
        assert!(
            env.ready_calls
                .borrow()
                .iter()
                .any(|(_, p, _, _)| *p == 9001),
            "post-restore live auth verification must probe effective port 9001, got: {:?}",
            *env.ready_calls.borrow()
        );
        assert!(
            msg1.contains("verified it live on the restored service"),
            "expected verified live auth on restored port 9001, got: {msg1}"
        );

        // 1b. Legacy service snapshot pointing to `current_exe()` WITHOUT
        //     explicit `XDG_CONFIG_HOME` passes viability preflight (can safely
        //     receive `--public`) yet still marks effective binding uncertain:
        //     rollback refuses open mode AND refuses claiming live auth verified!
        let cur_exe = std::env::current_exe().unwrap();
        let mut env_unp = FakeEnv::new();
        env_unp.service_installed = true;
        env_unp.config.borrow_mut().public = false;
        #[cfg(target_os = "linux")]
        {
            let exec_start =
                crate::service::systemd_exec_start(&cur_exe.to_string_lossy(), &["daemon"]);
            *env_unp.service_snapshot_override.borrow_mut() =
                Some(crate::service::ServiceSnapshot {
                    files: vec![(
                        PathBuf::from("/tmp/legacy-no-xdg.service"),
                        format!("[Service]\nExecStart={exec_start}\n").into_bytes(),
                    )],
                    file_modes: vec![0o644],
                    file_identities: vec![None],
                    unit_file_state: "enabled".into(),
                    was_active: true,
                    was_liveness_uncertain: false,
                    has_unverified_drop_ins: false,
                    preserve_shutdown: false,
                });
        }
        #[cfg(target_os = "macos")]
        {
            let exe_xml = crate::service::xml_escape(&cur_exe.to_string_lossy());
            *env_unp.service_snapshot_override.borrow_mut() =
                Some(crate::service::ServiceSnapshot {
                    plist_path: PathBuf::from("/tmp/legacy-no-xdg.plist"),
                    plist_bytes: Some(
                        format!(
                            "<plist version=\"1.0\"><dict><key>Label</key><string>legacy-no-xdg</string><key>ProgramArguments</key><array><string>{exe_xml}</string><string>daemon</string></array></dict></plist>"
                        )
                        .into_bytes(),
                    ),
                    plist_mode: Some(0o644),
                    plist_identity: None,
                    was_loaded: true,
                    was_active: true,
                    disabled_override: None,
                });
        }
        *env_unp.ready_ok.borrow_mut() = false;
        let mut in_u = Cursor::new(Vec::new());
        let mut out_u = Vec::new();
        let err_u = run_setup(
            &SetupOptions {
                no_tailscale: true,
                yes: true,
                ..Default::default()
            },
            &env_unp,
            &mut in_u,
            &mut out_u,
            TTY,
        )
        .unwrap_err();
        let msg_u = format!("{err_u:#}");
        assert!(env_unp.config.borrow().public);
        assert_eq!(*env_unp.restore_calls.borrow(), vec![(true, true)]);
        assert!(
            msg_u.contains("WARNING: live bearer authentication could NOT be fully verified"),
            "unresolved snapshot binding must warn instead of claiming live auth verified: {msg_u}"
        );
    }

    // 2. P2-1: Route added to the previous port DURING setup (with NO Serve
    //    attempt by setup!) MUST be caught by rollback's fresh pre-open-mode
    //    recheck before restoring `public = false`!
    let mut env2 = FakeEnv::new();
    env2.service_installed = true;
    env2.config.borrow_mut().port = 8765;
    env2.config.borrow_mut().public = false;
    env2.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
    *env2.tailscale_state_queue.borrow_mut() = VecDeque::from([
        TailscaleServeState::Available, // initial locked pre-mutation probe sees clean state
        TailscaleServeState::AlreadyServing {
            url: "https://box.ts.net:8443".into(),
            host: "box.ts.net".into(),
        }, // rollback fresh pre-open-mode recheck catches newly added route!
    ]);
    *env2.ready_ok.borrow_mut() = false;
    let mut in2 = Cursor::new(Vec::new());
    let mut out2 = Vec::new();
    let err2 = run_setup(
        &SetupOptions {
            yes: true,
            ..Default::default()
        },
        &env2,
        &mut in2,
        &mut out2,
        TTY,
    )
    .unwrap_err();
    let msg2 = format!("{err2:#}");
    assert!(
        env2.config.borrow().public,
        "fresh rollback recheck must catch route added during setup and retain public=true: {msg2}"
    );
    assert_eq!(*env2.restore_calls.borrow(), vec![(true, true)]);
    assert!(
        msg2.contains("--https=8443 off"),
        "expected newly observed :8443 route in rollback message: {msg2}"
    );
}

#[test]
fn round13_tailscale_nostate_strict_serve_validation_sanitization_and_rollback_hardening() {
    let _env_lock = crate::test_support::EnvVarGuard::hold();
    // 1. P1-1: `BackendState: "NoState"` MUST classify as Uncertain (not Unavailable).
    assert!(matches!(
        parse_tailscale_identity_checked(r#"{"BackendState":"NoState"}"#),
        TailscaleIdentityLookup::Uncertain(_)
    ));

    // 2. P2-1: Invalid TCP/Web port keys, contradictory TCP modes, and
    //    contradictory/unknown Web handler actions MUST mark exposure_uncertain
    //    and NEVER yield Available!
    for (name, bad_json) in [
        ("port 0 in TCP", r#"{"TCP": {"0": {"HTTPS": true}}}"#),
        (
            "port 70000 in TCP",
            r#"{"TCP": {"70000": {"HTTPS": true}}}"#,
        ),
        (
            "leading-zero port in TCP",
            r#"{"TCP": {"00443": {"HTTPS": true}}}"#,
        ),
        (
            "non-numeric TCP port",
            r#"{"TCP": {"https": {"HTTPS": true}}}"#,
        ),
        (
            "contradictory TCP HTTP+HTTPS",
            r#"{"TCP": {"443": {"HTTP": true, "HTTPS": true}}}"#,
        ),
        (
            "contradictory TCP HTTPS+TCPForward",
            r#"{"TCP": {"443": {"HTTPS": true, "TCPForward": "127.0.0.1:8765"}}}"#,
        ),
        (
            "invalid Web port 0",
            r#"{"Web": {"box.ts.net:0": {"Handlers": {"/": {"Text": "hi"}}}}}"#,
        ),
        (
            "contradictory Web Proxy+Text",
            r#"{"TCP": {"8443": {"HTTPS": true}}, "Web": {"box.ts.net:8443": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:9999", "Text": "hi"}}}}}"#,
        ),
        (
            "unrecognized Web handler action",
            r#"{"TCP": {"8443": {"HTTPS": true}}, "Web": {"box.ts.net:8443": {"Handlers": {"/": {"FutureAction": "x"}}}}}"#,
        ),
    ] {
        let insp =
            parse_tailscale_serve_inspection_for_bind(bad_json, "box.ts.net", "127.0.0.1", 8765);
        assert!(
            insp.exposure_uncertain,
            "case `{name}` must mark exposure_uncertain=true: {insp:?}"
        );
        assert!(
            !matches!(
                insp.state,
                TailscaleServeState::Available | TailscaleServeState::AlreadyServing { .. }
            ),
            "case `{name}` must never return Available/AlreadyServing: {insp:?}"
        );
    }

    // 3. P3-4: Control characters in entry host / dns_name are sanitized in Conflict strings.
    let ctrl_host_json = r#"{
        "TCP": { "443": { "HTTPS": true } },
        "Web": {
            "evil\u001b[31m.ts.net:443": {
                "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765" } }
            }
        }
    }"#;
    match parse_tailscale_serve_state_for_bind(ctrl_host_json, "box.ts.net", "127.0.0.1", 8765) {
        TailscaleServeState::Conflict(msg) | TailscaleServeState::Unknown(msg) => {
            assert!(
                !msg.contains('\x1b'),
                "diagnostic must sanitize ANSI ESC: {msg:?}"
            );
        }
        other => panic!("expected Conflict or Unknown, got {other:?}"),
    }

    // 4. P1-3 (a): Concurrent external edit changing cryohub.toml to `port = 9001`
    //    & `public = false` while a Serve route targets 9001 (with 8765 clean!)
    //    MUST be discovered BEFORE open-mode decision, preserve concurrent bytes,
    //    and enforce `force_public = true` on service restoration!
    let mut env_c1 = FakeEnv::new();
    env_c1.service_installed = true;
    env_c1.config.borrow_mut().port = 8765;
    env_c1.config.borrow_mut().public = false;
    env_c1.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
    env_c1.tailscale_inspections_by_port.borrow_mut().insert(
        8765,
        TailscaleServeInspection::from_state(TailscaleServeState::Available),
    );
    env_c1.tailscale_inspections_by_port.borrow_mut().insert(
        9001,
        TailscaleServeInspection {
            state: TailscaleServeState::AlreadyServing {
                url: "https://box.ts.net:8443".into(),
                host: "box.ts.net".into(),
            },
            forwarding_routes: vec![ForwardingRoute::background_https("box.ts.net", "8443")],
            exposure_uncertain: false,
        },
    );
    *env_c1.mutate_config_externally_on_ready.borrow_mut() = Some(HubConfig {
        port: 9001,
        public: false,
        owner_name: "ConcurrentPort9001".into(),
        ..Default::default()
    });
    *env_c1.ready_ok.borrow_mut() = false;
    let mut in_c1 = Cursor::new(Vec::new());
    let mut out_c1 = Vec::new();
    let err_c1 = run_setup(
        &SetupOptions {
            yes: true,
            ..Default::default()
        },
        &env_c1,
        &mut in_c1,
        &mut out_c1,
        TTY,
    )
    .unwrap_err();
    let msg_c1 = format!("{err_c1:#}");
    assert_eq!(
        *env_c1.restore_calls.borrow(),
        vec![(true, true)],
        "concurrent edit to Serve-exposed port 9001 must force_public=true on restore: {msg_c1}"
    );
    assert_eq!(env_c1.config.borrow().owner_name, "ConcurrentPort9001");
    assert_eq!(env_c1.config.borrow().port, 9001);
    assert!(
        msg_c1.contains("--https=8443 off"),
        "rollback must report the Serve route discovered on concurrent port 9001: {msg_c1}"
    );

    // 5. P1-3 (b): Unparseable concurrent edit to cryohub.toml fails closed
    //    (`force_public = true`) without clobbering the file!
    let mut env_c2 = FakeEnv::new();
    env_c2.service_installed = true;
    env_c2.config.borrow_mut().public = false;
    *env_c2.mutate_config_raw_externally_on_ready.borrow_mut() =
        Some(b"{{{ invalid toml concurrent edit".to_vec());
    *env_c2.ready_ok.borrow_mut() = false;
    let mut in_c2 = Cursor::new(Vec::new());
    let mut out_c2 = Vec::new();
    let err_c2 = run_setup(
        &SetupOptions {
            no_tailscale: true,
            yes: true,
            ..Default::default()
        },
        &env_c2,
        &mut in_c2,
        &mut out_c2,
        TTY,
    )
    .unwrap_err();
    let msg_c2 = format!("{err_c2:#}");
    assert_eq!(
        *env_c2.restore_calls.borrow(),
        vec![(true, true)],
        "unparseable concurrent cryohub.toml must fail closed with force_public=true: {msg_c2}"
    );
    assert_eq!(
        env_c2.config_raw_bytes.borrow().as_deref(),
        Some(&b"{{{ invalid toml concurrent edit"[..])
    );

    // 6. P2-2 (a): Consolidating an earlier exclusive :443 observation with a
    //    later shared-host :443 observation emits ONLY the shared-host warning
    //    (NEVER conflicting `--https=443 off`).
    let mut env_m = FakeEnv::new();
    env_m.service_installed = true;
    env_m.config.borrow_mut().public = false;
    env_m.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
    let mut rb = rollback::SetupRollback::new(
        None,
        HubConfig::default(),
        "127.0.0.1".into(),
        8765,
        false,
        None,
        vec![ForwardingRoute::background_https("box.ts.net", "443")],
        Some(ts_id("node-1", "box.ts.net")),
        false,
        false,
        "127.0.0.1".into(),
        8765,
    );
    let mut upgraded = ForwardingRoute::background_https("box.ts.net", "443");
    upgraded.shared_port = true;
    upgraded.shared_host_port = true;
    rb.record_inspection(&TailscaleServeInspection {
        state: TailscaleServeState::Conflict("shared host".into()),
        forwarding_routes: vec![upgraded],
        exposure_uncertain: false,
    });
    assert_eq!(rb.observed_forwarding_routes.len(), 1);
    assert!(rb.observed_forwarding_routes[0].shared_host_port);
    let hint = rb.observed_forwarding_routes[0].removal_hint();
    assert!(
        hint.contains("shared across multiple hostnames") && !hint.contains("--https=443 off"),
        "merged shared-host route must not recommend blind --https=443 off: {hint}"
    );

    // 7. P2-2 (b): Conflict("foreign :443") after attempted Serve activation
    //    must NOT recommend blind `tailscale serve --https=443 off`!
    let mut env_f = FakeEnv::new();
    env_f.service_installed = true;
    env_f.config.borrow_mut().public = false;
    env_f.tailscale_id = Some(ts_id("node-A", "a.ts.net"));
    env_f.activate_sets_serving = false;
    *env_f.tailscale_state_queue.borrow_mut() = VecDeque::from([
        TailscaleServeState::Available,
        TailscaleServeState::Available,
        TailscaleServeState::Available,
        TailscaleServeState::Available,
        TailscaleServeState::Available,
        TailscaleServeState::Available,
        TailscaleServeState::Conflict("foreign :443".into()),
        TailscaleServeState::Conflict("foreign :443".into()),
    ]);
    let mut in_f = Cursor::new(Vec::new());
    let mut out_f = Vec::new();
    let err_f = run_setup(
        &SetupOptions {
            tailscale: true,
            yes: true,
            ..Default::default()
        },
        &env_f,
        &mut in_f,
        &mut out_f,
        TTY,
    )
    .unwrap_err();
    let msg_f = format!("{err_f:#}");
    assert!(
        !msg_f.contains("`tailscale serve --https=443 off`"),
        "unconfirmed :443 conflict must NOT blindly suggest `--https=443 off`: {msg_f}"
    );
    assert!(
        msg_f.contains("do not remove port 443 if it belongs to or is shared with another service"),
        "expected safe manual inspection guidance: {msg_f}"
    );
}

#[test]
fn round14_rollback_revalidation_historical_foreign_downgrade_strict_schema_and_bounded_reads() {
    let _env_lock = crate::test_support::EnvVarGuard::hold();

    // 1. P1-2 (a): Configuration changes AGAIN while rollback is checking
    //    Tailscale -> rollback detects the second edit, preserves it on disk,
    //    probes the new port, and forces `force_public = true`!
    let mut env_r1 = FakeEnv::new();
    env_r1.service_installed = true;
    env_r1.config.borrow_mut().port = 8765;
    env_r1.config.borrow_mut().public = false;
    env_r1.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
    env_r1.tailscale_inspections_by_port.borrow_mut().insert(
        8765,
        TailscaleServeInspection::from_state(TailscaleServeState::Available),
    );
    env_r1.tailscale_inspections_by_port.borrow_mut().insert(
        9002,
        TailscaleServeInspection {
            state: TailscaleServeState::AlreadyServing {
                url: "https://box.ts.net:8443".into(),
                host: "box.ts.net".into(),
            },
            forwarding_routes: vec![ForwardingRoute::background_https("box.ts.net", "8443")],
            exposure_uncertain: false,
        },
    );
    let second_edit_bytes = toml::to_string_pretty(&HubConfig {
        port: 9002,
        public: false,
        owner_name: "EditedDuringTailscaleProbe".into(),
        ..Default::default()
    })
    .unwrap()
    .into_bytes();
    *env_r1.mutate_config_on_serve_probe_after_ready.borrow_mut() = Some(second_edit_bytes.clone());
    *env_r1.ready_ok.borrow_mut() = false;
    let mut in_r1 = Cursor::new(Vec::new());
    let mut out_r1 = Vec::new();
    let err_r1 = run_setup(
        &SetupOptions {
            yes: true,
            ..Default::default()
        },
        &env_r1,
        &mut in_r1,
        &mut out_r1,
        TTY,
    )
    .unwrap_err();
    let msg_r1 = format!("{err_r1:#}");
    assert_eq!(
        *env_r1.restore_calls.borrow(),
        vec![(true, true)],
        "config changing during rollback Tailscale check must force_public=true: {msg_r1}"
    );
    assert_eq!(
        env_r1.config_raw_bytes.borrow().as_deref(),
        Some(second_edit_bytes.as_slice()),
        "second concurrent edit must be preserved verbatim on disk"
    );
    assert!(
        msg_r1.contains("changed while rollback was checking exposure")
            && msg_r1.contains("--https=8443 off"),
        "rollback must note mid-rollback edit and report route on new port 9002: {msg_r1}"
    );

    // 2. P1-2 (b): Concurrent deletion of cryohub.toml during setup MUST fail
    //    closed (`force_public = true`)!
    let mut env_del = FakeEnv::new();
    env_del.service_installed = true;
    env_del.config.borrow_mut().public = false;
    *env_del.delete_config_externally_on_ready.borrow_mut() = true;
    *env_del.ready_ok.borrow_mut() = false;
    let mut in_del = Cursor::new(Vec::new());
    let mut out_del = Vec::new();
    assert!(run_setup(
        &SetupOptions {
            no_tailscale: true,
            yes: true,
            ..Default::default()
        },
        &env_del,
        &mut in_del,
        &mut out_del,
        TTY,
    )
    .is_err());
    assert_eq!(
        *env_del.restore_calls.borrow(),
        vec![(true, true)],
        "concurrent deletion of cryohub.toml must fail closed with force_public=true"
    );

    // 3. P2-7: A previously exclusive :443 listener becomes foreign (`Conflict`)
    //    before credential emission -> rollback MUST NOT emit blind
    //    `` `tailscale serve --https=443 off` ``!
    let mut env_fl = FakeEnv::new();
    env_fl.service_installed = true;
    env_fl.config.borrow_mut().public = false;
    env_fl.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
    let serving_443 = TailscaleServeState::AlreadyServing {
        url: "https://box.ts.net".into(),
        host: "box.ts.net".into(),
    };
    *env_fl.tailscale_state_queue.borrow_mut() = VecDeque::from([
        TailscaleServeState::Available,                       // preflight
        TailscaleServeState::Available,                       // locked pre-mutation probe
        TailscaleServeState::Available,                       // step 3 check
        TailscaleServeState::Available,                       // pre-mutate check
        serving_443,                                          // post-enable check (exclusive!)
        TailscaleServeState::Conflict("foreign :443".into()), // final pre-credential check!
        TailscaleServeState::Conflict("foreign :443".into()), // rollback check!
    ]);
    let mut in_fl = Cursor::new(Vec::new());
    let mut out_fl = Vec::new();
    let err_fl = run_setup(
        &SetupOptions {
            tailscale: true,
            yes: true,
            ..Default::default()
        },
        &env_fl,
        &mut in_fl,
        &mut out_fl,
        TTY,
    )
    .unwrap_err();
    let msg_fl = format!("{err_fl:#}");
    assert!(
        !msg_fl.contains("`tailscale serve --https=443 off`"),
        "historical exclusive :443 route turned foreign must NOT emit `--https=443 off`: {msg_fl}"
    );
    assert!(
        msg_fl.contains("ownership/exclusivity on port 443 could not be confirmed"),
        "expected downgraded non-destructive hint, got: {msg_fl}"
    );

    // 4. P2-4: ServiceRestoreOutcome::RestoredLoaded MUST emit honest WARNING
    //    (never claiming live bearer authentication was verified).
    let mut env_ld = FakeEnv::new();
    env_ld.service_installed = true;
    env_ld.restore_service_outcome = Some(crate::service::ServiceRestoreOutcome::RestoredLoaded);
    env_ld.config.borrow_mut().public = false;
    env_ld.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
    *env_ld.tailscale_state.borrow_mut() = TailscaleServeState::AlreadyServing {
        url: "https://box.ts.net".into(),
        host: "box.ts.net".into(),
    };
    *env_ld.ready_ok.borrow_mut() = false;
    let mut in_ld = Cursor::new(Vec::new());
    let mut out_ld = Vec::new();
    let err_ld = run_setup(
        &SetupOptions {
            yes: true,
            ..Default::default()
        },
        &env_ld,
        &mut in_ld,
        &mut out_ld,
        TTY,
    )
    .unwrap_err();
    let msg_ld = format!("{err_ld:#}");
    assert!(
        msg_ld.contains("WARNING:")
            && msg_ld.contains("live bearer authentication NOT verified")
            && !msg_ld.contains("verified it live"),
        "RestoredLoaded must emit honest warning: {msg_ld}"
    );

    // 5. P2-6: Strict Tailscale Serve JSON validation (whitespace keys, 0-action
    //    handlers, AcceptAppCaps metadata, empty/unrecognized TCP fields).
    for (name, bad_json) in [
        (
            "whitespace-padded Web key",
            r#"{"TCP": {"443": {"HTTPS": true}}, "Web": {"box.ts.net:443 ": {"Handlers": {"/": {"Text": "hi"}}}}}"#,
        ),
        (
            "zero-action Web handler",
            r#"{"TCP": {"8443": {"HTTPS": true}}, "Web": {"box.ts.net:8443": {"Handlers": {"/": {}}}}}"#,
        ),
        (
            "invalid AcceptAppCaps type",
            r#"{"TCP": {"443": {"HTTPS": true}}, "Web": {"box.ts.net:443": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:8765", "AcceptAppCaps": "bad"}}}}}"#,
        ),
        ("empty TCP entry", r#"{"TCP": {"8443": {}}}"#),
        (
            "unrecognized TCP field",
            r#"{"TCP": {"8443": {"FutureTunnel": "127.0.0.1:8765"}}}"#,
        ),
    ] {
        let insp =
            parse_tailscale_serve_inspection_for_bind(bad_json, "box.ts.net", "127.0.0.1", 8765);
        assert!(
            insp.exposure_uncertain,
            "case `{name}` must mark exposure_uncertain=true: {insp:?}"
        );
        assert!(
            !matches!(
                insp.state,
                TailscaleServeState::Available | TailscaleServeState::AlreadyServing { .. }
            ),
            "case `{name}` must never return Available/AlreadyServing: {insp:?}"
        );
    }
    // Supported Tailscale `AcceptAppCaps` metadata alongside valid Proxy IS accepted!
    let with_app_caps = r#"{
        "TCP": { "443": { "HTTPS": true } },
        "Web": {
            "box.ts.net:443": {
                "Handlers": {
                    "/": {
                        "Proxy": "http://127.0.0.1:8765",
                        "AcceptAppCaps": ["example.com/cap/cryo"]
                    }
                }
            }
        }
    }"#;
    let insp_caps =
        parse_tailscale_serve_inspection_for_bind(with_app_caps, "box.ts.net", "127.0.0.1", 8765);
    assert!(!insp_caps.exposure_uncertain);
    assert!(matches!(
        insp_caps.state,
        TailscaleServeState::AlreadyServing { .. }
    ));

    // 6. P3-1: Unexpected BackendState sanitizes control chars; control chars
    //    in Self.DNSName or Self.ID classify as Uncertain!
    match parse_tailscale_identity_checked(r#"{"BackendState":"Weird\u001b[31mState"}"#) {
        TailscaleIdentityLookup::Uncertain(msg) => {
            assert!(!msg.contains('\x1b'), "must sanitize BackendState: {msg:?}");
        }
        other => panic!("expected Uncertain, got {other:?}"),
    }
    assert!(matches!(
        parse_tailscale_identity_checked(
            r#"{"BackendState":"Running","Self":{"ID":"n1","DNSName":"box\u001b[31m.ts.net"}}"#
        ),
        TailscaleIdentityLookup::Uncertain(_)
    ));

    // 7. P2-5: Bounded non-blocking regular-file config reader rejects FIFOs
    //    and symlinks immediately without hanging!
    #[cfg(unix)]
    {
        let tmp = tempfile::tempdir().unwrap();
        let fifo = tmp.path().join("cryohub.toml");
        let c_fifo = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
        assert!(
            env::read_regular_config_file_bounded(&fifo, "cryohub.toml").is_err(),
            "FIFO config file must be rejected without hanging"
        );
        let real = tmp.path().join("real.toml");
        std::fs::write(&real, b"public = true\n").unwrap();
        let link = tmp.path().join("link.toml");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(
            env::read_regular_config_file_bounded(&link, "cryohub.toml").is_err(),
            "symlinked config file must be rejected"
        );
    }
}

#[test]
fn round15_setup_open_rollback_boundaries_receipts_bounded_reads_host_syntax_and_profile_switch() {
    let _env_lock = crate::test_support::EnvVarGuard::hold();

    // 1. P1-3a: External edit arriving DURING voice-config cleanup MUST be
    //    detected before writing cryohub.toml, preserved untouched, and force
    //    authenticated service restoration (`force_public = true`).
    {
        let mut env = FakeEnv::new();
        env.service_installed = true;
        env.config.borrow_mut().public = false;
        *env.ready_ok.borrow_mut() = false;
        let ext_cfg = b"host = \"127.0.0.1\"\nport = 9123\npublic = false\n# voice-window edit\n";
        *env.mutate_config_on_voice_remove.borrow_mut() = Some(ext_cfg.to_vec());
        // Interactive: accept agent, choose yes to voice, supply API key.
        let mut input = Cursor::new(b"\ny\nsecret-voice-key\n".to_vec());
        let mut output = Vec::new();
        let err =
            run_setup(&SetupOptions::default(), &env, &mut input, &mut output, TTY).unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("cryohub.toml changed while rollback was checking exposure"),
            "edit during voice cleanup must be caught before config write: {msg}"
        );
        assert_eq!(
            env.restore_calls.borrow().as_slice(),
            &[(true, true)],
            "edit during voice cleanup MUST force force_public=true"
        );
        assert_eq!(
            env.config_raw_bytes.borrow().as_deref(),
            Some(ext_cfg.as_slice()),
            "external edit during voice cleanup must NOT be overwritten"
        );
    }

    // 2. P1-3b: Open-mode `write_config_bytes` failure MUST escalate into
    //    authenticated service restoration (`force_public = true`), NEVER `false`.
    {
        let mut env = FakeEnv::new();
        env.service_installed = true;
        env.config.borrow_mut().public = false;
        *env.ready_ok.borrow_mut() = false;
        *env.fail_write_config_bytes.borrow_mut() = true;
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let err = run_setup(
            &SetupOptions {
                no_tailscale: true,
                yes: true,
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("could not restore previous cryohub.toml")
                && msg.contains("enforcing bearer authentication"),
            "failed open config write must force authenticated restore: {msg}"
        );
        assert_eq!(
            env.restore_calls.borrow().as_slice(),
            &[(true, true)],
            "failed open-mode config write MUST call restore_service(..., true)"
        );
    }

    // 3. P1-3c: Concurrent edit landing AFTER `write_config_bytes` and
    //    IMMEDIATELY before `restore_service` (activation boundary) MUST be
    //    caught, preserved untouched, and force `restore_service(..., true)`.
    {
        let mut env = FakeEnv::new();
        env.service_installed = true;
        env.config.borrow_mut().public = false;
        *env.ready_ok.borrow_mut() = false;
        let late_edit = b"host = \"127.0.0.1\"\nport = 9444\npublic = false\n# post-write race\n";
        *env.mutate_config_after_write_config_bytes.borrow_mut() = Some(late_edit.to_vec());
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let err = run_setup(
            &SetupOptions {
                no_tailscale: true,
                yes: true,
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("immediately before service activation"),
            "activation-boundary revalidation must catch post-write edit: {msg}"
        );
        assert_eq!(
            env.restore_calls.borrow().as_slice(),
            &[(true, true)],
            "post-write edit before activation MUST force force_public=true"
        );
        assert_eq!(
            env.config_raw_bytes.borrow().as_deref(),
            Some(late_edit.as_slice()),
            "late external edit must be preserved on disk"
        );
    }

    // 4. P1-1: Post-publication partial install failure retains receipt into
    //    rollback; second install failure updates receipt (or clears stale
    //    receipt when none is attached).
    #[cfg(all(unix, any(target_os = "macos", target_os = "linux")))]
    {
        let r1 = crate::service::ServiceInstallReceipt {
            unit_path: Some(PathBuf::from("/tmp/u.service")),
            file_id: Some((1, 101)),
            ..Default::default()
        };
        let r2 = crate::service::ServiceInstallReceipt {
            unit_path: Some(PathBuf::from("/tmp/u.service")),
            file_id: Some((1, 202)),
            ..Default::default()
        };

        // 4a. First install fails post-publication with partial receipt `r1`.
        let env_p1 = FakeEnv::new();
        env_p1
            .install_results_queue
            .borrow_mut()
            .push_back(Err(anyhow::Error::new(
                crate::service::ServiceInstallPartialError {
                    receipt: r1.clone(),
                    source: anyhow::anyhow!("systemctl enable failed"),
                },
            )));
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let _ = run_setup(
            &SetupOptions {
                no_tailscale: true,
                yes: true,
                ..Default::default()
            },
            &env_p1,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap_err();
        assert_eq!(
            env_p1.restore_receipts.borrow().as_slice(),
            &[Some(r1.clone())],
            "partial install failure MUST pass its staged receipt to rollback"
        );

        // 4b. First install succeeds (`r1`), second install (after Tailscale
        //     public_hosts update) fails with partial receipt `r2` -> rollback
        //     MUST receive `r2` (NOT stale `r1`).
        let mut env_p2 = FakeEnv::new();
        env_p2.tailscale_id = Some(ts_id("n1", "box.ts.net"));
        *env_p2.tailscale_state.borrow_mut() = TailscaleServeState::AlreadyServing {
            url: "https://box.ts.net".into(),
            host: "box.ts.net".into(),
        };
        env_p2
            .install_results_queue
            .borrow_mut()
            .push_back(Ok(r1.clone()));
        env_p2
            .install_results_queue
            .borrow_mut()
            .push_back(Err(anyhow::Error::new(
                crate::service::ServiceInstallPartialError {
                    receipt: r2.clone(),
                    source: anyhow::anyhow!("second install activation failed"),
                },
            )));
        let mut in2 = Cursor::new(Vec::new());
        let mut out2 = Vec::new();
        let _ = run_setup(
            &SetupOptions {
                yes: true,
                ..Default::default()
            },
            &env_p2,
            &mut in2,
            &mut out2,
            TTY,
        )
        .unwrap_err();
        assert_eq!(
            env_p2.restore_receipts.borrow().as_slice(),
            &[Some(r2)],
            "second install partial failure MUST replace first receipt with r2"
        );

        // 4c. First install succeeds (`r1`), second install fails non-cleanly
        //     WITHOUT a receipt -> rollback MUST receive `None` (NOT stale `r1`).
        let mut env_p3 = FakeEnv::new();
        env_p3.tailscale_id = Some(ts_id("n1", "box.ts.net"));
        *env_p3.tailscale_state.borrow_mut() = TailscaleServeState::AlreadyServing {
            url: "https://box.ts.net".into(),
            host: "box.ts.net".into(),
        };
        env_p3.install_results_queue.borrow_mut().push_back(Ok(r1));
        env_p3
            .install_results_queue
            .borrow_mut()
            .push_back(Err(anyhow::anyhow!("opaque non-clean failure")));
        let mut in3 = Cursor::new(Vec::new());
        let mut out3 = Vec::new();
        let _ = run_setup(
            &SetupOptions {
                yes: true,
                ..Default::default()
            },
            &env_p3,
            &mut in3,
            &mut out3,
            TTY,
        )
        .unwrap_err();
        assert_eq!(
            env_p3.restore_receipts.borrow().as_slice(),
            &[None],
            "non-clean failure without receipt MUST clear stale first receipt"
        );
    }

    // 5. P2-4: Strict Serve host-key syntax validation rejects malformed hosts
    //    (`host/path:8443`, `bad:extra:8443`, `-bad.ts.net:8443`, `bad..ts.net:8443`,
    //    `[not-ipv6]:8443`) as Unknown + exposure_uncertain=true, while accepting
    //    valid bracketed IPv6 and IPv4 keys.
    for (name, bad_json) in [
        (
            "host with slash path",
            r#"{"TCP": {"8443": {"HTTPS": true}}, "Web": {"host/path:8443": {"Handlers": {"/": {"Text": "hi"}}}}}"#,
        ),
        (
            "host with extra colon",
            r#"{"TCP": {"8443": {"HTTPS": true}}, "Web": {"bad:extra:8443": {"Handlers": {"/": {"Text": "hi"}}}}}"#,
        ),
        (
            "leading hyphen DNS label",
            r#"{"TCP": {"8443": {"HTTPS": true}}, "Web": {"-bad.ts.net:8443": {"Handlers": {"/": {"Text": "hi"}}}}}"#,
        ),
        (
            "empty DNS label (double dot)",
            r#"{"TCP": {"8443": {"HTTPS": true}}, "Web": {"bad..ts.net:8443": {"Handlers": {"/": {"Text": "hi"}}}}}"#,
        ),
        (
            "malformed bracketed IPv6",
            r#"{"TCP": {"8443": {"HTTPS": true}}, "Web": {"[not-ipv6]:8443": {"Handlers": {"/": {"Text": "hi"}}}}}"#,
        ),
        (
            "malformed AllowFunnel host",
            r#"{"AllowFunnel": {"host/path:8443": false}}"#,
        ),
    ] {
        let insp =
            parse_tailscale_serve_inspection_for_bind(bad_json, "box.ts.net", "127.0.0.1", 8765);
        assert!(
            insp.exposure_uncertain,
            "malformed host case `{name}` must set exposure_uncertain=true: {insp:?}"
        );
        assert!(
            matches!(insp.state, TailscaleServeState::Unknown(_)),
            "malformed host case `{name}` must return Unknown (never Available): {insp:?}"
        );
    }
    let valid_v6_v4 = r#"{
        "TCP": { "8443": { "HTTPS": true }, "8444": { "HTTPS": true } },
        "Web": {
            "[fd7a:115c:a1e0::1]:8443": { "Handlers": { "/": { "Text": "v6" } } },
            "100.64.0.1:8444": { "Handlers": { "/": { "Text": "v4" } } }
        }
    }"#;
    let insp_valid =
        parse_tailscale_serve_inspection_for_bind(valid_v6_v4, "box.ts.net", "127.0.0.1", 8765);
    assert!(
        !insp_valid.exposure_uncertain && matches!(insp_valid.state, TailscaleServeState::Available),
        "valid bracketed IPv6 and IPv4 listeners on other ports should parse cleanly: {insp_valid:?}"
    );

    // 6. P2-5: Pre-activation profile switch AFTER an `AlreadyServing`
    //    preflight MUST invalidate historical exclusivity so rollback NEVER
    //    emits bare `--https=443 off` against the wrong Tailscale profile!
    {
        let mut env_sw = FakeEnv::new();
        env_sw.service_installed = true;
        env_sw.config.borrow_mut().public = false;
        // 1) preflight sees profile A; 2) locked probe sees profile B; 3) post-preflight check sees profile B (aborts!); 4) rollback sees profile B.
        env_sw
            .tailscale_id_queue
            .borrow_mut()
            .push_back(Some(ts_id("node-a", "box-a.ts.net")));
        env_sw
            .tailscale_id_queue
            .borrow_mut()
            .push_back(Some(ts_id("node-b", "box-b.ts.net")));
        env_sw
            .tailscale_id_queue
            .borrow_mut()
            .push_back(Some(ts_id("node-b", "box-b.ts.net")));
        env_sw.tailscale_id = Some(ts_id("node-b", "box-b.ts.net"));
        // Preflight returns exclusive AlreadyServing on box-a.ts.net:443; locked probe returns Available on box-b.
        env_sw
            .tailscale_state_queue
            .borrow_mut()
            .push_back(TailscaleServeState::AlreadyServing {
                url: "https://box-a.ts.net".into(),
                host: "box-a.ts.net".into(),
            });
        env_sw
            .tailscale_state_queue
            .borrow_mut()
            .push_back(TailscaleServeState::Available);
        let mut in_sw = Cursor::new(Vec::new());
        let mut out_sw = Vec::new();
        let err_sw = run_setup(
            &SetupOptions {
                tailscale: true,
                yes: true,
                ..Default::default()
            },
            &env_sw,
            &mut in_sw,
            &mut out_sw,
            TTY,
        )
        .unwrap_err();
        let msg_sw = format!("{err_sw:#}");
        assert!(
            msg_sw.contains("Active Tailscale profile changed after preflight"),
            "expected preflight profile-change abort, got: {msg_sw}"
        );
        assert!(
            !msg_sw.contains("`tailscale serve --https=443 off`"),
            "profile switch after AlreadyServing preflight must NEVER emit whole-port `--https=443 off`: {msg_sw}"
        );
        assert!(
            msg_sw.contains("ownership/exclusivity on port 443 could not be confirmed"),
            "expected downgraded non-destructive hint on profile switch, got: {msg_sw}"
        );
    }

    // 7. P2-3: Oversized (>1 MiB) config files and FIFOs are rejected across
    //    RealSetupEnv::load_config / load_voice_config, AND RealSetupEnv voice
    //    cleanup refuses removal when the file was replaced!
    #[cfg(unix)]
    {
        drop(_env_lock);
        let tmp = tempfile::tempdir().unwrap();
        let cfg_root = tmp.path().join("xdg");
        let cryo_dir = cfg_root.join("cryo");
        std::fs::create_dir_all(&cryo_dir).unwrap();
        let _guard = crate::test_support::EnvVarGuard::set_path("XDG_CONFIG_HOME", &cfg_root);

        let real_env = RealSetupEnv {
            service_label: "hub",
        };

        // 7a. Oversized (> 1 MiB) cryohub.toml and cryohub-voice.toml rejected.
        let oversized = vec![b'#'; (1024 * 1024) + 16];
        let hub_cfg_path = cryo_dir.join("cryohub.toml");
        let voice_cfg_path = cryo_dir.join("cryohub-voice.toml");
        std::fs::write(&hub_cfg_path, &oversized).unwrap();
        std::fs::write(&voice_cfg_path, &oversized).unwrap();
        assert!(
            real_env.load_config().is_err(),
            "oversized cryohub.toml must be rejected by RealSetupEnv::load_config"
        );
        assert!(
            real_env.load_voice_config().is_err(),
            "oversized cryohub-voice.toml must be rejected by RealSetupEnv::load_voice_config"
        );
        std::fs::remove_file(&hub_cfg_path).unwrap();
        std::fs::remove_file(&voice_cfg_path).unwrap();

        // 7b. FIFO at cryohub.toml and cryohub-voice.toml rejected without hanging.
        let c_hub = std::ffi::CString::new(hub_cfg_path.to_str().unwrap()).unwrap();
        let c_voice = std::ffi::CString::new(voice_cfg_path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_hub.as_ptr(), 0o600) }, 0);
        assert_eq!(unsafe { libc::mkfifo(c_voice.as_ptr(), 0o600) }, 0);
        assert!(real_env.load_config().is_err());
        assert!(real_env.load_voice_config().is_err());
        std::fs::remove_file(&hub_cfg_path).unwrap();
        std::fs::remove_file(&voice_cfg_path).unwrap();

        // 7c. RealSetupEnv::remove_voice_config_if_unchanged refuses deletion
        //     after external modification, and removes when exact bytes match.
        let created_bytes = b"provider = \"doubao\"\n";
        std::fs::write(&voice_cfg_path, created_bytes).unwrap();
        // External edit replaces file with new content -> must NOT delete!
        std::fs::write(&voice_cfg_path, b"provider = \"doubao\"\n# user edit\n").unwrap();
        assert!(
            !real_env
                .remove_voice_config_if_unchanged(created_bytes)
                .unwrap(),
            "modified voice config must NOT be removed"
        );
        assert!(voice_cfg_path.exists());
        // Matching bytes -> deletes cleanly.
        assert!(real_env
            .remove_voice_config_if_unchanged(b"provider = \"doubao\"\n# user edit\n")
            .unwrap());
        assert!(!voice_cfg_path.exists());
    }
}

#[test]
fn round16_setup_tx_receipt_revert_remove_fail_interactive_switch_numeric_hosts_and_bounds() {
    let _env_lock = crate::test_support::EnvVarGuard::set_paths(&[]);

    // 1. P1-1: Clean second-install revert carrying a new reverted inode
    //    receipt (`ServiceInstallCleanError(ServiceInstallPartialError { receipt })`)
    //    MUST pass `r_first` into the second install AND update rollback's
    //    `created_service_receipt` to `r_reverted`!
    #[cfg(all(unix, any(target_os = "macos", target_os = "linux")))]
    {
        let mut env = FakeEnv::new();
        env.config_existed_before = false;
        env.service_installed = false;
        env.tailscale_id = Some(ts_id("node-rev", "box-rev.ts.net"));
        *env.tailscale_state.borrow_mut() = TailscaleServeState::AlreadyServing {
            url: "https://box-rev.ts.net".into(),
            host: "box-rev.ts.net".into(),
        };
        let r_first = crate::service::ServiceInstallReceipt {
            unit_path: Some(PathBuf::from("/tmp/com.cryo.hub.rev.service")),
            file_id: Some((1, 1001)),
            ..Default::default()
        };
        let r_reverted = crate::service::ServiceInstallReceipt {
            unit_path: Some(PathBuf::from("/tmp/com.cryo.hub.rev.service")),
            file_id: Some((1, 1002)),
            ..Default::default()
        };
        env.install_results_queue
            .borrow_mut()
            .push_back(Ok(r_first.clone()));
        env.install_results_queue
            .borrow_mut()
            .push_back(Err(anyhow::Error::new(
                crate::service::ServiceInstallCleanError(anyhow::Error::new(
                    crate::service::ServiceInstallPartialError {
                        receipt: r_reverted.clone(),
                        source: anyhow::anyhow!("clean pre-activation revert to new inode"),
                    },
                )),
            )));
        let mut inp = Cursor::new(Vec::new());
        let mut out = Vec::new();
        assert!(run_setup(
            &SetupOptions {
                tailscale: true,
                yes: true,
                ..Default::default()
            },
            &env,
            &mut inp,
            &mut out,
            TTY,
        )
        .is_err());
        let expected_args = env.install_expected_args.borrow();
        assert_eq!(expected_args.len(), 2);
        assert_eq!(expected_args[0], (false, None));
        assert_eq!(expected_args[1], (false, Some(r_first)));
        assert_eq!(
            *env.restore_receipts.borrow(),
            vec![Some(r_reverted)],
            "clean second-install revert MUST update rollback receipt to reverted inode"
        );
    }

    // 2a. P1-3: First-time open rollback where `remove_config()` fails MUST
    //     escalate to authenticated containment (`force_public = true`)!
    {
        let mut env = FakeEnv::new();
        env.config_existed_before = false;
        env.service_installed = false;
        *env.fail_remove_config.borrow_mut() = true;
        *env.ready_ok.borrow_mut() = false;
        let mut inp = Cursor::new(Vec::new());
        let mut out = Vec::new();
        let err = run_setup(
            &SetupOptions {
                no_tailscale: true,
                yes: true,
                ..Default::default()
            },
            &env,
            &mut inp,
            &mut out,
            TTY,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("could not remove newly created cryohub.toml"),
            "expected failed remove_config diagnostic, got: {err:#}"
        );
        assert_eq!(
            *env.restore_calls.borrow(),
            vec![(false, true)],
            "failed remove_config during open rollback MUST escalate to force_public=true"
        );
    }

    // 2b. P1-3: Safe open-mode rollback MUST pass `OpenRestoreConfigExpectation`
    //     carrying exact original `cryohub.toml` bytes to `restore_service(..., false, Some(...))`!
    {
        let mut env = FakeEnv::new();
        env.service_installed = true;
        let orig_open = b"public = false\nport = 8765\n";
        env.config.borrow_mut().public = false;
        *env.config_raw_bytes.borrow_mut() = Some(orig_open.to_vec());
        *env.ready_ok.borrow_mut() = false;
        let mut inp = Cursor::new(Vec::new());
        let mut out = Vec::new();
        assert!(run_setup(
            &SetupOptions {
                no_tailscale: true,
                yes: true,
                ..Default::default()
            },
            &env,
            &mut inp,
            &mut out,
            TTY,
        )
        .is_err());
        assert_eq!(*env.restore_calls.borrow(), vec![(true, false)]);
        assert_eq!(
            *env.restore_open_config_expectations.borrow(),
            vec![Some(Some(orig_open.to_vec()))],
            "open-mode restore MUST receive exact expected cryohub.toml bytes for activation-boundary check"
        );
    }

    // 3. P2-4: Invalid/ambiguous numeric Serve hosts MUST return `Unknown` and
    //    `exposure_uncertain = true`!
    for bad_host in [
        "999.999.999.999:8443",
        "127.0.0.01:8443",
        "0x7f000001:8443",
        "2130706433:8443",
        "0177.0.0.1:8443",
    ] {
        let json = format!(
            r#"{{ "Web": {{ "{bad_host}": {{ "Handlers": {{ "/": {{ "Text": "other" }} }} }} }} }}"#
        );
        let insp =
            parse_tailscale_serve_inspection_for_bind(&json, "box.ts.net", "127.0.0.1", 8765);
        assert!(
            insp.exposure_uncertain && matches!(insp.state, TailscaleServeState::Unknown(_)),
            "invalid/ambiguous numeric Serve host `{bad_host}` must produce Unknown + exposure_uncertain=true, got: {insp:?}"
        );
    }

    // 4a. P2-5: Interactive preflight `AlreadyServing` on profile A followed by
    //     profile switch to profile B before the locked probe MUST invalidate
    //     historical exclusivity so rollback NEVER emits bare `--https=443 off`!
    {
        let mut env = FakeEnv::new();
        env.service_installed = true;
        env.config.borrow_mut().public = false;
        // 1) interactive preflight sees profile A (AlreadyServing);
        // 2) locked pre-mutation probe sees profile B (Available) -> invalidates A's route!
        // 3) post-service check / rollback sees profile B.
        env.tailscale_id_queue
            .borrow_mut()
            .push_back(Some(ts_id("node-a", "box-a.ts.net")));
        env.tailscale_id_queue
            .borrow_mut()
            .push_back(Some(ts_id("node-b", "box-b.ts.net")));
        env.tailscale_id = Some(ts_id("node-b", "box-b.ts.net"));
        env.tailscale_state_queue
            .borrow_mut()
            .push_back(TailscaleServeState::AlreadyServing {
                url: "https://box-a.ts.net".into(),
                host: "box-a.ts.net".into(),
            });
        env.tailscale_state_queue
            .borrow_mut()
            .push_back(TailscaleServeState::Available);
        *env.ready_ok.borrow_mut() = false;
        // Interactive prompts: default agent (Enter) + voice agent skip (Enter).
        let mut inp = Cursor::new(b"\n\n".to_vec());
        let mut out = Vec::new();
        let err = run_setup(
            &SetupOptions {
                tailscale: false,
                yes: false,
                ..Default::default()
            },
            &env,
            &mut inp,
            &mut out,
            TTY,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            !msg.contains("`tailscale serve --https=443 off`"),
            "interactive AlreadyServing preflight followed by profile switch MUST NOT emit bare `--https=443 off`: {msg}"
        );
        assert!(
            msg.contains("ownership/exclusivity on port 443 could not be confirmed"),
            "expected downgraded non-destructive hint on interactive profile switch: {msg}"
        );
    }

    // 4b. P2-5: Secondary rollback inspections MUST NOT allow an earlier read's
    //     exclusive confirmation to override a later `Conflict` read!
    {
        let mut env = FakeEnv::new();
        env.service_installed = true;
        env.config.borrow_mut().public = false;
        env.config.borrow_mut().port = 8765;
        env.tailscale_id = Some(ts_id("node-c", "box-c.ts.net"));
        // Sequence:
        // 1) explicit preflight (port 9000): Available
        // 2) locked pre-mutation probe (prev 8765, req 9000): Available, Available
        // 3) post-service check (port 9000): Available
        // 4) pre-enable check (port 9000): Available -> attempts `tailscale serve --bg 9000`
        //    (fails on cancel_on_tailscale_enable -> triggers rollback with serve_attempted_by_us=true!)
        // 5) rollback read 1 (target 9000): AlreadyServing exclusive on :443
        // 6) rollback read 2 (prev 8765): Conflict (no confirmed exclusive route!)
        env.cancel_on_tailscale_enable = true;
        for _ in 0..5 {
            env.tailscale_state_queue
                .borrow_mut()
                .push_back(TailscaleServeState::Available);
        }
        env.tailscale_state_queue
            .borrow_mut()
            .push_back(TailscaleServeState::AlreadyServing {
                url: "https://box-c.ts.net".into(),
                host: "box-c.ts.net".into(),
            });
        env.tailscale_state_queue
            .borrow_mut()
            .push_back(TailscaleServeState::Conflict(
                "concurrent service took over :443".into(),
            ));
        let mut inp = Cursor::new(Vec::new());
        let mut out = Vec::new();
        let err = run_setup(
            &SetupOptions {
                tailscale: true,
                yes: true,
                port: Some(9000),
                ..Default::default()
            },
            &env,
            &mut inp,
            &mut out,
            TTY,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            !msg.contains("`tailscale serve --https=443 off`"),
            "later Conflict during secondary rollback inspection MUST NOT be masked by earlier read: {msg}"
        );
        assert!(
            msg.contains("ownership/exclusivity on port 443 could not be confirmed"),
            "expected downgraded non-destructive hint when second rollback read returns Conflict: {msg}"
        );
    }

    // 4c. P2-5: Post-disk-drift secondary inspection where Tailscale profile
    //     switches from profile A to profile B MUST invalidate exclusivity!
    {
        let mut env = FakeEnv::new();
        env.service_installed = true;
        env.config.borrow_mut().public = false;
        env.config.borrow_mut().port = 8765;
        // 1) preflight: profile A (AlreadyServing on :443)
        // 2) locked probe: profile A (AlreadyServing on :443)
        // 3) verify_hub_ready fails -> rollback starts;
        // 4) rollback branch 598 checks profile: profile A;
        // 5) voice cleanup hook mutates cryohub.toml to port 9123 -> triggers disk_changed_during_rollback;
        // 6) post-disk-drift identity check returns profile B (different profile!)
        env.tailscale_id_queue
            .borrow_mut()
            .push_back(Some(ts_id("node-a", "box-a.ts.net")));
        env.tailscale_id_queue
            .borrow_mut()
            .push_back(Some(ts_id("node-a", "box-a.ts.net")));
        env.tailscale_id_queue
            .borrow_mut()
            .push_back(Some(ts_id("node-a", "box-a.ts.net")));
        env.tailscale_id = Some(ts_id("node-b", "box-b.ts.net"));
        *env.tailscale_state.borrow_mut() = TailscaleServeState::AlreadyServing {
            url: "https://box-a.ts.net".into(),
            host: "box-a.ts.net".into(),
        };
        env.voice_exists = false;
        *env.mutate_config_on_voice_remove.borrow_mut() =
            Some(b"public = false\nport = 9123\n".to_vec());
        *env.ready_ok.borrow_mut() = false;
        // Interactive prompts: default agent (Enter), configure voice = yes (y), secret line (sk-test).
        let mut inp = Cursor::new(b"\ny\nsk-test-key\n".to_vec());
        let mut out = Vec::new();
        let err = run_setup(
            &SetupOptions {
                tailscale: true,
                yes: false,
                ..Default::default()
            },
            &env,
            &mut inp,
            &mut out,
            TTY,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            !msg.contains("`tailscale serve --https=443 off`"),
            "profile switch during post-disk-drift secondary inspection MUST NOT emit bare `--https=443 off`: {msg}"
        );
        assert!(
            msg.contains("ownership/exclusivity on port 443 could not be confirmed"),
            "expected downgraded non-destructive hint on post-disk-drift profile switch: {msg}"
        );
    }

    // 5 & 6. P2-8 (serialized config write bounds preserving previous files) +
    //        P2-9 (bounded, non-blocking regular-file token store reads)!
    #[cfg(unix)]
    {
        drop(_env_lock);
        let tmp = tempfile::tempdir().unwrap();
        let cfg_root = tmp.path().join("xdg");
        let cryo_dir = cfg_root.join("cryo");
        std::fs::create_dir_all(&cryo_dir).unwrap();
        let _guard = crate::test_support::EnvVarGuard::set_path("XDG_CONFIG_HOME", &cfg_root);

        let real_env = RealSetupEnv {
            service_label: "hub",
        };

        // 5a. P2-8: Oversized HubConfig serialized write rejected before writing,
        //     preserving existing `cryohub.toml` untouched!
        let hub_cfg_path = cryo_dir.join("cryohub.toml");
        let prev_hub = b"public = true\nport = 8765\n";
        std::fs::write(&hub_cfg_path, prev_hub).unwrap();
        let huge_hub = HubConfig {
            public_hosts: (0..20_000)
                .map(|i| format!("host-{i:05}-padding-padding-padding-padding-padding.example.com"))
                .collect(),
            ..Default::default()
        };
        assert!(
            crate::hub::config::save_config_returning_bytes(&huge_hub).is_err(),
            "oversized serialized cryohub.toml must be rejected before writing"
        );
        assert_eq!(
            std::fs::read(&hub_cfg_path).unwrap(),
            prev_hub,
            "previous cryohub.toml must remain untouched when oversized write is rejected"
        );
        let huge_raw = vec![b'#'; (1024 * 1024) + 64];
        assert!(
            real_env.write_config_bytes(&huge_raw).is_err(),
            "oversized raw write_config_bytes must be rejected before writing"
        );
        assert_eq!(std::fs::read(&hub_cfg_path).unwrap(), prev_hub);

        // 5b. P2-8: Oversized VoiceConfig serialized write rejected in BOTH
        //     `save_voice_config_at` AND `create_voice_config_exclusive_at`!
        let voice_cfg_path = cryo_dir.join("cryohub-voice.toml");
        let prev_voice = b"provider = \"doubao\"\n";
        std::fs::write(&voice_cfg_path, prev_voice).unwrap();
        let huge_voice = crate::hub::voice::config::VoiceConfig {
            provider: "doubao".into(),
            doubao: Some(crate::hub::voice::config::DoubaoVoiceConfig::with_api_key(
                "x".repeat((1024 * 1024) + 64),
            )),
            ..Default::default()
        };
        assert!(
            crate::hub::voice::config::save_voice_config_at(&voice_cfg_path, &huge_voice).is_err(),
            "oversized save_voice_config_at must be rejected before writing"
        );
        assert_eq!(
            std::fs::read(&voice_cfg_path).unwrap(),
            prev_voice,
            "previous cryohub-voice.toml must remain untouched on oversized save"
        );
        let new_voice_path = cryo_dir.join("cryohub-voice-new.toml");
        assert!(
            crate::hub::voice::config::create_voice_config_exclusive_at(
                &new_voice_path,
                &huge_voice
            )
            .is_err(),
            "oversized create_voice_config_exclusive_at must be rejected before writing"
        );
        assert!(!new_voice_path.exists());

        // 6a. P2-9: FIFO at `cryohub-tokens.json` rejected immediately without hanging!
        let tokens_path = crate::hub::tokens::default_tokens_path();
        if let Some(parent) = tokens_path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let c_tok = std::ffi::CString::new(tokens_path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_tok.as_ptr(), 0o600) }, 0);
        assert!(
            crate::hub::tokens::load_tokens(&tokens_path).is_err(),
            "FIFO at cryohub-tokens.json must be rejected by load_tokens without hanging"
        );
        assert!(
            crate::hub::auth::AuthCtx::load(&tokens_path).is_err(),
            "FIFO at cryohub-tokens.json must be rejected by AuthCtx::load without hanging"
        );
        assert!(
            real_env.ensure_owner_token().is_err(),
            "FIFO at cryohub-tokens.json must be rejected by RealSetupEnv::ensure_owner_token without hanging"
        );
        std::fs::remove_file(&tokens_path).unwrap();

        // 6b. P2-9: Oversized (> 1 MiB) `cryohub-tokens.json` rejected by all readers!
        std::fs::write(&tokens_path, &huge_raw).unwrap();
        assert!(crate::hub::tokens::load_tokens(&tokens_path).is_err());
        assert!(crate::hub::auth::AuthCtx::load(&tokens_path).is_err());
        assert!(real_env.ensure_owner_token().is_err());
        std::fs::remove_file(&tokens_path).unwrap();

        // 6c. Positive control: normal `ensure_owner_token` creates & reloads cleanly.
        let tok = real_env.ensure_owner_token().unwrap();
        assert!(!tok.is_empty());
        assert_eq!(real_env.ensure_owner_token().unwrap(), tok);
    }
}

#[test]
fn round17_setup_historical_listener_reinspect_live_auth_fail_closed_and_token_revocation_headroom()
{
    // 1. P2-5: Historical `AlreadyServing` observed prior to abort (with
    //    `serve_attempted_by_us = false`), SAME Tailscale profile during
    //    rollback, but live listener concurrently changed to `Conflict` ->
    //    rollback MUST re-inspect live listener state and NEVER emit bare
    //    `tailscale serve --https=443 off`!
    {
        let _env_lock = crate::test_support::EnvVarGuard::set_paths(&[]);
        let mut env = FakeEnv::new();
        env.service_installed = true;
        env.config.borrow_mut().public = false;
        env.tailscale_id = Some(ts_id("node-same", "box-same.ts.net"));
        // 1) explicit preflight: AlreadyServing
        // 2) locked pre-mutation probe: AlreadyServing
        // 3) verify_hub_ready fails -> rollback runs with serve_attempted_by_us=false;
        // 4) rollback fresh listener re-inspection returns Conflict (concurrent takeover)!
        env.tailscale_state_queue
            .borrow_mut()
            .push_back(TailscaleServeState::AlreadyServing {
                url: "https://box-same.ts.net".into(),
                host: "box-same.ts.net".into(),
            });
        env.tailscale_state_queue
            .borrow_mut()
            .push_back(TailscaleServeState::AlreadyServing {
                url: "https://box-same.ts.net".into(),
                host: "box-same.ts.net".into(),
            });
        *env.tailscale_state.borrow_mut() =
            TailscaleServeState::Conflict("another service took over :443".into());
        *env.ready_ok.borrow_mut() = false;
        let mut inp = Cursor::new(Vec::new());
        let mut out = Vec::new();
        let err = run_setup(
            &SetupOptions {
                tailscale: true,
                yes: true,
                ..Default::default()
            },
            &env,
            &mut inp,
            &mut out,
            TTY,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            !msg.contains("`tailscale serve --https=443 off`"),
            "same-profile rollback MUST re-inspect live listener and never emit stale `--https=443 off`: {msg}"
        );
        assert!(
            msg.contains("ownership/exclusivity on port 443 could not be confirmed"),
            "expected downgraded non-destructive hint on live Conflict: {msg}"
        );
    }

    // 2. P1-3 & P3-2: Live `AuthCtx` fails closed immediately when the token
    //    store is replaced with valid-JSON >1 MiB, a symlink, or a FIFO, and
    //    automatically resumes authentication once a valid store returns!
    #[cfg(unix)]
    {
        let tmp = tempfile::tempdir().unwrap();
        let tokens_path = tmp.path().join("cryohub-tokens.json");
        let mut tf = crate::hub::tokens::TokenFile::default();
        let owner = tf.ensure_owner().unwrap();
        let inv = tf.create_invite("guest", vec!["c1".into()]).unwrap();
        crate::hub::tokens::save_tokens(&tokens_path, &tf).unwrap();

        let ctx = crate::hub::auth::AuthCtx::load(&tokens_path).unwrap();
        assert_eq!(ctx.resolve(&owner), Some(crate::hub::tokens::Role::Owner));
        assert!(ctx.resolve(&inv.token).is_some());
        assert!(ctx.owner_generation().is_some());
        assert!(ctx.setup_challenge_proof(1234, "/", "nonce").is_some());

        // 2a. Replace with VALID JSON exceeding MAX_CONFIG_FILE_BYTES (proving
        //     the size guard itself rejects valid JSON and live AuthCtx fails closed!).
        let pad_len = (crate::persistence::MAX_CONFIG_FILE_BYTES as usize) + 128;
        let valid_oversized_json = format!(
            "{{\"owner\":\"{owner}\",\"invites\":[],\"padding\":\"{}\"}}",
            "a".repeat(pad_len)
        );
        assert!(serde_json::from_str::<serde_json::Value>(&valid_oversized_json).is_ok());
        assert!(valid_oversized_json.len() as u64 > crate::persistence::MAX_CONFIG_FILE_BYTES);
        let over_tmp = tmp.path().join("oversized.json");
        std::fs::write(&over_tmp, &valid_oversized_json).unwrap();
        std::fs::rename(&over_tmp, &tokens_path).unwrap();
        assert!(
            crate::hub::tokens::load_tokens(&tokens_path).is_err(),
            "valid JSON > 1 MiB must be rejected by size limit"
        );
        assert_eq!(
            ctx.resolve(&owner),
            None,
            "live AuthCtx MUST fail closed for owner token after oversized replacement"
        );
        assert_eq!(
            ctx.resolve(&inv.token),
            None,
            "live AuthCtx MUST fail closed for invite token after oversized replacement"
        );
        assert_eq!(ctx.owner_generation(), None);
        assert_eq!(ctx.setup_challenge_proof(1234, "/", "nonce"), None);
        assert!(matches!(
            ctx.mutate(|s| s.ensure_owner()),
            Err(crate::hub::auth::MutateError::Persist(_))
        ));

        // 2b. Replace with symlink to a valid token file -> still fails closed!
        let decoy_tokens = tmp.path().join("decoy-tokens.json");
        crate::hub::tokens::save_tokens(&decoy_tokens, &tf).unwrap();
        std::fs::remove_file(&tokens_path).unwrap();
        std::os::unix::fs::symlink(&decoy_tokens, &tokens_path).unwrap();
        assert_eq!(ctx.resolve(&owner), None);
        assert_eq!(ctx.setup_challenge_proof(1234, "/", "nonce"), None);

        // 2c. Replace with FIFO -> fails closed without blocking!
        std::fs::remove_file(&tokens_path).unwrap();
        let c_tok = std::ffi::CString::new(tokens_path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_tok.as_ptr(), 0o600) }, 0);
        assert_eq!(ctx.resolve(&owner), None);

        // 2d. Restore valid regular token store -> live AuthCtx recovers immediately!
        std::fs::remove_file(&tokens_path).unwrap();
        crate::hub::tokens::save_tokens(&tokens_path, &tf).unwrap();
        assert_eq!(
            ctx.resolve(&owner),
            Some(crate::hub::tokens::Role::Owner),
            "live AuthCtx must recover once a valid regular store is restored"
        );
        assert!(ctx.setup_challenge_proof(1234, "/", "nonce").is_some());

        // 3. P2-3 & P3-2: Near-limit token store creation reserves revocation
        //    headroom, revocation succeeds near 1 MiB (both pretty->compact AND
        //    near-limit compact!), and oversized `save_tokens` preserves previous file!
        let near_path = tmp.path().join("near-limit-tokens.json");
        let mut big_tf = crate::hub::tokens::TokenFile::default();
        big_tf.ensure_owner().unwrap();
        let big_scope = "s".repeat(120_000);
        // Add invites until compact size is ~960 KB (pretty > 1 MiB or near 1 MiB).
        for i in 0..8 {
            big_tf
                .create_invite(&format!("inv-{i}"), vec![big_scope.clone()])
                .unwrap();
        }
        // Attempting to add another 120 KB invite would exceed 1 MiB -> rejected upfront!
        assert!(
            big_tf
                .create_invite("inv-overflow", vec![big_scope.clone()])
                .is_err(),
            "creating invite that exceeds revocation-reserved 1 MiB limit must be rejected"
        );
        crate::hub::tokens::save_tokens(&near_path, &big_tf).unwrap();
        let saved_before = std::fs::read(&near_path).unwrap();

        // Direct oversized `save_tokens` MUST reject BEFORE writing and preserve previous file!
        let mut huge_tf = big_tf.clone();
        huge_tf.invites.push(crate::hub::tokens::Invite {
            token: "0".repeat(64),
            name: "too-big".into(),
            chambers: vec!["x".repeat(200_000)],
            access: crate::hub::tokens::InviteAccess::Collaborator,
            created_at: "2026-01-01T00:00:00Z".into(),
            revoked_at: None,
        });
        assert!(crate::hub::tokens::save_tokens(&near_path, &huge_tf).is_err());
        assert_eq!(
            std::fs::read(&near_path).unwrap(),
            saved_before,
            "oversized save_tokens must preserve previous token file untouched"
        );

        // Construct a near-limit COMPACT store (within 10 bytes of MAX_CONFIG_FILE_BYTES)
        // and verify revoking an active invite via AuthCtx::mutate SUCCEEDS!
        let compact_path = tmp.path().join("compact-near-limit.json");
        let mut tight_tf = crate::hub::tokens::TokenFile::default();
        tight_tf.ensure_owner().unwrap();
        let target_inv = tight_tf.create_invite("victim", vec![]).unwrap();
        let base_len = serde_json::to_string(&tight_tf).unwrap().len();
        let max = crate::persistence::MAX_CONFIG_FILE_BYTES as usize;
        // Pad a single scope string so total compact JSON is exactly `max - 8` bytes.
        let pad_invite = crate::hub::tokens::Invite {
            token: "1".repeat(64),
            name: "pad".into(),
            chambers: vec![String::new()],
            access: crate::hub::tokens::InviteAccess::Collaborator,
            created_at: "2026-01-01T00:00:00Z".into(),
            revoked_at: None,
        };
        tight_tf.invites.push(pad_invite);
        let cur_len = serde_json::to_string(&tight_tf).unwrap().len();
        assert!(cur_len > base_len && cur_len < max);
        tight_tf.invites.last_mut().unwrap().chambers[0] = "p".repeat(max - cur_len - 8);
        let exact_compact = serde_json::to_string(&tight_tf).unwrap();
        assert_eq!(exact_compact.len(), max - 8);
        std::fs::write(&compact_path, &exact_compact).unwrap();

        let tight_ctx = crate::hub::auth::AuthCtx::load(&compact_path).unwrap();
        assert!(tight_ctx.resolve(&target_inv.token).is_some());
        let revoked = tight_ctx.mutate(|s| Ok(s.revoke("victim"))).unwrap();
        assert!(revoked);
        assert_eq!(
            tight_ctx.resolve(&target_inv.token),
            None,
            "revocation MUST succeed even on a store within 8 bytes of MAX_CONFIG_FILE_BYTES"
        );
        assert!(
            std::fs::metadata(&compact_path).unwrap().len()
                <= crate::persistence::MAX_CONFIG_FILE_BYTES
        );
    }
}

#[test]
fn round18_auth_independent_fail_closed_mutate_stamp_legacy_revocation_and_ambiguous_tailscale() {
    // 1. P2-2: Ambiguous upstream (`http://[::1]:8765` when Cryohub binds
    //    `127.0.0.1:8765`) MUST be marked `exclusivity_unconfirmed = true` and
    //    MUST NOT authorize bare `tailscale serve --https=443 off` on rollback!
    {
        let _env_lock = crate::test_support::EnvVarGuard::set_paths(&[]);
        let ambiguous_json = r#"{
            "TCP": { "443": { "HTTPS": true } },
            "Web": {
                "box-ambig.ts.net:443": {
                    "Handlers": {
                        "/": { "Proxy": "http://[::1]:8765" }
                    }
                }
            }
        }"#;
        let ambig_insp = parse_tailscale_serve_inspection_for_bind(
            ambiguous_json,
            "box-ambig.ts.net",
            "127.0.0.1",
            8765,
        );
        assert!(matches!(ambig_insp.state, TailscaleServeState::Conflict(_)));
        assert_eq!(ambig_insp.forwarding_routes.len(), 1);
        assert!(
            ambig_insp.forwarding_routes[0].exclusivity_unconfirmed,
            "ambiguous upstream `[::1]:8765` must set exclusivity_unconfirmed=true: {ambig_insp:?}"
        );
        assert!(
            !ambig_insp.forwarding_routes[0]
                .removal_hint()
                .contains("`tailscale serve --https=443 off`"),
            "ambiguous upstream must NEVER emit bare `--https=443 off`: {}",
            ambig_insp.forwarding_routes[0].removal_hint()
        );

        // End-to-end rollback: historical exclusive `:443 -> 127.0.0.1:8765`
        // observed prior to abort, then redirected to `[::1]:8765` before
        // rollback re-inspects -> rollback MUST downgrade guidance!
        let mut env = FakeEnv::new();
        env.service_installed = true;
        env.config.borrow_mut().public = false;
        env.tailscale_id = Some(ts_id("node-ambig", "box-ambig.ts.net"));
        env.tailscale_state_queue
            .borrow_mut()
            .push_back(TailscaleServeState::AlreadyServing {
                url: "https://box-ambig.ts.net".into(),
                host: "box-ambig.ts.net".into(),
            });
        env.tailscale_state_queue
            .borrow_mut()
            .push_back(TailscaleServeState::AlreadyServing {
                url: "https://box-ambig.ts.net".into(),
                host: "box-ambig.ts.net".into(),
            });
        env.tailscale_inspections_by_port
            .borrow_mut()
            .insert(8765, ambig_insp);
        // Let preflight & locked probe consume queue first; on rollback, inject ambig_insp via state!
        // Note: FakeEnv checks `tailscale_inspections_by_port` before `tailscale_state_queue`, so
        // instead let's test the rollback branch directly by inspecting with `ambig_insp`:
        env.tailscale_inspections_by_port.borrow_mut().clear();
        let mut rb = rollback::SetupRollback::new(
            None,
            HubConfig {
                public: false,
                ..Default::default()
            },
            "127.0.0.1".into(),
            8765,
            false,
            None,
            vec![ForwardingRoute::background_https("box-ambig.ts.net", "443")],
            Some(ts_id("node-ambig", "box-ambig.ts.net")),
            false,
            false,
            "127.0.0.1".into(),
            8765,
        );
        rb.service_touched = false;
        let ambig_insp2 = parse_tailscale_serve_inspection_for_bind(
            ambiguous_json,
            "box-ambig.ts.net",
            "127.0.0.1",
            8765,
        );
        env.tailscale_inspections_by_port
            .borrow_mut()
            .insert(8765, ambig_insp2);
        let notes = rb.apply(&env).join("\n");
        assert!(
            !notes.contains("`tailscale serve --https=443 off`"),
            "redirected ambiguous upstream MUST NOT emit bare `--https=443 off`: {notes}"
        );
        assert!(
            notes.contains("ownership/exclusivity on port 443 could not be confirmed"),
            "expected inspection-only guidance for redirected ambiguous upstream: {notes}"
        );
    }

    // 2. P1-3, P1-4, P2-1, P3-2: Independent populated-cache AuthCtx fail-closed
    //    cases (oversized valid JSON, symlink, FIFO, corrupt JSON) + `with_store`
    //    assertions + post-mutate replacement + exact 1,048,576-byte legacy-format
    //    revocation!
    #[cfg(unix)]
    {
        let tmp = tempfile::tempdir().unwrap();

        let make_fresh_ctx = |name: &str| {
            let p = tmp.path().join(name);
            let mut tf = crate::hub::tokens::TokenFile::default();
            let owner = tf.ensure_owner().unwrap();
            let inv = tf.create_invite("guest", vec!["c1".into()]).unwrap();
            crate::hub::tokens::save_tokens(&p, &tf).unwrap();
            let ctx = crate::hub::auth::AuthCtx::load(&p).unwrap();
            assert_eq!(ctx.resolve(&owner), Some(crate::hub::tokens::Role::Owner));
            assert!(ctx.resolve(&inv.token).is_some());
            assert!(ctx.with_store(|s| s.owner.is_some() && s.invites.len() == 1));
            (p, tf, owner, inv, ctx)
        };

        let assert_failed_closed =
            |ctx: &crate::hub::auth::AuthCtx, owner: &str, inv_tok: &str, label: &str| {
                assert_eq!(ctx.resolve(owner), None, "{label}: owner must fail closed");
                assert_eq!(
                    ctx.resolve(inv_tok),
                    None,
                    "{label}: invite must fail closed"
                );
                assert_eq!(
                    ctx.owner_generation(),
                    None,
                    "{label}: owner_generation must fail closed"
                );
                assert_eq!(
                    ctx.setup_challenge_proof(1234, "/", "nonce"),
                    None,
                    "{label}: setup_challenge_proof must fail closed"
                );
                assert!(
                    ctx.with_store(|s| s.owner.is_none() && s.invites.is_empty()),
                    "{label}: with_store must see empty fail-closed store"
                );
            };

        // 2a. Independent populated cache -> symlink replacement -> fail closed -> recover.
        {
            let (p, tf, owner, inv, ctx) = make_fresh_ctx("indep-symlink.json");
            let decoy = tmp.path().join("indep-symlink-decoy.json");
            crate::hub::tokens::save_tokens(&decoy, &tf).unwrap();
            std::fs::remove_file(&p).unwrap();
            std::os::unix::fs::symlink(&decoy, &p).unwrap();
            assert_failed_closed(&ctx, &owner, &inv.token, "independent symlink");
            std::fs::remove_file(&p).unwrap();
            crate::hub::tokens::save_tokens(&p, &tf).unwrap();
            assert_eq!(ctx.resolve(&owner), Some(crate::hub::tokens::Role::Owner));
        }

        // 2b. Independent populated cache -> FIFO replacement -> fail closed -> recover.
        {
            let (p, tf, owner, inv, ctx) = make_fresh_ctx("indep-fifo.json");
            std::fs::remove_file(&p).unwrap();
            let c_p = std::ffi::CString::new(p.to_str().unwrap()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(c_p.as_ptr(), 0o600) }, 0);
            assert_failed_closed(&ctx, &owner, &inv.token, "independent FIFO");
            std::fs::remove_file(&p).unwrap();
            crate::hub::tokens::save_tokens(&p, &tf).unwrap();
            assert_eq!(ctx.resolve(&owner), Some(crate::hub::tokens::Role::Owner));
        }

        // 2c. Independent populated cache -> corrupt JSON -> fail closed -> recover.
        {
            let (p, tf, owner, inv, ctx) = make_fresh_ctx("indep-corrupt.json");
            let bad = tmp.path().join("indep-corrupt.tmp");
            std::fs::write(&bad, b"{not valid json").unwrap();
            std::fs::rename(&bad, &p).unwrap();
            assert_failed_closed(&ctx, &owner, &inv.token, "independent corrupt JSON");
            crate::hub::tokens::save_tokens(&p, &tf).unwrap();
            assert_eq!(ctx.resolve(&owner), Some(crate::hub::tokens::Role::Owner));
        }

        // 2d. Independent populated cache -> valid oversized JSON -> fail closed -> recover.
        {
            let (p, tf, owner, inv, ctx) = make_fresh_ctx("indep-oversized.json");
            let pad = "a".repeat((crate::persistence::MAX_CONFIG_FILE_BYTES as usize) + 64);
            let big = format!("{{\"owner\":\"{owner}\",\"invites\":[],\"extra\":\"{pad}\"}}");
            let tmp_big = tmp.path().join("indep-oversized.tmp");
            std::fs::write(&tmp_big, &big).unwrap();
            std::fs::rename(&tmp_big, &p).unwrap();
            assert_failed_closed(&ctx, &owner, &inv.token, "independent oversized JSON");
            crate::hub::tokens::save_tokens(&p, &tf).unwrap();
            assert_eq!(ctx.resolve(&owner), Some(crate::hub::tokens::Role::Owner));
        }

        // 2e. P1-4 + Round 19 P3-1: Inject deletion AND corrupt/symlink
        //     replacement RIGHT BETWEEN `save_tokens_returning_meta` and the
        //     `live_stamp == published_stamp` check inside `mutate()`!
        {
            let (p, _tf, owner, _inv, ctx) = make_fresh_ctx("post-mutate-race-delete.json");
            let minted = ctx
                .mutate_with_post_publish_hook(
                    |s| s.create_invite("raced-delete", vec!["c2".into()]),
                    || {
                        std::fs::remove_file(&p).unwrap();
                    },
                )
                .unwrap();
            assert_failed_closed(
                &ctx,
                &owner,
                &minted.token,
                "deleted between publication and live-stamp check",
            );
        }
        {
            let (p, _tf, owner, _inv, ctx) = make_fresh_ctx("post-mutate-race-symlink.json");
            let decoy = tmp.path().join("post-mutate-decoy.json");
            std::fs::write(&decoy, format!("{{\"owner\":\"{owner}\",\"invites\":[]}}")).unwrap();
            let minted = ctx
                .mutate_with_post_publish_hook(
                    |s| s.create_invite("raced-symlink", vec!["c2".into()]),
                    || {
                        std::fs::remove_file(&p).unwrap();
                        std::os::unix::fs::symlink(&decoy, &p).unwrap();
                    },
                )
                .unwrap();
            assert_failed_closed(
                &ctx,
                &owner,
                &minted.token,
                "symlinked between publication and live-stamp check",
            );
        }

        // 3. P2-1: Exact 1,048,576-byte LEGACY-format token store (3 invites
        //    OMITTING `"access"`, which defaults to `Collaborator` on load!) ->
        //    revoking an active invite MUST succeed, persist `<= 1,048,576` bytes,
        //    and keep the remaining legacy invites valid!
        {
            let legacy_path = tmp.path().join("legacy-exact-1mib.json");
            let max = crate::persistence::MAX_CONFIG_FILE_BYTES as usize;
            let owner_tok = "a".repeat(64);
            let tok0 = "0".repeat(64);
            let tok1 = "1".repeat(64);
            let tok2 = "2".repeat(64);
            let make_legacy_json = |pad_len: usize| {
                format!(
                    "{{\"owner\":\"{owner_tok}\",\"invites\":[\
                    {{\"token\":\"{tok0}\",\"name\":\"legacy-0\",\"chambers\":[],\"created_at\":\"2025-01-01T00:00:00Z\",\"revoked_at\":null}},\
                    {{\"token\":\"{tok1}\",\"name\":\"legacy-1\",\"chambers\":[],\"created_at\":\"2025-01-01T00:00:00Z\",\"revoked_at\":null}},\
                    {{\"token\":\"{tok2}\",\"name\":\"legacy-2\",\"chambers\":[\"{pad}\"],\"created_at\":\"2025-01-01T00:00:00Z\",\"revoked_at\":null}}\
                    ]}}",
                    pad = "p".repeat(pad_len),
                )
            };
            let base_len = make_legacy_json(0).len();
            let exact_legacy = make_legacy_json(max - base_len);
            assert_eq!(exact_legacy.len(), max);
            std::fs::write(&legacy_path, &exact_legacy).unwrap();

            let ctx = crate::hub::auth::AuthCtx::load(&legacy_path).unwrap();
            assert!(ctx.resolve(&tok0).is_some());
            assert!(ctx.resolve(&tok1).is_some());
            let revoked = ctx.mutate(|s| Ok(s.revoke("legacy-0"))).unwrap();
            assert!(revoked);
            assert_eq!(
                ctx.resolve(&tok0),
                None,
                "revoked legacy invite must fail auth immediately"
            );
            assert!(
                ctx.resolve(&tok1).is_some(),
                "unrevoked legacy invites must remain valid"
            );
            let persisted_len = std::fs::metadata(&legacy_path).unwrap().len();
            assert!(
                persisted_len <= crate::persistence::MAX_CONFIG_FILE_BYTES,
                "revoked legacy store must stay <= 1 MiB (got {persisted_len})"
            );
            // Reload from disk to verify round-trip integrity!
            let reloaded = crate::hub::tokens::load_tokens(&legacy_path).unwrap();
            assert_eq!(reloaded.resolve(&tok0), None);
            assert!(reloaded.resolve(&tok1).is_some());
            assert!(reloaded.resolve(&tok2).is_some());
        }
    }
}

#[test]
fn round19_tailscale_v6_web_post_verify_tokens_lock_and_relative_agent() {
    // 1. P2-1: Exact Web upstream confirmation MUST depend on the verified hub
    //    binding in BOTH address-family directions across Background, Foreground,
    //    and Service scopes!
    let bg_v4 = r#"{
        "TCP": { "443": { "HTTPS": true } },
        "Web": { "box.ts.net:443": { "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765" } } } }
    }"#;
    let bg_v6 = r#"{
        "TCP": { "443": { "HTTPS": true } },
        "Web": { "box.ts.net:443": { "Handlers": { "/": { "Proxy": "http://[::1]:8765" } } } }
    }"#;
    let fg_v4 = r#"{
        "Foreground": {
            "s1": {
                "TCP": { "443": { "HTTPS": true } },
                "Web": { "box.ts.net:443": { "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765" } } } }
            }
        }
    }"#;
    let fg_v6 = r#"{
        "Foreground": {
            "s1": {
                "TCP": { "443": { "HTTPS": true } },
                "Web": { "box.ts.net:443": { "Handlers": { "/": { "Proxy": "http://[::1]:8765" } } } }
            }
        }
    }"#;
    let svc_v4 = r#"{
        "Services": {
            "svc:cryo": {
                "TCP": { "443": { "HTTPS": true } },
                "Web": { "cryo.ts.net:443": { "Handlers": { "/": { "Proxy": "http://127.0.0.1:8765" } } } }
            }
        }
    }"#;
    let svc_v6 = r#"{
        "Services": {
            "svc:cryo": {
                "TCP": { "443": { "HTTPS": true } },
                "Web": { "cryo.ts.net:443": { "Handlers": { "/": { "Proxy": "http://[::1]:8765" } } } }
            }
        }
    }"#;

    // Hub bound to ::1 + IPv4 proxy across all 3 scopes -> conservative exposure,
    // exclusivity_unconfirmed = true, AND Background state is Conflict (not AlreadyServing)!
    for (label, json) in [("bg", bg_v4), ("fg", fg_v4), ("svc", svc_v4)] {
        let insp = parse_tailscale_serve_inspection_for_bind(json, "box.ts.net", "::1", 8765);
        assert_eq!(insp.forwarding_routes.len(), 1, "{label} ::1 vs v4");
        assert!(
            insp.forwarding_routes[0].exclusivity_unconfirmed,
            "{label}: ::1 hub must NOT confirm IPv4 proxy as exclusive"
        );
        if label == "bg" {
            assert!(
                matches!(insp.state, TailscaleServeState::Conflict(_)),
                "bg ::1 vs v4 must be Conflict, got: {:?}",
                insp.state
            );
        }
    }
    // Hub bound to 127.0.0.1 + IPv6 proxy across all 3 scopes -> exclusivity_unconfirmed = true!
    for (label, json) in [("bg", bg_v6), ("fg", fg_v6), ("svc", svc_v6)] {
        let insp = parse_tailscale_serve_inspection_for_bind(json, "box.ts.net", "127.0.0.1", 8765);
        assert_eq!(insp.forwarding_routes.len(), 1, "{label} v4 vs v6");
        assert!(
            insp.forwarding_routes[0].exclusivity_unconfirmed,
            "{label}: 127.0.0.1 hub must NOT confirm IPv6 proxy as exclusive"
        );
    }
    // Matching families in BOTH directions confirm exact upstream (`exclusivity_unconfirmed = false`)!
    for (label, json) in [("bg", bg_v6), ("fg", fg_v6), ("svc", svc_v6)] {
        let insp = parse_tailscale_serve_inspection_for_bind(json, "box.ts.net", "::1", 8765);
        assert_eq!(insp.forwarding_routes.len(), 1, "{label} ::1 vs v6");
        assert!(
            !insp.forwarding_routes[0].exclusivity_unconfirmed,
            "{label}: ::1 hub SHOULD confirm exact [::1] proxy"
        );
    }
    for (label, json) in [("bg", bg_v4), ("fg", fg_v4), ("svc", svc_v4)] {
        let insp = parse_tailscale_serve_inspection_for_bind(json, "box.ts.net", "127.0.0.1", 8765);
        assert_eq!(insp.forwarding_routes.len(), 1, "{label} v4 vs v4");
        assert!(
            !insp.forwarding_routes[0].exclusivity_unconfirmed,
            "{label}: 127.0.0.1 hub SHOULD confirm exact 127.0.0.1 proxy"
        );
    }
    // End-to-end rollback for ::1 hub with IPv4 Web proxy: keeps public=true
    // and NEVER recommends whole-port `tailscale serve --https=443 off`!
    {
        let mut env = FakeEnv::new();
        env.service_installed = true;
        env.config.borrow_mut().host = "::1".into();
        env.config.borrow_mut().public = false;
        env.tailscale_id = Some(ts_id("node-v6", "box.ts.net"));
        let v4_on_v6 = parse_tailscale_serve_inspection_for_bind(bg_v4, "box.ts.net", "::1", 8765);
        env.tailscale_inspections_by_port
            .borrow_mut()
            .insert(8765, v4_on_v6);
        *env.ready_ok.borrow_mut() = false;
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(env.config.borrow().public);
        assert!(
            !msg.contains("tailscale serve --https=443 off"),
            "rollback on ::1 hub must NOT recommend whole-port removal for IPv4 proxy:\n{msg}"
        );
    }

    // 2. P2-2: Route acquiring Funnel (or becoming shared) DURING slow HTTPS
    //    `probe_remote_origin` (while the probe still returns `Ok(())`) MUST
    //    fail post-verify revalidation, trigger rollback, and emit NO credentials
    //    or QR codes in BOTH `AlreadyServing` and `Available -> enable` branches!
    for (case_name, initial_state) in [
        (
            "AlreadyServing",
            TailscaleServeState::AlreadyServing {
                url: "https://box.ts.net".into(),
                host: "box.ts.net".into(),
            },
        ),
        ("Available", TailscaleServeState::Available),
    ] {
        let mut env = FakeEnv::new();
        env.tailscale_id = Some(ts_id("node-race", "box.ts.net"));
        *env.tailscale_state.borrow_mut() = initial_state;
        *env.tailscale_state_on_remote_verify.borrow_mut() = Some(TailscaleServeState::Conflict(
            "Tailscale Funnel (public internet access) was enabled during probe".into(),
        ));
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                tailscale: true,
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap_err();
        let out_str = String::from_utf8_lossy(&output);
        assert!(
            format!("{err:#}").contains("Funnel") || format!("{err:#}").contains("no longer"),
            "{case_name}: post-probe Funnel acquisition must fail revalidation: {err:#}"
        );
        assert!(
            !out_str.contains(TEST_TOKEN) && !out_str.contains("Admin link:"),
            "{case_name}: must NOT emit owner token or links after post-probe Funnel:\n{out_str}"
        );
        assert_eq!(
            env.remote_verify_calls.borrow().len(),
            1,
            "{case_name}: remote probe should have run before post-probe revalidation failed"
        );
    }

    // 3. P2-7: Exact 1,048,576-byte compact store with an accepted 32-character
    //    token and omitted `access` & `revoked_at` (PLUS extreme 1-char legacy
    //    token edge case!) MUST revoke cleanly, stay `<= 1 MiB`, and invalidate
    //    the revoked token immediately and after disk reload!
    let tmp = tempfile::tempdir().unwrap();
    let max = crate::persistence::MAX_CONFIG_FILE_BYTES as usize;
    for (fname, short_tok) in [
        ("exact-32char.json", "a".repeat(32)),
        ("exact-1char.json", "x".to_string()),
    ] {
        let p = tmp.path().join(fname);
        let owner_tok = "0".repeat(64);
        let survivor_tok = "b".repeat(32);
        let build_json = |pad_len: usize| {
            format!(
                "{{\"owner\":\"{owner_tok}\",\"invites\":[\
                {{\"token\":\"{short_tok}\",\"name\":\"short\",\"chambers\":[],\"created_at\":\"2025-01-01T00:00:00Z\"}},\
                {{\"token\":\"{survivor_tok}\",\"name\":\"keep\",\"chambers\":[\"{pad}\"],\"created_at\":\"2025-01-01T00:00:00Z\"}}\
                ]}}",
                pad = "p".repeat(pad_len),
            )
        };
        let base_len = build_json(0).len();
        let exact = build_json(max - base_len);
        assert_eq!(exact.len(), max, "{fname}: fixture must be exact 1 MiB");
        std::fs::write(&p, &exact).unwrap();

        let ctx = crate::hub::auth::AuthCtx::load(&p).unwrap();
        assert!(ctx.resolve(&short_tok).is_some());
        assert!(ctx.resolve(&survivor_tok).is_some());
        let revoked = ctx.mutate(|s| Ok(s.revoke("short"))).unwrap();
        assert!(revoked, "{fname}: revoke must return true");
        assert_eq!(
            ctx.resolve(&short_tok),
            None,
            "{fname}: revoked token must fail immediately"
        );
        assert!(
            ctx.resolve(&survivor_tok).is_some(),
            "{fname}: unrevoked token must remain valid"
        );
        let len_after = std::fs::metadata(&p).unwrap().len();
        assert!(
            len_after <= crate::persistence::MAX_CONFIG_FILE_BYTES,
            "{fname}: persisted store must stay <= 1 MiB (got {len_after})"
        );
        let reloaded = crate::hub::tokens::load_tokens(&p).unwrap();
        assert_eq!(reloaded.resolve(&short_tok), None);
        assert!(reloaded.resolve(&survivor_tok).is_some());
        if short_tok.len() == 32 {
            // 32-char token tombstone MUST preserve the audit trail (`revoked_at`)!
            let rec = reloaded
                .invites
                .iter()
                .find(|i| i.name == "short")
                .expect("32-char revoked invite must retain tombstone record");
            assert!(rec.revoked_at.is_some());
        }
    }

    // 4. P2-8: Bounded, cancellation-aware token-lock acquisition AND post-token
    //    cancellation check in `run_setup`!
    {
        let tok_path = tmp.path().join("locked-tokens.json");
        let lock_path = crate::hub::tokens::tokens_lock_path(&tok_path);
        let _held = crate::persistence::FileLock::lock_exclusive(&lock_path).unwrap();
        let ctx = crate::hub::auth::AuthCtx::load(&tok_path).unwrap();
        // 4a. Cancelled AFTER contention begins (background thread flips flag
        //     after 40ms while `mutate_cancellable` is actively waiting on lock).
        let cancel_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag_bg = std::sync::Arc::clone(&cancel_flag);
        let flipper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(40));
            flag_bg.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        let start = std::time::Instant::now();
        let err_cancel = ctx
            .mutate_cancellable(
                Duration::from_secs(30),
                || cancel_flag.load(std::sync::atomic::Ordering::SeqCst),
                |s| s.ensure_owner(),
            )
            .unwrap_err();
        flipper.join().unwrap();
        assert!(
            start.elapsed() >= Duration::from_millis(30)
                && start.elapsed() < Duration::from_secs(2),
            "mid-contention cancellation must exit promptly after flag flips (took {:?})",
            start.elapsed()
        );
        assert!(
            format!("{err_cancel:?}").contains("cancelled"),
            "expected cancellation error: {err_cancel:?}"
        );
        // 4b. Bounded timeout without cancellation -> returns TimedOut!
        let start_to = std::time::Instant::now();
        let err_to = ctx
            .mutate_cancellable(Duration::from_millis(80), || false, |s| s.ensure_owner())
            .unwrap_err();
        assert!(
            start_to.elapsed() < Duration::from_secs(2),
            "timed-out lock wait must exit promptly"
        );
        assert!(
            format!("{err_to:?}").contains("timed out"),
            "expected timeout error: {err_to:?}"
        );
    }
    // 4c. Cancellation immediately after `ensure_owner_token` triggers rollback
    //     (restoring original cryohub.toml!) before service install!
    {
        let mut env = FakeEnv::new();
        env.config.borrow_mut().public = false;
        env.cancel_on_owner_token = true;
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                no_tailscale: true,
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("interrupted"),
            "post-token cancellation must abort setup: {err:#}"
        );
        assert!(
            env.service_calls.borrow().is_empty(),
            "must NOT install or restart service after cancellation during owner-token acquisition"
        );
        assert!(
            !env.config.borrow().public,
            "post-token cancellation must roll back cryohub.toml to original public=false"
        );
    }

    // 5. P2-9: Relative worker commands (`./my-runner --flag "a b"`) resolve to
    //    exact absolute paths preserving arguments and quoting, while bare
    //    (from absolute PATH) and already-absolute commands remain unchanged!
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::fs::PermissionsExt;
        let cwd = std::env::current_dir().unwrap();
        let rel_dir_name = format!("target/rel-p2-9-{}", crate::state::new_instance_id());
        let abs_dir = cwd.join(&rel_dir_name);
        std::fs::create_dir_all(&abs_dir).unwrap();
        let rel_runner = abs_dir.join("my-runner");
        std::fs::write(&rel_runner, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&rel_runner, std::fs::Permissions::from_mode(0o755)).unwrap();

        let abs_bin = tempfile::tempdir().unwrap();
        let abs_agy = abs_bin.path().join("agy");
        std::fs::write(&abs_agy, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&abs_agy, std::fs::Permissions::from_mode(0o755)).unwrap();
        let abs_custom = abs_bin.path().join("custom");
        std::fs::write(&abs_custom, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&abs_custom, std::fs::Permissions::from_mode(0o755)).unwrap();

        let rel_cmd = format!("./{rel_dir_name}/my-runner --flag \"hello world\"");
        let norm_rel =
            normalize_setup_agent_command_with(&rel_cmd, None, Some(abs_bin.path().as_os_str()))
                .unwrap();
        let parts = shell_words::split(&norm_rel).unwrap();
        let canon_runner = abs_dir.canonicalize().unwrap().join("my-runner");
        assert_eq!(parts[0], canon_runner.to_str().unwrap());
        assert_eq!(&parts[1..], &["--flag", "hello world"]);

        assert_eq!(
            normalize_setup_agent_command_with(
                "agy --model gemini",
                None,
                Some(abs_bin.path().as_os_str()),
            )
            .unwrap(),
            "agy --model gemini"
        );
        let abs_custom_cmd = format!("{} --x 1", shell_words::quote(abs_custom.to_str().unwrap()));
        assert_eq!(
            normalize_setup_agent_command_with(
                &abs_custom_cmd,
                None,
                Some(abs_bin.path().as_os_str()),
            )
            .unwrap(),
            abs_custom_cmd
        );

        // End-to-end `run_setup` persists resolved absolute path in `cryohub.toml`!
        let mut env = FakeEnv::new();
        env.agent_search_path = Some(abs_bin.path().as_os_str().to_os_string());
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let outcome = run_setup(
            &SetupOptions {
                yes: true,
                no_tailscale: true,
                default_agent: Some(format!("./{rel_dir_name}/my-runner --flag \"a b\"")),
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap();
        let saved_parts = shell_words::split(&outcome.config.default_agent).unwrap();
        assert_eq!(saved_parts[0], canon_runner.to_str().unwrap());
        assert_eq!(&saved_parts[1..], &["--flag", "a b"]);
        let _ = std::fs::remove_dir_all(&abs_dir);
    }
}

#[test]
fn round20_localhost_serve_interactive_refusal_empty_owner_and_relative_path_agent() {
    // 1. P2-3: `localhost` is rejected BEFORE enabling Tailscale Serve (never
    //    leaving Serve enabled behind a failed post-enable validation!).
    assert!(!is_ipv4_loopback_reachable("localhost"));
    assert!(!is_ipv4_loopback_reachable(""));
    assert!(is_ipv4_loopback_reachable("127.0.0.1"));
    assert!(is_ipv4_loopback_reachable("0.0.0.0"));
    {
        let mut env = FakeEnv::new();
        env.config.borrow_mut().host = "localhost".into();
        env.tailscale_id = Some(ts_id("node-lh", "box.ts.net"));
        *env.tailscale_state.borrow_mut() = TailscaleServeState::Available;
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                tailscale: true,
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("127.0.0.1"),
            "expected explicit IPv4 bind guidance for localhost: {err:#}"
        );
        assert!(
            env.tailscale_enable_calls.borrow().is_empty(),
            "must NOT invoke tailscale serve when host is localhost"
        );
    }

    // 2. P2-4 / Round 21 P3-1: Interactive refusal of Tailscale exposure MUST
    //    be honored even if a matching `AlreadyServing` route appears after
    //    preflight and persists across BOTH locked inspections (pre-mutation
    //    snapshot AND decision-making inspection)!
    {
        let mut env = FakeEnv::new();
        env.voice_exists = true;
        env.tailscale_id = Some(ts_id("node-refuse", "box.ts.net"));
        // Preflight consumes `Available` -> user answers "n" -> default state
        // `AlreadyServing` persists across ALL subsequent locked inspections!
        *env.tailscale_state.borrow_mut() = TailscaleServeState::AlreadyServing {
            url: "https://box.ts.net".into(),
            host: "box.ts.net".into(),
        };
        env.tailscale_state_queue
            .borrow_mut()
            .push_back(TailscaleServeState::Available);
        // Interactive inputs: Enter (keep default agent), "n" (refuse Tailscale Serve)
        let mut input = Cursor::new(b"\nn\n".to_vec());
        let mut output = Vec::new();
        let outcome =
            run_setup(&SetupOptions::default(), &env, &mut input, &mut output, TTY).unwrap();
        assert!(
            env.tailscale_state_queue.borrow().is_empty(),
            "preflight should have consumed the queued Available state"
        );
        assert!(
            !outcome.tailscale_enabled,
            "interactive refusal must NOT enable or adopt Tailscale Serve"
        );
        assert!(
            outcome.remote_url.is_none(),
            "interactive refusal must NOT emit a remote URL"
        );
        assert!(
            env.config.borrow().public_hosts.is_empty(),
            "interactive refusal must NOT add box.ts.net to public_hosts"
        );
        assert_eq!(
            env.service_calls.borrow().len(),
            1,
            "interactive refusal must NOT trigger a second service restart for public_hosts"
        );
    }

    // 3. P2-5: Empty or whitespace persisted owner tokens MUST be rejected by
    //    `ensure_owner`, `setup_challenge_proof`, AND `run_setup` (before service
    //    installation, with recovery guidance!).
    {
        let tmp = tempfile::tempdir().unwrap();
        for (fname, raw_owner) in [("empty-owner.json", ""), ("blank-owner.json", "   \n")] {
            let p = tmp.path().join(fname);
            std::fs::write(
                &p,
                serde_json::json!({ "owner": raw_owner, "invites": [] }).to_string(),
            )
            .unwrap();
            let ctx = crate::hub::auth::AuthCtx::load(&p).unwrap();
            assert_eq!(
                ctx.setup_challenge_proof(1234, "/api/health", "nonce"),
                None,
                "{fname}: setup_challenge_proof must reject invalid owner token"
            );
            assert_eq!(
                ctx.owner_generation(),
                None,
                "{fname}: owner_generation must reject invalid owner token"
            );
            let err = ctx.mutate(|s| s.ensure_owner()).unwrap_err();
            assert!(
                format!("{err:?}").contains("empty or invalid")
                    && format!("{err:?}").contains("cryohub setup"),
                "{fname}: ensure_owner must reject invalid owner with recovery guidance: {err:?}"
            );
        }

        // End-to-end `run_setup` rejects empty owner token BEFORE service install and rolls back!
        let mut env = FakeEnv::new();
        env.config.borrow_mut().public = false;
        env.token = String::new();
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                no_tailscale: true,
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("empty or invalid"),
            "run_setup must reject empty owner token: {err:#}"
        );
        assert!(
            env.service_calls.borrow().is_empty(),
            "must NOT install service when owner token is empty"
        );
        assert!(
            !env.config.borrow().public,
            "failed owner token validation must roll back cryohub.toml"
        );
    }

    // 4. P3-3: Bare agent command resolved exclusively through a relative PATH
    //    entry is normalized to its absolute path while preserving arguments!
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::fs::PermissionsExt;
        let cwd = std::env::current_dir().unwrap();
        let rel_dir_name = format!("target/rel-agent-path-{}", crate::state::new_instance_id());
        let abs_dir = cwd.join(&rel_dir_name);
        std::fs::create_dir_all(&abs_dir).unwrap();
        let runner_name = format!("cryo-rel-runner-{}", crate::state::new_instance_id());
        let runner_path = abs_dir.join(&runner_name);
        std::fs::write(&runner_path, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&runner_path, std::fs::Permissions::from_mode(0o755)).unwrap();

        let normalized = normalize_setup_agent_command_with(
            &format!("{runner_name} --flag \"hello world\""),
            None,
            Some(std::ffi::OsStr::new(&rel_dir_name)),
        )
        .unwrap();
        let canon_runner = abs_dir.canonicalize().unwrap().join(&runner_name);
        let _ = std::fs::remove_dir_all(&abs_dir);
        let parts = shell_words::split(&normalized).unwrap();
        assert_eq!(parts[0], canon_runner.to_str().unwrap());
        assert_eq!(&parts[1..], &["--flag", "hello world"]);
    }
}

#[test]
fn round21_owner_token_validation_legacy_links_and_auto_agent_normalization() {
    use crate::hub::tokens::TokenFile;

    // 1. P2-3 & P2-4: `ensure_owner_token_at` rejects malformed AND non-ASCII
    //    persisted owner tokens (with recovery guidance) instead of allowing
    //    public startup with an unusable credential!
    {
        let tmp = tempfile::tempdir().unwrap();
        for (fname, bad_owner) in [
            ("space.json", "a b"),
            ("empty.json", ""),
            ("blank.json", "   \n"),
            ("non-ascii.json", "tokén-0123456789abcdef0123456789abcdef"),
        ] {
            let p = tmp.path().join(fname);
            std::fs::write(
                &p,
                serde_json::json!({ "owner": bad_owner, "invites": [] }).to_string(),
            )
            .unwrap();
            let err = crate::hub::ensure_owner_token_at(&p).unwrap_err();
            assert!(
                format!("{err:#}").contains("empty or invalid")
                    && format!("{err:#}").contains("cryohub start --public"),
                "{fname}: ensure_owner_token_at must reject invalid owner with recovery guidance: {err:#}"
            );
            assert!(
                !TokenFile::is_valid_owner_token(bad_owner),
                "{fname}: is_valid_owner_token must reject {bad_owner:?}"
            );
        }

        // Valid ASCII legacy owner token passes HTTP bearer validation & public startup,
        // while failing `#invite=` console-link validation!
        let legacy_path = tmp.path().join("legacy.json");
        std::fs::write(
            &legacy_path,
            serde_json::json!({ "owner": "legacy-owner", "invites": [] }).to_string(),
        )
        .unwrap();
        assert!(TokenFile::is_valid_owner_token("legacy-owner"));
        assert!(!TokenFile::is_console_link_compatible_token("legacy-owner"));
        assert!(TokenFile::is_console_link_compatible_token(TEST_TOKEN));
        assert_eq!(
            crate::hub::ensure_owner_token_at(&legacy_path).unwrap(),
            None
        );
    }

    // 2a. P2-4: Non-ASCII owner token is rejected by `TokenFile::resolve`,
    //     `AuthCtx`, AND `run_setup` (before service install, rolling back config)!
    {
        let non_ascii = "tokén-0123456789abcdef0123456789abcdef";
        let mut tf = TokenFile {
            owner: Some(non_ascii.into()),
            invites: vec![],
        };
        assert!(tf.resolve(non_ascii).is_none());
        assert!(tf.ensure_owner().is_err());

        let mut env = FakeEnv::new();
        env.config.borrow_mut().public = false;
        env.token = non_ascii.into();
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                no_tailscale: true,
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("empty or invalid"),
            "run_setup must reject non-ASCII owner token: {err:#}"
        );
        assert!(env.service_calls.borrow().is_empty());
        assert!(!env.config.borrow().public);
    }

    // 2b. P2-4: Valid ASCII legacy owner (`"legacy-owner"`) succeeds in `run_setup`
    //     (both verified remote HTTPS and local loopback), suppresses `#invite=`
    //     admin/app links and QR codes, and provides manual-login + recovery guidance!
    for remote_url in [Some("https://hub.example.com"), None] {
        let mut env = FakeEnv::new();
        env.voice_exists = true;
        env.token = "legacy-owner".into();
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let outcome = run_setup(
            &SetupOptions {
                yes: true,
                no_tailscale: true,
                public_url: remote_url.map(String::from),
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap();
        let out = String::from_utf8(output).unwrap();
        assert!(outcome.credentials_printed);
        assert!(!outcome.qr_printed, "legacy owner must suppress QR: {out}");
        assert!(
            !out.contains("#invite=legacy-owner") && !out.contains("cryochamber://add"),
            "legacy owner must NOT emit unusable #invite= links:\n{out}"
        );
        assert!(
            !out.contains("Admin link:") && !out.contains("App link:"),
            "legacy owner must omit Admin/App links:\n{out}"
        );
        assert!(
            out.contains("Owner token: legacy-owner")
                && out.contains("at least 32 lowercase hex")
                && out.contains("cryohub-tokens.json"),
            "legacy owner output must include raw owner token and manual-login/recovery guidance:\n{out}"
        );
    }

    // 3. P2-5: Automatic worker selection (`--yes` AND interactive Enter when
    //    current default agent `pi` is absent and `agy` is found exclusively
    //    via a relative PATH entry) normalizes and persists the absolute path!
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::fs::PermissionsExt;
        let cwd = std::env::current_dir().unwrap();
        let rel_dir_name = format!("target/rel-auto-agent-{}", crate::state::new_instance_id());
        let abs_dir = cwd.join(&rel_dir_name);
        std::fs::create_dir_all(&abs_dir).unwrap();
        let fake_agy = abs_dir.join("agy");
        std::fs::write(&fake_agy, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&fake_agy, std::fs::Permissions::from_mode(0o755)).unwrap();
        let canon_agy = abs_dir.canonicalize().unwrap().join("agy");

        // 3a. Non-interactive `--yes` fallback (injected search PATH — zero global PATH mutation,
        //     and parsed with `shell_words::split` so checkouts containing spaces pass cleanly):
        {
            let mut env = FakeEnv::new();
            env.voice_exists = true;
            env.config.borrow_mut().default_agent = "pi".into();
            env.agent_search_path = Some(std::ffi::OsString::from(&rel_dir_name));
            let mut input = Cursor::new(Vec::new());
            let mut output = Vec::new();
            let outcome = run_setup(
                &SetupOptions {
                    yes: true,
                    no_tailscale: true,
                    ..Default::default()
                },
                &env,
                &mut input,
                &mut output,
                TTY,
            )
            .unwrap();
            let saved_parts = shell_words::split(&outcome.config.default_agent).unwrap();
            assert_eq!(
                saved_parts,
                vec![canon_agy.to_str().unwrap().to_string()],
                "automatic --yes fallback must normalize and persist absolute path"
            );
            assert_eq!(
                shell_words::split(&env.config.borrow().default_agent).unwrap(),
                vec![canon_agy.to_str().unwrap().to_string()]
            );
        }

        // 3b. Interactive Enter accepting the recommended fallback:
        {
            let mut env = FakeEnv::new();
            env.voice_exists = true;
            env.config.borrow_mut().default_agent = "pi".into();
            env.agent_search_path = Some(std::ffi::OsString::from(&rel_dir_name));
            let mut input = Cursor::new(b"\n".to_vec());
            let mut output = Vec::new();
            let outcome = run_setup(
                &SetupOptions {
                    no_tailscale: true,
                    ..Default::default()
                },
                &env,
                &mut input,
                &mut output,
                TTY,
            )
            .unwrap();
            let saved_parts = shell_words::split(&outcome.config.default_agent).unwrap();
            assert_eq!(
                saved_parts,
                vec![canon_agy.to_str().unwrap().to_string()],
                "interactive Enter accepting recommended fallback must persist absolute path"
            );
            assert_eq!(
                shell_words::split(&env.config.borrow().default_agent).unwrap(),
                vec![canon_agy.to_str().unwrap().to_string()]
            );
        }

        let _ = std::fs::remove_dir_all(&abs_dir);
    }
}

#[test]
fn round22_agent_precedence_permissions_and_oversized_qr() {
    // 1. P2-3: Sibling executable beside `cryo` takes precedence over a
    //    same-named executable in a relative PATH directory — keeping bare
    //    `agy` portable instead of hijacking it to `./rel-dir/agy`!
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::fs::PermissionsExt;
        let cwd = std::env::current_dir().unwrap();
        let rel_dir_name = format!("target/rel-prec-{}", crate::state::new_instance_id());
        let rel_abs = cwd.join(&rel_dir_name);
        std::fs::create_dir_all(&rel_abs).unwrap();
        let rel_agy = rel_abs.join("agy");
        std::fs::write(&rel_agy, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&rel_agy, std::fs::Permissions::from_mode(0o755)).unwrap();

        let cryo_dir = tempfile::tempdir().unwrap();
        let sibling_agy = cryo_dir.path().join("agy");
        std::fs::write(&sibling_agy, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&sibling_agy, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut env = FakeEnv::new();
        env.voice_exists = true;
        env.config.borrow_mut().default_agent = "pi".into();
        env.cryo_bin_dir = Some(cryo_dir.path().to_path_buf());
        env.agent_search_path = Some(std::ffi::OsString::from(&rel_dir_name));

        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let outcome = run_setup(
            &SetupOptions {
                yes: true,
                no_tailscale: true,
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap();
        assert_eq!(
            outcome.config.default_agent, "agy",
            "cryo-sibling executable must take precedence over relative PATH entry"
        );

        // 2. P2-3: A candidate whose mode has world-execute (`0o001`) but is NOT
        //    executable by the current non-root owner MUST NOT match!
        let is_root = unsafe { libc::geteuid() == 0 };
        if !is_root {
            let unexec_dir_name = format!("target/rel-noexec-{}", crate::state::new_instance_id());
            let unexec_abs = cwd.join(&unexec_dir_name);
            std::fs::create_dir_all(&unexec_abs).unwrap();
            let unexec_agy = unexec_abs.join("agy");
            std::fs::write(&unexec_agy, "#!/bin/sh\nexit 0\n").unwrap();
            // Owner has NO execute bit (`0o601`), even though `mode & 0o111 != 0`!
            std::fs::set_permissions(&unexec_agy, std::fs::Permissions::from_mode(0o601)).unwrap();

            assert!(
                normalize_setup_agent_command_with(
                    "agy",
                    None,
                    Some(std::ffi::OsStr::new(&unexec_dir_name)),
                )
                .is_err(),
                "0o601 file owned by current non-root user must NOT pass execute-permission check"
            );

            // Round 23 P2-5: When an earlier relative PATH entry precedes the
            // winning absolute executable (`PATH=unexec_rel:abs_dir`), another
            // chamber's working directory could contain `unexec_rel/agy` and
            // shadow it, so normalization MUST persist the resolved absolute path!
            let combined_rel_first =
                std::env::join_paths([std::path::Path::new(&unexec_dir_name), cryo_dir.path()])
                    .unwrap();
            let norm_rel_first = normalize_setup_agent_command_with(
                "agy",
                None,
                Some(combined_rel_first.as_os_str()),
            )
            .unwrap();
            let canon_sibling = cryo_dir.path().canonicalize().unwrap().join("agy");
            assert_eq!(
                shell_words::split(&norm_rel_first).unwrap(),
                vec![canon_sibling.to_str().unwrap().to_string()],
                "relative PATH entry preceding winning absolute candidate must pin absolute executable path"
            );

            // Conversely, when the absolute candidate comes BEFORE any relative
            // entry (`PATH=abs_dir:unexec_rel`), resolution is cwd-independent
            // and stays portable as bare `agy`!
            let combined_abs_first =
                std::env::join_paths([cryo_dir.path(), std::path::Path::new(&unexec_dir_name)])
                    .unwrap();
            assert_eq!(
                normalize_setup_agent_command_with(
                    "agy",
                    None,
                    Some(combined_abs_first.as_os_str()),
                )
                .unwrap(),
                "agy",
                "absolute PATH match before any relative entry should stay portable"
            );

            // Round 24 P3-1: `mock` alias also pins its resolved `cryo-mock`
            // executable when resolution is cwd-dependent, while preserving
            // `AgentKind::Mock` behavior in `agent_program`!
            let cryo_mock_bin = cryo_dir.path().join("cryo-mock");
            std::fs::write(&cryo_mock_bin, "#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(&cryo_mock_bin, std::fs::Permissions::from_mode(0o755))
                .unwrap();
            let norm_mock_rel = normalize_setup_agent_command_with(
                "mock",
                None,
                Some(combined_rel_first.as_os_str()),
            )
            .unwrap();
            let canon_mock = cryo_dir.path().canonicalize().unwrap().join("cryo-mock");
            assert_eq!(
                shell_words::split(&norm_mock_rel).unwrap(),
                vec![canon_mock.to_str().unwrap().to_string()],
                "cwd-dependent `mock` must pin resolved absolute cryo-mock path"
            );
            assert_eq!(
                crate::agent::agent_program(&norm_mock_rel).unwrap(),
                canon_mock.to_str().unwrap()
            );
            assert_eq!(
                normalize_setup_agent_command_with(
                    "mock",
                    None,
                    Some(combined_abs_first.as_os_str()),
                )
                .unwrap(),
                "mock",
                "cwd-independent `mock` stays portable"
            );
            let _ = std::fs::remove_dir_all(&unexec_abs);
        }

        let _ = std::fs::remove_dir_all(&rel_abs);
    }

    // 3. P3-3: An oversized link-compatible owner token (4096 hex chars)
    //    exceeds QR capacity; setup MUST warn and skip QR while retaining
    //    verified Admin/App links and completed setup (NO rollback!).
    {
        let huge_token = "a".repeat(4096);
        assert!(crate::hub::tokens::TokenFile::is_console_link_compatible_token(&huge_token));
        let mut env = FakeEnv::new();
        env.voice_exists = true;
        env.config.borrow_mut().public = false;
        env.token = huge_token.clone();
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let outcome = run_setup(
            &SetupOptions {
                yes: true,
                no_tailscale: true,
                public_url: Some("https://hub.example.com".into()),
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap();
        let out = String::from_utf8(output).unwrap();
        assert!(outcome.credentials_printed);
        assert!(!outcome.qr_printed);
        assert!(
            env.config.borrow().public,
            "oversized QR must NOT trigger rollback"
        );
        assert!(
            env.restore_calls.borrow().is_empty(),
            "oversized QR must NOT invoke service rollback"
        );
        assert!(
            out.contains(&format!(
                "Admin link: https://hub.example.com/#invite={huge_token}"
            )) && out.contains("Note: Skipped QR code"),
            "expected verified Admin link plus non-fatal QR skip warning:\n{out}"
        );
    }
}

#[test]
fn round26_setup_rollback_preserves_full_restore_service_error_chain() {
    // P3-1: When `restore_service` returns a chained `anyhow::Error` (e.g.,
    // foreign-ownership backup explanation wrapped in `.context("after failed restart (...)")`),
    // BOTH open-mode and authenticated rollback diagnostics MUST format the full
    // error chain (`{e:#}`) so recovery backup paths are never hidden from CLI users!
    let outer = "after failed restart (systemctl restart failed during restore (exit Some(1)))";
    let inner = "Refused to mutate systemd unit com.cryo.hub.test because systemd resolves external FragmentPath '/etc/systemd/user/foreign.service'; backup(s) saved to /tmp/fake.service.cryo-backup.1";

    // 1. Open-mode rollback (`exposure_survives == false`, no Tailscale):
    {
        let mut env = FakeEnv::new();
        env.config_existed_before = true;
        env.voice_exists = true;
        env.config.borrow_mut().public = false;
        env.service_installed = true;
        *env.ready_ok.borrow_mut() = false;
        env.restore_service_err_chain = Some((outer.to_string(), inner.to_string()));
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                no_tailscale: true,
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        let out = String::from_utf8(output).unwrap();
        let combined = format!("{out}\n{msg}");
        assert!(
            combined.contains(outer)
                && combined.contains("foreign.service")
                && combined.contains("backup(s) saved to /tmp/fake.service.cryo-backup.1"),
            "open-mode rollback diagnostic must preserve full error chain & backup path:\n{combined}"
        );
    }

    // 2. Authenticated rollback (`exposure_survives == true`, Tailscale active):
    {
        let mut env = FakeEnv::new();
        env.config_existed_before = true;
        env.voice_exists = true;
        env.config.borrow_mut().public = false;
        env.service_installed = true;
        env.tailscale_id = Some(TailscaleIdentity {
            node_id: "node-1".into(),
            dns_name: "box.tailnet.ts.net".into(),
        });
        *env.tailscale_state.borrow_mut() = TailscaleServeState::AlreadyServing {
            url: "https://box.tailnet.ts.net".into(),
            host: "box.tailnet.ts.net".into(),
        };
        *env.ready_ok.borrow_mut() = false;
        env.restore_service_err_chain = Some((outer.to_string(), inner.to_string()));
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        let out = String::from_utf8(output).unwrap();
        let combined = format!("{out}\n{msg}");
        assert!(
            combined.contains(outer)
                && combined.contains("foreign.service")
                && combined.contains("backup(s) saved to /tmp/fake.service.cryo-backup.1"),
            "public=true rollback diagnostic must preserve full error chain & backup path:\n{combined}"
        );
    }
}

#[cfg(unix)]
#[test]
fn round28_real_setup_env_checked_config_and_voice_ownership_races() {
    use crate::hub::voice::config::{DoubaoVoiceConfig, VoiceConfig};

    let tmp = tempfile::tempdir().unwrap();
    let xdg_cfg = tmp.path().join("xdg-cfg");
    std::fs::create_dir_all(&xdg_cfg).unwrap();
    let _guard = crate::test_support::EnvVarGuard::set_path("XDG_CONFIG_HOME", &xdg_cfg);
    let env = RealSetupEnv {
        service_label: "hub",
    };

    // 1. Checked config creation (`expected = None`) returns exact bytes + `(dev, ino)`
    //    and refuses concurrent replacement during a subsequent `save_config_checked`.
    let mut cfg = HubConfig {
        port: 8765,
        ..Default::default()
    };
    let st1 = env.save_config_checked(&cfg, None).unwrap();
    assert!(st1.file_id.is_some());
    assert_eq!(env.read_config_state().unwrap().as_ref(), Some(&st1));

    let ext_edit = b"# user comment\nhost = \"127.0.0.1\"\nport = 8765\npublic = true\n";
    crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |p: &std::path::Path| {
        let sib = p.with_extension("ext-edit");
        std::fs::write(&sib, ext_edit).unwrap();
        std::fs::rename(&sib, p).unwrap();
    })));
    cfg.port = 9001;
    let err_save = env.save_config_checked(&cfg, Some(&st1)).unwrap_err();
    crate::persistence::set_test_pre_mutate_hook(None);
    assert!(
        crate::persistence::is_file_identity_mismatch(&err_save),
        "concurrent external edit during save_config_checked must abort cleanly: {err_save:#}"
    );
    assert_eq!(std::fs::read(env.config_path()).unwrap(), ext_edit);

    // 2. Checked rollback removal (`remove_config_checked`) refuses to delete a
    //    concurrently replaced config even if bytes were identical, and refuses
    //    in-place edits arriving before isolation.
    let st_ext = env.read_config_state().unwrap().unwrap();
    let cfg_path = env.config_path();
    let sib = cfg_path.with_extension("same-bytes-new-ino");
    std::fs::write(&sib, &st_ext.bytes).unwrap();
    std::fs::rename(&sib, &cfg_path).unwrap();
    let err_rm_ino = env.remove_config_checked(&st_ext).unwrap_err();
    assert!(
        crate::persistence::is_file_identity_mismatch(&err_rm_ino),
        "remove_config_checked must reject different inode with identical bytes: {err_rm_ino:#}"
    );
    assert!(cfg_path.exists());

    // 3. Voice config exclusive creation retains creation `(dev, ino)` + exact bytes;
    //    `remove_voice_config_checked` refuses deletion when a different inode
    //    (even with identical bytes!) replaced `cryohub-voice.toml`, AND removes
    //    cleanly when the exact creation identity + bytes still match.
    let voice_cfg = VoiceConfig {
        doubao: Some(DoubaoVoiceConfig::with_api_key("test-key-123".into())),
        ..VoiceConfig::default()
    };
    let voice_st = env
        .create_voice_config_exclusive_state(&voice_cfg)
        .unwrap()
        .expect("fresh voice config should be created");
    assert!(voice_st.file_id.is_some());
    assert!(
        env.create_voice_config_exclusive_state(&voice_cfg)
            .unwrap()
            .is_none(),
        "second exclusive creation must return Ok(None) without overwriting"
    );

    let voice_path = env.voice_config_path();
    let voice_sib = voice_path.with_extension("replaced-voice");
    std::fs::write(&voice_sib, &voice_st.bytes).unwrap();
    std::fs::rename(&voice_sib, &voice_path).unwrap();
    let err_voice_ino = env.remove_voice_config_checked(&voice_st).unwrap_err();
    assert!(
        crate::persistence::is_file_identity_mismatch(&err_voice_ino),
        "remove_voice_config_checked must reject replaced inode with identical bytes: {err_voice_ino:#}"
    );
    assert!(voice_path.exists());

    // Exact identity + bytes matches and deletes cleanly.
    let (v_bytes, v_id) = crate::persistence::read_regular_file_bounded(
        &voice_path,
        "cryohub-voice.toml",
        crate::persistence::MAX_CONFIG_FILE_BYTES,
    )
    .unwrap()
    .unwrap();
    let current_voice_st = crate::hub::setup::env::ConfigFileState {
        bytes: v_bytes,
        file_id: v_id,
        file_mode: None,
    };
    assert!(env.remove_voice_config_checked(&current_voice_st).unwrap());
    assert!(!voice_path.exists());
}

#[cfg(unix)]
#[test]
fn round29_token_checked_publish_no_rewrite_and_rollback_tailscale_identity_fail_closed() {
    use std::os::unix::fs::MetadataExt;
    let _env_lock = crate::test_support::EnvVarGuard::hold();

    // 1. Round 29 P2-6a: When a valid owner token already exists on disk,
    //    `AuthCtx::mutate_cancellable(|s| s.ensure_owner())` (used by setup)
    //    MUST NOT rewrite the token store (inode, bytes, and mtime untouched).
    {
        let tmp = tempfile::tempdir().unwrap();
        let tok_path = tmp.path().join("cryohub-tokens.json");
        let mut tf = crate::hub::tokens::TokenFile::default();
        let orig_owner = tf.ensure_owner().unwrap();
        crate::hub::tokens::save_tokens(&tok_path, &tf).unwrap();
        let meta_before = std::fs::symlink_metadata(&tok_path).unwrap();
        let bytes_before = std::fs::read(&tok_path).unwrap();

        let ctx = crate::hub::auth::AuthCtx::load(&tok_path).unwrap();
        let returned = ctx
            .mutate_cancellable(Duration::from_secs(2), || false, |s| s.ensure_owner())
            .unwrap();
        assert_eq!(returned, orig_owner);
        let meta_after = std::fs::symlink_metadata(&tok_path).unwrap();
        assert_eq!(
            (meta_after.dev(), meta_after.ino()),
            (meta_before.dev(), meta_before.ino()),
            "P2-6a: unchanged ensure_owner must NOT replace token store inode"
        );
        assert_eq!(std::fs::read(&tok_path).unwrap(), bytes_before);
    }

    // 2. Round 29 P2-6b: External token rotation arriving right before checked
    //    publication of a real mutation MUST fail (`MutateError::Persist`)
    //    WITHOUT overwriting the rotated credential, AND live `AuthCtx` must
    //    immediately honor the rotated credential!
    {
        let tmp = tempfile::tempdir().unwrap();
        let tok_path = tmp.path().join("cryohub-tokens.json");
        let mut tf = crate::hub::tokens::TokenFile::default();
        let orig_owner = tf.ensure_owner().unwrap();
        crate::hub::tokens::save_tokens(&tok_path, &tf).unwrap();

        let rotated_owner = "f".repeat(64);
        assert_ne!(rotated_owner, orig_owner);
        let rotated_json = format!("{{\"owner\":\"{rotated_owner}\",\"invites\":[]}}");
        let tok_for_hook = tok_path.clone();
        let rotated_for_hook = rotated_json.clone();
        crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |p: &std::path::Path| {
            if p == tok_for_hook {
                let sib = p.with_extension("rotated");
                std::fs::write(&sib, &rotated_for_hook).unwrap();
                std::fs::rename(&sib, p).unwrap();
            }
        })));

        let ctx = crate::hub::auth::AuthCtx::load(&tok_path).unwrap();
        let res = ctx.mutate(|s| s.create_invite("raced", vec!["c1".into()]));
        crate::persistence::set_test_pre_mutate_hook(None);
        assert!(
            matches!(res, Err(crate::hub::auth::MutateError::Persist(_))),
            "P2-6b: external rotation before publication must fail MutateError::Persist: {res:?}"
        );
        let on_disk = crate::hub::tokens::load_tokens(&tok_path).unwrap();
        assert_eq!(
            on_disk.owner.as_deref(),
            Some(rotated_owner.as_str()),
            "P2-6b: external rotated owner token MUST NOT be overwritten!"
        );
        assert!(
            on_disk.invites.is_empty(),
            "P2-6b: aborted invite mutation must not reach disk"
        );
        assert_eq!(
            ctx.resolve(&rotated_owner),
            Some(crate::hub::tokens::Role::Owner),
            "P2-6b: live AuthCtx must immediately refresh to rotated credential"
        );
        assert_eq!(
            ctx.resolve(&orig_owner),
            None,
            "P2-6b: revoked/rotated original owner token must no longer authenticate"
        );
    }

    // 3. Round 29 P2-8: Open-mode rollback where expected Tailscale identity
    //    (a) disappears (`Unavailable`) OR (b) switches profiles (`Available(other)`)
    //    after a previously clean (`Inactive`) inspection MUST fail closed
    //    (`exposure_survives = true`, keep `public = true`, force `--public` on
    //    restored service)!
    for (case_label, second_id, expected_note) in [
        (
            "Tailscale disappears during final rollback",
            None,
            "Tailscale became unavailable",
        ),
        (
            "Tailscale profile switches during final rollback",
            Some(TailscaleIdentity {
                node_id: "node-other".into(),
                dns_name: "other-box.tail999.ts.net".into(),
            }),
            "active Tailscale profile changed",
        ),
    ] {
        let mut env = FakeEnv::new();
        env.config_existed_before = true;
        env.voice_exists = true;
        env.config.borrow_mut().public = false;
        env.service_installed = true;
        *env.ready_ok.borrow_mut() = false;
        let orig_id = TailscaleIdentity {
            node_id: "node-orig".into(),
            dns_name: "orig-box.tail123.ts.net".into(),
        };
        env.tailscale_id = second_id.clone();
        env.tailscale_id_queue
            .borrow_mut()
            .push_back(Some(orig_id.clone()));
        env.tailscale_id_queue.borrow_mut().push_back(Some(orig_id));
        env.tailscale_id_queue.borrow_mut().push_back(second_id);
        *env.tailscale_state.borrow_mut() = TailscaleServeState::Available;

        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap_err();
        let err_msg = format!("{err:#}");
        let out_str = String::from_utf8(output).unwrap();
        let combined = format!("{out_str}\n{err_msg}");
        assert!(
            env.config.borrow().public,
            "P2-8 ({case_label}): must retain public = true instead of restoring open mode!\n{combined}"
        );
        let restores = env.restore_calls.borrow().clone();
        assert!(
            !restores.is_empty() && restores.iter().all(|&(_, force_public)| force_public),
            "P2-8 ({case_label}): restored service MUST force --public, got restores={restores:?}\n{combined}"
        );
        assert!(
            combined.contains(expected_note),
            "P2-8 ({case_label}): rollback report must mention `{expected_note}`, got:\n{combined}"
        );
    }
}

#[cfg(unix)]
#[test]
fn round30_token_isolate_fail_swap_back_partial_publish_ts_mid_inspect_and_bind_host() {
    let _env_lock = crate::test_support::EnvVarGuard::hold();
    // 1a. Round 30 P1-2: External token rotation with `set_test_fail_swap_back(true)`
    //     MUST still protect the rotated store in place (isolate-before-publish
    //     never exposes the stale draft at `tok_path`!) and never reactivate
    //     the original credential.
    {
        let tmp = tempfile::tempdir().unwrap();
        let tok_path = tmp.path().join("cryohub-tokens.json");
        let mut tf = crate::hub::tokens::TokenFile::default();
        let orig_owner = tf.ensure_owner().unwrap();
        crate::hub::tokens::save_tokens(&tok_path, &tf).unwrap();

        let rotated_owner = "e".repeat(64);
        assert_ne!(rotated_owner, orig_owner);
        let rotated_json = format!("{{\"owner\":\"{rotated_owner}\",\"invites\":[]}}");
        let tok_for_hook = tok_path.clone();
        let rotated_for_hook = rotated_json.clone();
        crate::persistence::set_test_fail_swap_back(true);
        crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |p: &std::path::Path| {
            if p == tok_for_hook {
                let sib = p.with_extension("rotated-sb");
                std::fs::write(&sib, &rotated_for_hook).unwrap();
                std::fs::rename(&sib, p).unwrap();
            }
        })));

        let ctx = crate::hub::auth::AuthCtx::load(&tok_path).unwrap();
        let res = ctx.mutate(|s| s.create_invite("raced-sb", vec!["c1".into()]));
        crate::persistence::set_test_fail_swap_back(false);
        crate::persistence::set_test_pre_mutate_hook(None);
        let persist_err = match res {
            Err(crate::hub::auth::MutateError::Persist(e)) => e,
            other => panic!("P1-2a: expected MutateError::Persist, got {other:?}"),
        };
        assert!(
            crate::persistence::is_file_identity_mismatch(&persist_err),
            "P1-2a: isolate-before-publish must cleanly reject rotation even with fail_swap_back=true: {persist_err:#}"
        );
        let on_disk = crate::hub::tokens::load_tokens(&tok_path).unwrap();
        assert_eq!(on_disk.owner.as_deref(), Some(rotated_owner.as_str()));
        assert_eq!(
            ctx.resolve(&rotated_owner),
            Some(crate::hub::tokens::Role::Owner)
        );
        assert_eq!(ctx.resolve(&orig_owner), None);
    }

    // 1b. Round 30 P1-2: Third concurrent writer occupying `tok_path` before
    //     displaced restoration (`PartialPublishMismatchError`) MUST cause
    //     `AuthCtx` to fail CLOSED (never reactivating stale credentials!),
    //     preserve the displaced rotated file, and report partial publication
    //     (NOT "no change was made").
    {
        let tmp = tempfile::tempdir().unwrap();
        let tok_path = tmp.path().join("cryohub-tokens.json");
        let mut tf = crate::hub::tokens::TokenFile::default();
        let orig_owner = tf.ensure_owner().unwrap();
        crate::hub::tokens::save_tokens(&tok_path, &tf).unwrap();

        let rotated_owner = "d".repeat(64);
        let third_owner = "c".repeat(64);
        let tok_hook1 = tok_path.clone();
        let rotated_json = format!("{{\"owner\":\"{rotated_owner}\",\"invites\":[]}}");
        crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |p: &std::path::Path| {
            if p == tok_hook1 {
                let sib = p.with_extension("rot-1");
                std::fs::write(&sib, &rotated_json).unwrap();
                std::fs::rename(&sib, p).unwrap();
            }
        })));
        let tok_hook2 = tok_path.clone();
        let third_json = format!("{{\"owner\":\"{third_owner}\",\"invites\":[]}}");
        crate::persistence::set_test_pre_restore_hook(Some(Box::new(
            move |p: &std::path::Path| {
                if p == tok_hook2 {
                    // Occupy `tok_path` right after isolation so restoring `aside` cannot reclaim it.
                    std::fs::write(p, &third_json).unwrap();
                }
            },
        )));

        let ctx = crate::hub::auth::AuthCtx::load(&tok_path).unwrap();
        let res = ctx.mutate(|s| s.create_invite("raced-third", vec!["c1".into()]));
        crate::persistence::set_test_pre_mutate_hook(None);
        crate::persistence::set_test_pre_restore_hook(None);
        let persist_err = match res {
            Err(crate::hub::auth::MutateError::Persist(e)) => e,
            other => panic!("P1-2b: expected MutateError::Persist, got {other:?}"),
        };
        let pm = crate::persistence::partial_publish_mismatch(&persist_err)
            .expect("P1-2b: 3rd writer conflict must return PartialPublishMismatchError");
        assert!(
            pm.staged_still_at_dest.is_none(),
            "P1-2b: isolate-before-publish must NEVER leave stale draft at destination"
        );
        let displaced = pm.displaced_path.as_ref().expect("must preserve displaced");
        assert!(
            std::fs::read_to_string(displaced)
                .unwrap()
                .contains(&rotated_owner),
            "P1-2b: displaced rotated store must be preserved intact"
        );
        // `AuthCtx` MUST remain fail-closed against BOTH `orig_owner` AND the
        // disputed `third_owner` across repeated `resolve()` calls until a
        // distinct verified replacement file appears on disk (Round 31 P1-1)!
        assert_eq!(ctx.resolve(&orig_owner), None);
        assert_eq!(
            ctx.resolve(&third_owner),
            None,
            "P1-1: disputed third-writer token file MUST remain rejected on first resolve()"
        );
        assert_eq!(
            ctx.resolve(&third_owner),
            None,
            "P1-1: disputed third-writer token file MUST remain rejected on subsequent resolve()"
        );
        assert_eq!(ctx.resolve(&rotated_owner), None);
        // Once an operator writes a fresh verified replacement file (new inode),
        // `AuthCtx` automatically recovers cleanly!
        let fourth_owner = "b".repeat(64);
        let fourth_json = format!("{{\"owner\":\"{fourth_owner}\",\"invites\":[]}}");
        let fresh_sib = tok_path.with_extension("fresh-resolved");
        std::fs::write(&fresh_sib, &fourth_json).unwrap();
        std::fs::rename(&fresh_sib, &tok_path).unwrap();
        assert_eq!(
            ctx.resolve(&fourth_owner),
            Some(crate::hub::tokens::Role::Owner),
            "P1-1: independently replaced token store must recover cleanly"
        );
        assert_eq!(ctx.resolve(&third_owner), None);
        let err_ctx = crate::hub::auth::persist_error_context(&persist_err);
        assert!(
            !err_ctx.contains("no change was made"),
            "P1-2b: partial publish error context must NOT claim 'no change was made': {err_ctx}"
        );
    }

    // 2a. Round 30 P2-8 (ordinary open-mode rollback): Tailscale profile
    //     switches MID-INSPECTION (matches BEFORE `tailscale_serve_inspection`,
    //     changes AFTER) -> MUST fail closed (`public = true`, `force_public = true`)!
    {
        let mut env = FakeEnv::new();
        env.config_existed_before = true;
        env.voice_exists = true;
        env.config.borrow_mut().public = false;
        env.service_installed = true;
        *env.ready_ok.borrow_mut() = false;
        let orig_id = TailscaleIdentity {
            node_id: "node-orig".into(),
            dns_name: "orig-box.tail123.ts.net".into(),
        };
        let other_id = TailscaleIdentity {
            node_id: "node-other".into(),
            dns_name: "other-box.tail999.ts.net".into(),
        };
        env.tailscale_id = Some(other_id.clone());
        // Calls: 1) pre-mut probe before, 2) pre-mut probe after, 3) rollback pre-inspect -> orig_id,
        // 4) rollback post-inspect -> other_id!
        for _ in 0..3 {
            env.tailscale_id_queue
                .borrow_mut()
                .push_back(Some(orig_id.clone()));
        }
        env.tailscale_id_queue
            .borrow_mut()
            .push_back(Some(other_id));
        *env.tailscale_state.borrow_mut() = TailscaleServeState::Available;

        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap_err();
        let combined = format!("{}\n{err:#}", String::from_utf8(output).unwrap());
        assert!(
            env.config.borrow().public,
            "P2-8 ordinary mid-inspection switch must retain public = true:\n{combined}"
        );
        let restores = env.restore_calls.borrow().clone();
        assert!(
            !restores.is_empty() && restores.iter().all(|&(_, fp)| fp),
            "P2-8 ordinary mid-inspection switch must force --public: {restores:?}\n{combined}"
        );
        assert!(
            combined.contains("during final open-mode rollback inspection"),
            "P2-8 ordinary mid-inspection switch must report post-inspection identity drift:\n{combined}"
        );
    }

    // 2b. Round 30 P2-8 (attempted-Serve rollback): `serve_attempted_by_us = true`
    //     and Tailscale profile switches MID-INSPECTION during rollback -> MUST
    //     fail closed (`public = true`, `force_public = true`)!
    {
        let mut env = FakeEnv::new();
        env.config_existed_before = true;
        env.voice_exists = true;
        env.config.borrow_mut().public = false;
        env.service_installed = true;
        env.cancel_on_tailscale_enable = true;
        env.activate_sets_serving = false;
        let orig_id = TailscaleIdentity {
            node_id: "node-orig".into(),
            dns_name: "orig-box.tail123.ts.net".into(),
        };
        let other_id = TailscaleIdentity {
            node_id: "node-other".into(),
            dns_name: "other-box.tail999.ts.net".into(),
        };
        env.tailscale_id = Some(orig_id);
        // Switch profile specifically inside rollback's `tailscale_serve_inspection`
        // AFTER `enable_tailscale_serve` ran (phase-driven, Round 31 P3-2)!
        *env.tailscale_id_on_serve_inspect_after_enable.borrow_mut() = Some(Some(other_id));
        *env.tailscale_state.borrow_mut() = TailscaleServeState::Available;

        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                tailscale: true,
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap_err();
        let combined = format!("{}\n{err:#}", String::from_utf8(output).unwrap());
        assert_eq!(
            env.tailscale_enable_calls.borrow().len(),
            1,
            "P2-8/P3-2: attempted-Serve test MUST actually invoke enable_tailscale_serve:\n{combined}"
        );
        assert!(
            env.config.borrow().public,
            "P2-8 attempted-Serve mid-inspection switch must retain public = true:\n{combined}"
        );
        let restores = env.restore_calls.borrow().clone();
        assert!(
            !restores.is_empty() && restores.iter().all(|&(_, fp)| fp),
            "P2-8 attempted-Serve mid-inspection switch must force --public: {restores:?}\n{combined}"
        );
        assert!(
            combined.contains("during final Serve rollback inspection"),
            "P2-8 attempted-Serve mid-inspection switch must report post-inspection identity drift:\n{combined}"
        );
    }

    // 3. Round 30 P3-1: Unsupported non-IP DNS bind host in `cryohub.toml` MUST
    //    be rejected cleanly BEFORE saving config or mutating/restarting service!
    {
        let mut env = FakeEnv::new();
        env.config_existed_before = true;
        env.voice_exists = true;
        env.config.borrow_mut().host = "mybox.local".into();
        env.service_installed = true;

        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                no_tailscale: true,
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("non-IP bind host"),
            "P3-1: expected non-IP bind host error, got: {err:#}"
        );
        assert_eq!(
            *env.save_calls.borrow(),
            0,
            "P3-1: must NOT save cryohub.toml before rejecting unsupported bind host"
        );
        assert!(
            env.service_calls.borrow().is_empty(),
            "P3-1: must NOT mutate/restart service before rejecting unsupported bind host"
        );
    }
}

#[cfg(unix)]
#[test]
fn round31_token_tx_recovery_ts_profile_rechecks_and_early_bind_validation() {
    let _env_lock = crate::test_support::EnvVarGuard::hold();

    // 1. Round 31 P2-10: Interrupted token-store isolation transaction:
    //    (a) Valid `tx_dir/orig` with missing `tok_path` -> `load_tokens` MUST NOT
    //        return empty store; `AuthCtx::load` MUST recover exact owner + invites
    //        + revocations back to `tok_path` and remove `tx_dir`!
    {
        let tmp = tempfile::tempdir().unwrap();
        let tok_path = tmp.path().join("cryohub-tokens.json");
        let mut tf = crate::hub::tokens::TokenFile::default();
        let orig_owner = tf.ensure_owner().unwrap();
        let invite = tf.create_invite("lab", vec!["c1".into()]).unwrap();
        let revoked = tf.create_invite("old", vec!["c0".into()]).unwrap();
        assert!(tf.revoke("old"));
        crate::hub::tokens::save_tokens(&tok_path, &tf).unwrap();

        // Simulate crash after isolating `tok_path` -> `tx_dir/orig` before publication.
        let tx_dir = crate::hub::tokens::tokens_tx_dir(&tok_path);
        std::fs::create_dir(&tx_dir).unwrap();
        std::fs::rename(&tok_path, tx_dir.join("orig")).unwrap();
        assert!(!tok_path.exists());

        let load_err = crate::hub::tokens::load_tokens(&tok_path).unwrap_err();
        assert!(
            format!("{load_err:#}").contains("interrupted token store transaction"),
            "P2-10: load_tokens must refuse empty store when tx_dir exists: {load_err:#}"
        );

        let ctx = crate::hub::auth::AuthCtx::load(&tok_path).unwrap();
        assert!(
            tok_path.exists(),
            "P2-10: AuthCtx::load must restore tok_path"
        );
        assert!(
            !tx_dir.exists(),
            "P2-10: AuthCtx::load must remove recovered tx_dir"
        );
        assert_eq!(
            ctx.resolve(&orig_owner),
            Some(crate::hub::tokens::Role::Owner),
            "P2-10: recovered store must preserve original owner"
        );
        assert!(
            matches!(
                ctx.resolve(&invite.token),
                Some(crate::hub::tokens::Role::Invite { .. })
            ),
            "P2-10: recovered store must preserve invites"
        );
        assert_eq!(
            ctx.resolve(&revoked.token),
            None,
            "P2-10: recovered store must keep revoked invite revoked"
        );
        let loaded = crate::hub::tokens::load_tokens(&tok_path).unwrap();
        assert!(
            loaded
                .invites
                .iter()
                .any(|i| i.name == "old" && i.revoked_at.is_some()),
            "P2-10: recovered store must preserve revocation tombstone"
        );
    }

    //    (b) Unresolved transaction markers (empty `tx_dir`, ambiguous both-present,
    //        corrupt `tx_dir/orig`) -> MUST refuse automatic initialization!
    {
        // Empty tx_dir with tok_path absent
        let tmp = tempfile::tempdir().unwrap();
        let tok_path = tmp.path().join("cryohub-tokens.json");
        let tx_dir = crate::hub::tokens::tokens_tx_dir(&tok_path);
        std::fs::create_dir(&tx_dir).unwrap();
        let err = crate::hub::auth::AuthCtx::load(&tok_path)
            .err()
            .expect("empty tx_dir must fail");
        assert!(
            format!("{err:#}").contains("interrupted token transaction"),
            "P2-10: empty tx_dir must fail loudly: {err:#}"
        );
        assert!(
            !tok_path.exists(),
            "P2-10: must NOT auto-create tok_path on unresolved tx"
        );

        // Ambiguous: both tok_path and tx_dir/orig exist
        let mut tf = crate::hub::tokens::TokenFile::default();
        let _ = tf.ensure_owner().unwrap();
        crate::hub::tokens::save_tokens(&tok_path, &tf).unwrap();
        std::fs::copy(&tok_path, tx_dir.join("orig")).unwrap();
        let err_ambig = crate::hub::auth::AuthCtx::load(&tok_path)
            .err()
            .expect("ambiguous tx_dir must fail");
        assert!(
            format!("{err_ambig:#}").contains("ambiguous")
                || format!("{err_ambig:#}").contains("both"),
            "P2-10: both live and tx_dir/orig must fail loudly: {err_ambig:#}"
        );

        // Corrupt tx_dir/orig with tok_path absent
        std::fs::remove_file(&tok_path).unwrap();
        std::fs::write(tx_dir.join("orig"), b"{not valid json").unwrap();
        let err_corrupt = crate::hub::auth::AuthCtx::load(&tok_path)
            .err()
            .expect("corrupt tx_dir must fail");
        assert!(
            format!("{err_corrupt:#}").contains("invalid")
                || format!("{err_corrupt:#}").contains("interrupted"),
            "P2-10: corrupt tx_dir/orig must fail loudly: {err_corrupt:#}"
        );
        assert!(!tok_path.exists());
    }

    //    (c) Round 32 P2-1: `ensure_owner_token_at()` (public startup & `cryohub start`)
    //        MUST seamlessly recover an interrupted transaction instead of failing
    //        on the `load_tokens()` fast path!
    {
        let tmp = tempfile::tempdir().unwrap();
        let tok_path = tmp.path().join("cryohub-tokens.json");
        let mut tf = crate::hub::tokens::TokenFile::default();
        let orig_owner = tf.ensure_owner().unwrap();
        crate::hub::tokens::save_tokens(&tok_path, &tf).unwrap();

        let tx_dir = crate::hub::tokens::tokens_tx_dir(&tok_path);
        std::fs::create_dir(&tx_dir).unwrap();
        std::fs::rename(&tok_path, tx_dir.join("orig")).unwrap();
        assert!(!tok_path.exists());

        let created = crate::hub::ensure_owner_token_at(&tok_path).unwrap();
        assert_eq!(
            created, None,
            "P2-1: ensure_owner_token_at must recover existing owner without minting a new one"
        );
        assert!(tok_path.exists() && !tx_dir.exists());
        let recovered = crate::hub::tokens::load_tokens(&tok_path).unwrap();
        assert_eq!(recovered.owner.as_deref(), Some(orig_owner.as_str()));
    }

    //    (d) Round 32 P2-2: Interrupted transaction recovery via
    //        `AuthCtx::mutate_at_cancellable` MUST honor BOTH cancellation AND
    //        timeout while the token lock is held by a stalled writer!
    {
        let tmp = tempfile::tempdir().unwrap();
        let tok_path = tmp.path().join("cryohub-tokens.json");
        let mut tf = crate::hub::tokens::TokenFile::default();
        let orig_owner = tf.ensure_owner().unwrap();
        crate::hub::tokens::save_tokens(&tok_path, &tf).unwrap();

        let tx_dir = crate::hub::tokens::tokens_tx_dir(&tok_path);
        std::fs::create_dir(&tx_dir).unwrap();
        std::fs::rename(&tok_path, tx_dir.join("orig")).unwrap();

        let lock_path = crate::hub::tokens::tokens_lock_path(&tok_path);
        let held_lock = crate::persistence::FileLock::lock_exclusive(&lock_path).unwrap();

        // Immediate cancellation returns quickly without blocking.
        let t0 = std::time::Instant::now();
        let cancel_res = crate::hub::auth::AuthCtx::mutate_at_cancellable(
            &tok_path,
            Duration::from_secs(5),
            || true,
            |s| s.ensure_owner(),
        );
        assert!(cancel_res.is_err(), "P2-2: cancelled recovery must fail");
        assert!(
            t0.elapsed() < Duration::from_secs(1),
            "P2-2: cancelled recovery must return promptly, took {:?}",
            t0.elapsed()
        );

        // Bounded timeout returns within deadline while lock is held.
        let t1 = std::time::Instant::now();
        let timeout_res = crate::hub::auth::AuthCtx::mutate_at_cancellable(
            &tok_path,
            Duration::from_millis(120),
            || false,
            |s| s.ensure_owner(),
        );
        assert!(timeout_res.is_err(), "P2-2: stalled lock must time out");
        assert!(
            t1.elapsed() < Duration::from_secs(2),
            "P2-2: timeout must be bounded, took {:?}",
            t1.elapsed()
        );

        // Once the stalled lock is released, single-lock recovery + ensure_owner succeeds!
        drop(held_lock);
        let owner = crate::hub::auth::AuthCtx::mutate_at_cancellable(
            &tok_path,
            Duration::from_secs(2),
            || false,
            |s| s.ensure_owner(),
        )
        .unwrap();
        assert_eq!(owner, orig_owner);
        assert!(tok_path.exists() && !tx_dir.exists());
    }

    //    (e) Round 33 P2-5: Completed publication leaving a stale EMPTY `tx_dir`
    //        alongside a valid live token store MUST self-heal cleanly, while a
    //        non-empty `tx_dir/orig` alongside live store MUST STILL fail!
    {
        let tmp = tempfile::tempdir().unwrap();
        let tok_path = tmp.path().join("cryohub-tokens.json");
        let mut tf = crate::hub::tokens::TokenFile::default();
        let orig_owner = tf.ensure_owner().unwrap();
        crate::hub::tokens::save_tokens(&tok_path, &tf).unwrap();

        let tx_dir = crate::hub::tokens::tokens_tx_dir(&tok_path);
        std::fs::create_dir(&tx_dir).unwrap();
        assert!(tok_path.exists() && tx_dir.exists());

        assert_eq!(crate::hub::ensure_owner_token_at(&tok_path).unwrap(), None);
        assert!(
            !tx_dir.exists(),
            "P2-5: empty stale tx_dir alongside valid live store must be cleaned up"
        );
        assert_eq!(
            crate::hub::tokens::load_tokens(&tok_path)
                .unwrap()
                .owner
                .as_deref(),
            Some(orig_owner.as_str())
        );

        // Non-empty ambiguous tx_dir (both live store and tx_dir/orig exist) MUST still fail!
        std::fs::create_dir(&tx_dir).unwrap();
        std::fs::copy(&tok_path, tx_dir.join("orig")).unwrap();
        assert!(
            crate::hub::ensure_owner_token_at(&tok_path).is_err(),
            "P2-5: non-empty tx_dir/orig alongside live store must remain rejected"
        );
    }

    //    (f) Round 33 P2-6: Concurrent in-progress token transaction holding the
    //        exclusive lock while `tok_path` is briefly isolated -> startup
    //        `ensure_owner_token_at` and `AuthCtx::load` MUST wait for the lock
    //        and read the newly published store cleanly instead of failing!
    {
        let tmp = tempfile::tempdir().unwrap();
        let tok_path = tmp.path().join("cryohub-tokens.json");
        let mut tf = crate::hub::tokens::TokenFile::default();
        let _orig_owner = tf.ensure_owner().unwrap();
        crate::hub::tokens::save_tokens(&tok_path, &tf).unwrap();

        let tx_dir = crate::hub::tokens::tokens_tx_dir(&tok_path);
        let lock_path = crate::hub::tokens::tokens_lock_path(&tok_path);
        let writer_lock = crate::persistence::FileLock::lock_exclusive(&lock_path).unwrap();
        // Simulate mid-isolation: live path moved to tx_dir/orig while writer holds lock.
        std::fs::create_dir(&tx_dir).unwrap();
        std::fs::rename(&tok_path, tx_dir.join("orig")).unwrap();

        let new_owner = "f".repeat(64);
        let tok_for_writer = tok_path.clone();
        let tx_for_writer = tx_dir.clone();
        let new_owner_for_writer = new_owner.clone();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            let next_tf = crate::hub::tokens::TokenFile {
                owner: Some(new_owner_for_writer),
                ..Default::default()
            };
            let json = serde_json::to_string_pretty(&next_tf).unwrap();
            std::fs::write(&tok_for_writer, json).unwrap();
            std::fs::remove_file(tx_for_writer.join("orig")).unwrap();
            std::fs::remove_dir(&tx_for_writer).unwrap();
            drop(writer_lock);
        });

        assert_eq!(
            crate::hub::ensure_owner_token_at(&tok_path).unwrap(),
            None,
            "P2-6: startup ensure_owner_token_at must synchronize cleanly with concurrent transaction"
        );
        let ctx = crate::hub::auth::AuthCtx::load(&tok_path).unwrap();
        assert_eq!(
            ctx.resolve(&new_owner),
            Some(crate::hub::tokens::Role::Owner),
            "P2-6: AuthCtx::load must observe published store after concurrent transaction"
        );
        writer.join().unwrap();
    }

    //    (f2) Round 34 P2-1: Deterministic race interleavings for token startup:
    //         1. Reader observes missing `tok_path` + `tx_dir` (`TokenTransactionInProgressError`),
    //            then writer completes & deletes `tx_dir` BEFORE retry guard runs ->
    //            BOTH `AuthCtx::load` and `ensure_owner_token_at` MUST still retry under
    //            the exclusive lock and observe the published store!
    //         2. Optimistic read succeeds on old store, then concurrent writer isolates
    //            `tok_path` before post-read check -> `AuthCtx::load` rechecks and waits!
    //         3. Concurrent creator writes an owner right after `ensure_owner_token_at`'s
    //            optimistic check sees missing store -> locked mutation MUST observe
    //            existing owner and return `Ok(None)` without overwriting or re-announcing!
    {
        // (1) Marker disappears between optimistic error and retry guard.
        let tmp = tempfile::tempdir().unwrap();
        let tok_path = tmp.path().join("cryohub-tokens.json");
        let mut tf = crate::hub::tokens::TokenFile::default();
        let _orig_owner = tf.ensure_owner().unwrap();
        crate::hub::tokens::save_tokens(&tok_path, &tf).unwrap();
        let new_owner = "d".repeat(64);
        let new_owner_json = format!("{{\"owner\":\"{new_owner}\",\"invites\":[]}}");

        // Exercise `AuthCtx::load` through the exact 5-step interleaving.
        let json_for_after = new_owner_json.clone();
        crate::hub::auth::set_test_before_optimistic_load_hook(Some(Box::new(|p| {
            let tx = crate::hub::tokens::tokens_tx_dir(p);
            std::fs::create_dir(&tx).unwrap();
            std::fs::rename(p, tx.join("orig")).unwrap();
        })));
        crate::hub::auth::set_test_after_optimistic_load_hook(Some(Box::new(move |p| {
            let tx = crate::hub::tokens::tokens_tx_dir(p);
            std::fs::write(p, &json_for_after).unwrap();
            std::fs::remove_file(tx.join("orig")).unwrap();
            std::fs::remove_dir(&tx).unwrap();
        })));
        let ctx = crate::hub::auth::AuthCtx::load(&tok_path).unwrap();
        assert_eq!(
            ctx.resolve(&new_owner),
            Some(crate::hub::tokens::Role::Owner),
            "P2-1: AuthCtx::load must retry even after tx_dir disappears before retry guard"
        );

        // Exercise `ensure_owner_token_at` through the exact same 5-step interleaving.
        let json_for_after2 = new_owner_json.clone();
        crate::hub::auth::set_test_before_optimistic_load_hook(Some(Box::new(|p| {
            let tx = crate::hub::tokens::tokens_tx_dir(p);
            std::fs::create_dir(&tx).unwrap();
            std::fs::rename(p, tx.join("orig")).unwrap();
        })));
        crate::hub::auth::set_test_after_optimistic_load_hook(Some(Box::new(move |p| {
            let tx = crate::hub::tokens::tokens_tx_dir(p);
            std::fs::write(p, &json_for_after2).unwrap();
            std::fs::remove_file(tx.join("orig")).unwrap();
            std::fs::remove_dir(&tx).unwrap();
        })));
        assert_eq!(
            crate::hub::ensure_owner_token_at(&tok_path).unwrap(),
            None,
            "P2-1: ensure_owner_token_at must retry even after tx_dir disappears"
        );

        // (2) Successful optimistic read followed by a concurrent transaction starting
        //     before the post-read check -> `AuthCtx::load` must wait and see the new owner.
        let rotated_owner = "e".repeat(64);
        let rotated_json = format!("{{\"owner\":\"{rotated_owner}\",\"invites\":[]}}");
        let writer_handle: std::sync::Arc<std::sync::Mutex<Option<std::thread::JoinHandle<()>>>> =
            std::sync::Arc::new(std::sync::Mutex::new(None));
        let wh_for_hook = std::sync::Arc::clone(&writer_handle);
        crate::hub::auth::set_test_after_optimistic_load_hook(Some(Box::new(move |p| {
            let lock_path = crate::hub::tokens::tokens_lock_path(p);
            let wlock = crate::persistence::FileLock::lock_exclusive(&lock_path).unwrap();
            let tx = crate::hub::tokens::tokens_tx_dir(p);
            std::fs::create_dir(&tx).unwrap();
            std::fs::rename(p, tx.join("orig")).unwrap();
            let p_owned = p.to_path_buf();
            let j = rotated_json.clone();
            let handle = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                std::fs::write(&p_owned, &j).unwrap();
                std::fs::remove_file(tx.join("orig")).unwrap();
                std::fs::remove_dir(&tx).unwrap();
                drop(wlock);
            });
            *wh_for_hook.lock().unwrap() = Some(handle);
        })));
        let ctx_rot = crate::hub::auth::AuthCtx::load(&tok_path).unwrap();
        // Round 35 P3-1: assert directly against the constructor's unsynchronized
        // initial in-memory store BEFORE joining the writer or calling `resolve()`
        // (which triggers `sync()` and could mask a missing post-read check)!
        assert_eq!(
            ctx_rot.store.read().unwrap().owner.as_deref(),
            Some(rotated_owner.as_str()),
            "P2-1/P3-1: AuthCtx::load constructor itself must synchronize and populate the published owner"
        );
        if let Some(h) = writer_handle.lock().unwrap().take() {
            h.join().unwrap();
        }
        assert_eq!(
            ctx_rot.resolve(&rotated_owner),
            Some(crate::hub::tokens::Role::Owner),
            "P2-1: post-read recheck must synchronize and observe concurrent publication"
        );

        // (2b) Round 36 P3-4: 100% deterministic (no sleep) regular-file replacement
        //      that completes and removes `tx_dir` synchronously INSIDE the post-read
        //      hook -> `disk_stamp_of(path) != stamp` MUST detect the change and
        //      re-read under lock so `ctx_det.store` has the new owner immediately!
        let det_owner = "9".repeat(64);
        let det_json = format!("{{\"owner\":\"{det_owner}\",\"invites\":[]}}");
        crate::hub::auth::set_test_after_optimistic_load_hook(Some(Box::new(move |p| {
            let tmp_new = p.with_extension("det-new");
            std::fs::write(&tmp_new, &det_json).unwrap();
            std::fs::rename(&tmp_new, p).unwrap();
        })));
        let ctx_det = crate::hub::auth::AuthCtx::load(&tok_path).unwrap();
        assert_eq!(
            ctx_det.store.read().unwrap().owner.as_deref(),
            Some(det_owner.as_str()),
            "P3-4: deterministic regular-file replacement inside post-read hook must be observed by AuthCtx::load constructor"
        );

        // (3) Round 35 P3-1: Start with an existing valid ownerless store so the
        //     optimistic read succeeds with `owner: None`, then publish a peer
        //     owner IMMEDIATELY BEFORE the locked mutation acquires the exclusive
        //     lock -> locked mutation MUST observe the peer owner and return `Ok(None)`!
        let fresh_tok = tmp.path().join("concurrent-create-tokens.json");
        std::fs::write(&fresh_tok, "{\"owner\":null,\"invites\":[]}").unwrap();
        let peer_owner = "c".repeat(64);
        let peer_json = format!("{{\"owner\":\"{peer_owner}\",\"invites\":[]}}");
        let reached_mutate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reached_for_hook = std::sync::Arc::clone(&reached_mutate);
        crate::hub::auth::set_test_before_mutate_lock_hook(Some(Box::new(move |p| {
            reached_for_hook.store(true, std::sync::atomic::Ordering::SeqCst);
            std::fs::write(p, &peer_json).unwrap();
        })));
        let created = crate::hub::ensure_owner_token_at(&fresh_tok).unwrap();
        assert!(
            reached_mutate.load(std::sync::atomic::Ordering::SeqCst),
            "P3-1: test must actually reach the locked mutation inside ensure_owner_token_at"
        );
        assert_eq!(
            created, None,
            "P2-1: ensure_owner_token_at must return Ok(None) when a peer created the owner before locked mutation"
        );
        let loaded_after = crate::hub::tokens::load_tokens(&fresh_tok).unwrap();
        assert_eq!(
            loaded_after.owner.as_deref(),
            Some(peer_owner.as_str()),
            "P2-1: peer-created owner must remain intact"
        );
    }

    //    (h) Round 34 P2-5: Fault-injected post-publication cleanup failures
    //        (failed `orig` removal AND failed `tx_dir` removal) MUST surface an
    //        explicit post-publication error (`PartialPublishMismatchError`) rather
    //        than silently returning `Ok(())` with a leftover transaction marker!
    #[cfg(unix)]
    {
        // (h1) Failed `orig` removal leaves live store + `tx_dir/orig`.
        let tmp = tempfile::tempdir().unwrap();
        let tok_path = tmp.path().join("cryohub-tokens.json");
        let mut tf = crate::hub::tokens::TokenFile::default();
        let orig_owner = tf.ensure_owner().unwrap();
        crate::hub::tokens::save_tokens(&tok_path, &tf).unwrap();

        let ctx = crate::hub::auth::AuthCtx::load(&tok_path).unwrap();
        crate::persistence::set_test_force_exchange_fallback(true);
        crate::persistence::set_test_fail_aside_file_remove(true);
        let res = ctx.mutate(|store| {
            let _ = store.create_invite("cleanup-orig-fail", Vec::new())?;
            Ok(())
        });
        crate::persistence::set_test_force_exchange_fallback(false);
        crate::persistence::set_test_fail_aside_file_remove(false);

        let persist_err = match res {
            Err(crate::hub::auth::MutateError::Persist(e)) => e,
            other => panic!("P2-5 (orig): expected MutateError::Persist, got {other:?}"),
        };
        let pm = crate::persistence::partial_publish_mismatch(&persist_err)
            .expect("P2-5 (orig): failed orig removal must return PartialPublishMismatchError");
        assert!(
            pm.staged_still_at_dest.is_some() && pm.displaced_path.is_some(),
            "P2-5 (orig): error must identify both installed destination and remaining tx dir: {pm}"
        );
        let err_ctx = crate::hub::auth::persist_error_context(&persist_err);
        assert!(
            err_ctx.contains("may have installed the new store")
                && !err_ctx.contains("no change was made"),
            "P2-5 (orig): persist_error_context must communicate possible installation: {err_ctx}"
        );
        assert_eq!(
            ctx.resolve(&orig_owner),
            None,
            "P2-5 (orig): live AuthCtx must fail closed on unresolved post-publication cleanup"
        );
        let tx_dir = crate::hub::tokens::tokens_tx_dir(&tok_path);
        assert!(
            tx_dir.join("orig").exists(),
            "P2-5 (orig): leftover orig backup must still exist on disk"
        );
        assert!(
            crate::hub::auth::AuthCtx::load(&tok_path).is_err(),
            "P2-5 (orig): subsequent startup must refuse ambiguous live + tx_dir/orig until manual inspection"
        );

        // (h2) Failed `tx_dir` removal after `orig` is deleted leaves live store + empty `tx_dir`.
        let tmp2 = tempfile::tempdir().unwrap();
        let tok_path2 = tmp2.path().join("cryohub-tokens.json");
        let mut tf2 = crate::hub::tokens::TokenFile::default();
        let orig_owner2 = tf2.ensure_owner().unwrap();
        crate::hub::tokens::save_tokens(&tok_path2, &tf2).unwrap();

        let ctx2 = crate::hub::auth::AuthCtx::load(&tok_path2).unwrap();
        crate::persistence::set_test_force_exchange_fallback(true);
        crate::persistence::set_test_fail_aside_dir_remove(true);
        let res2 = ctx2.mutate(|store| {
            let _ = store.create_invite("cleanup-dir-fail", Vec::new())?;
            Ok(())
        });
        crate::persistence::set_test_force_exchange_fallback(false);
        crate::persistence::set_test_fail_aside_dir_remove(false);

        let persist_err2 = match res2 {
            Err(crate::hub::auth::MutateError::Persist(e)) => e,
            other => panic!("P2-5 (tx_dir): expected MutateError::Persist, got {other:?}"),
        };
        let pm2 = crate::persistence::partial_publish_mismatch(&persist_err2)
            .expect("P2-5 (tx_dir): failed tx_dir removal must return PartialPublishMismatchError");
        assert!(
            pm2.displaced_path.is_none()
                && pm2.tx_marker_path.is_some()
                && format!("{pm2}").contains("remaining transaction marker")
                && !format!("{pm2}").contains("preserved displaced object"),
            "P3-7: empty tx_dir must be reported as remaining transaction marker, not preserved displaced object: {pm2}"
        );
        assert_eq!(
            ctx2.resolve(&orig_owner2),
            None,
            "P2-5 (tx_dir): live AuthCtx must fail closed on unresolved tx_dir cleanup"
        );
        let tx_dir2 = crate::hub::tokens::tokens_tx_dir(&tok_path2);
        assert!(
            tx_dir2.is_dir() && !tx_dir2.join("orig").exists(),
            "P2-5 (tx_dir): empty tx_dir must remain on disk after injected remove_dir failure"
        );
        // Once directory removal succeeds again, subsequent AuthCtx::load auto-cleans
        // the empty stale marker and exposes the newly published invite!
        let recovered_ctx = crate::hub::auth::AuthCtx::load(&tok_path2).unwrap();
        assert!(
            !tx_dir2.exists(),
            "P2-5 (tx_dir): subsequent load must clean empty tx_dir"
        );
        assert_eq!(
            recovered_ctx.resolve(&orig_owner2),
            Some(crate::hub::tokens::Role::Owner)
        );

        // (h3) Round 35 P2-2 & P3-5: Parent-directory `sync_all()` EIO failures
        //      (on initial creation, replacement, AND recovery) AND failed
        //      staging-file unlink after hard-link publication MUST all surface
        //      explicit post-publication errors rather than silently returning Ok!
        {
            // Initial creation (`MustBeAbsent`) with injected parent dir sync EIO:
            let tmp3 = tempfile::tempdir().unwrap();
            let tok_path3 = tmp3.path().join("cryohub-tokens.json");
            let ctx3 = crate::hub::auth::AuthCtx::load(&tok_path3).unwrap();
            crate::persistence::set_test_fail_parent_dir_sync(true);
            let res3 = ctx3.mutate(|store| {
                let _ = store.ensure_owner()?;
                Ok(())
            });
            crate::persistence::set_test_fail_parent_dir_sync(false);
            let err3 = match res3 {
                Err(crate::hub::auth::MutateError::Persist(e)) => e,
                other => panic!("P2-2 (init sync): expected MutateError::Persist, got {other:?}"),
            };
            let pm3 = crate::persistence::partial_publish_mismatch(&err3).expect(
                "P2-2 (init sync): parent sync EIO must return PartialPublishMismatchError",
            );
            assert!(
                pm3.staged_still_at_dest.is_some()
                    && pm3.displaced_path.is_none()
                    && pm3.tx_marker_path.is_none(),
                "P2-2 (init sync): error must report staged file at dest without bogus displaced path: {pm3}"
            );
            assert!(
                tok_path3.exists(),
                "P2-2 (init sync): published file exists on disk"
            );

            // Replacement (`MustMatch`) with injected parent dir sync EIO:
            let ctx3_rep = crate::hub::auth::AuthCtx::load(&tok_path3).unwrap();
            let owner3 = ctx3_rep.store.read().unwrap().owner.clone().unwrap();
            crate::persistence::set_test_force_exchange_fallback(true);
            crate::persistence::set_test_fail_parent_dir_sync(true);
            let res3_rep = ctx3_rep.mutate(|store| {
                let _ = store.create_invite("sync-eio-rep", Vec::new())?;
                Ok(())
            });
            crate::persistence::set_test_force_exchange_fallback(false);
            crate::persistence::set_test_fail_parent_dir_sync(false);
            let err3_rep = match res3_rep {
                Err(crate::hub::auth::MutateError::Persist(e)) => e,
                other => {
                    panic!("P2-2 (replace sync): expected MutateError::Persist, got {other:?}")
                }
            };
            assert!(
                crate::persistence::partial_publish_mismatch(&err3_rep).is_some(),
                "P2-2 (replace sync): parent sync EIO must return PartialPublishMismatchError: {err3_rep:#}"
            );
            assert_eq!(
                ctx3_rep.resolve(&owner3),
                None,
                "P2-2 (replace sync): live AuthCtx must fail closed on sync EIO"
            );

            // Recovery (`recover_interrupted_token_tx_locked`) with injected parent dir sync EIO:
            let tx3 = crate::hub::tokens::tokens_tx_dir(&tok_path3);
            std::fs::create_dir(&tx3).unwrap();
            std::fs::rename(&tok_path3, tx3.join("orig")).unwrap();
            crate::persistence::set_test_fail_parent_dir_sync(true);
            let rec_err = crate::hub::auth::AuthCtx::load(&tok_path3)
                .err()
                .expect("P2-2 (recovery sync): expected recovery sync EIO error");
            crate::persistence::set_test_fail_parent_dir_sync(false);
            assert!(
                format!("{rec_err:#}").contains("failed to sync parent directory"),
                "P2-2 (recovery sync): recovery must propagate parent dir sync EIO: {rec_err:#}"
            );

            // Round 36 P3-5: Recovery sync EIO via `AuthCtx::mutate_at_cancellable`
            // MUST NOT report "no change was made" — it must classify as a
            // post-recovery disk-modifying failure while aborting the mutation!
            let tmp3b = tempfile::tempdir().unwrap();
            let tok_path3b = tmp3b.path().join("cryohub-tokens.json");
            let mut tf3b = crate::hub::tokens::TokenFile::default();
            let _owner3b = tf3b.ensure_owner().unwrap();
            crate::hub::tokens::save_tokens(&tok_path3b, &tf3b).unwrap();
            let tx3b = crate::hub::tokens::tokens_tx_dir(&tok_path3b);
            std::fs::create_dir(&tx3b).unwrap();
            std::fs::rename(&tok_path3b, tx3b.join("orig")).unwrap();
            crate::persistence::set_test_fail_parent_dir_sync(true);
            let rec_mut_res = crate::hub::auth::AuthCtx::mutate_at_cancellable(
                &tok_path3b,
                Duration::from_secs(5),
                || false,
                |store| {
                    let _ = store.create_invite("should-not-run", Vec::new())?;
                    Ok(())
                },
            );
            crate::persistence::set_test_fail_parent_dir_sync(false);
            let rec_mut_err = match rec_mut_res {
                Err(crate::hub::auth::MutateError::Persist(e)) => e,
                other => {
                    panic!("P3-5 (mutate_at_cancellable recovery): expected Persist, got {other:?}")
                }
            };
            assert!(
                crate::hub::tokens::is_token_recovery_post_mutation(&rec_mut_err),
                "P3-5: post-recovery sync failure must carry TokenRecoveryPostMutationError: {rec_mut_err:#}"
            );
            let rec_ctx_msg = crate::hub::auth::persist_error_context(&rec_mut_err);
            assert!(
                rec_ctx_msg.contains("recovery modified disk state")
                    && rec_ctx_msg.contains("requested mutation was aborted")
                    && !rec_ctx_msg.contains("no change was made"),
                "P3-5: recovery sync failure must NOT say 'no change was made': {rec_ctx_msg}"
            );

            // P3-5: Initial hard-link publication with failed staging `.tmp` unlink:
            let tmp4 = tempfile::tempdir().unwrap();
            let tok_path4 = tmp4.path().join("cryohub-tokens.json");
            let ctx4 = crate::hub::auth::AuthCtx::load(&tok_path4).unwrap();
            crate::persistence::set_test_fail_tmp_file_remove(true);
            let res4 = ctx4.mutate(|store| {
                let _ = store.ensure_owner()?;
                Ok(())
            });
            crate::persistence::set_test_fail_tmp_file_remove(false);
            let err4 = match res4 {
                Err(crate::hub::auth::MutateError::Persist(e)) => e,
                other => panic!("P3-5 (tmp unlink): expected MutateError::Persist, got {other:?}"),
            };
            assert!(
                crate::persistence::partial_publish_mismatch(&err4).is_some()
                    && format!("{err4:#}").contains("failed to remove staging file"),
                "P3-5 (tmp unlink): failed staging-file removal must surface PartialPublishMismatchError: {err4:#}"
            );
            // Round 38 P3-1: Canonical token store remains intact AND checked
            // staging cleanup under the token lock removed any `.cryo-tmp.*` alias!
            assert!(
                tok_path4.exists(),
                "Round 38 P3-1: canonical token store must remain intact"
            );
            let loaded_tok4 = crate::hub::tokens::load_tokens(&tok_path4)
                .expect("Round 38 P3-1: canonical token store must parse cleanly");
            assert!(
                loaded_tok4
                    .owner
                    .as_deref()
                    .is_some_and(crate::hub::tokens::TokenFile::is_valid_owner_token),
                "Round 38 P3-1: canonical token store must retain valid owner token"
            );
            for entry in std::fs::read_dir(tmp4.path()).unwrap() {
                let name = entry.unwrap().file_name().to_string_lossy().into_owned();
                assert!(
                    !name.contains(".cryo-tmp."),
                    "Round 38 P3-1: token staging alias must be cleaned up under token lock (found {name})"
                );
            }
        }
    }

    //    (g) Round 33 P3-5: Expanded IPv6 wildcard `0:0:0:0:0:0:0:0` MUST be
    //        recognized as loopback-connectable and formatted consistently as
    //        `http://[::1]:<port>` without non-loopback warning!
    {
        assert!(local_connect_is_loopback("0:0:0:0:0:0:0:0"));
        assert!(local_connect_is_loopback("0.0.0.0"));
        assert_eq!(
            format_local_url("0:0:0:0:0:0:0:0", 8765),
            "http://[::1]:8765"
        );
        let mut env = FakeEnv::new();
        env.voice_exists = true;
        env.config.borrow_mut().host = "0:0:0:0:0:0:0:0".into();
        let mut inp = Cursor::new(Vec::new());
        let mut out = Vec::new();
        run_setup(
            &SetupOptions {
                yes: true,
                no_tailscale: true,
                ..Default::default()
            },
            &env,
            &mut inp,
            &mut out,
            TTY,
        )
        .unwrap();
        let out_str = String::from_utf8(out).unwrap();
        assert!(
            out_str.contains("http://[::1]:8765"),
            "P3-5: expanded IPv6 wildcard must show http://[::1]:8765:\n{out_str}"
        );
        assert!(
            !out_str.contains("non-loopback bind host"),
            "P3-5: expanded IPv6 wildcard must NOT emit non-loopback warning:\n{out_str}"
        );
    }

    // 2. Round 31 P2-5: Tailscale profile switches DURING `pre_mutate_insp` ->
    //    MUST abort BEFORE `enable_tailscale_serve` (`tailscale_enable_calls.is_empty()`)!
    {
        let mut env = FakeEnv::new();
        env.voice_exists = true;
        env.tailscale_id = Some(ts_id("node-A", "a.ts.net"));
        // After 2nd verify_hub_ready (line 953, right before pre_mutate_insp),
        // the very next inspection is `pre_mutate_insp`!
        *env.tailscale_id_on_serve_inspect_after_ready_count
            .borrow_mut() = Some((2, Some(ts_id("node-B", "b.ts.net"))));
        let mut inp = Cursor::new(Vec::new());
        let mut out = Vec::new();
        let err = run_setup(
            &SetupOptions {
                tailscale: true,
                yes: true,
                ..Default::default()
            },
            &env,
            &mut inp,
            &mut out,
            TTY,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("pre-activation Serve inspection"),
            "P2-5: mid-pre_mutate_insp profile switch must abort before activation: {err:#}"
        );
        assert!(
            env.tailscale_enable_calls.borrow().is_empty(),
            "P2-5: must NOT call enable_tailscale_serve after profile switch during pre_mutate_insp!"
        );
    }

    // 3a. Round 31 P2-6: Profile switches DURING `revalidate_tailscale_origin_before_credentials`
    //     final inspection -> MUST refuse credential emission!
    {
        let mut env = FakeEnv::new();
        env.voice_exists = true;
        env.tailscale_id = Some(ts_id("node-A", "a.ts.net"));
        // After 4th verify_hub_ready (initial, pre-inspect, pre-enable activation
        // barrier, and post-enable with public_host), the next inspection is
        // `final_insp` inside revalidate_tailscale_origin_before_credentials!
        *env.tailscale_id_on_serve_inspect_after_ready_count
            .borrow_mut() = Some((4, Some(ts_id("node-B", "b.ts.net"))));
        let mut inp = Cursor::new(Vec::new());
        let mut out = Vec::new();
        let err = run_setup(
            &SetupOptions {
                tailscale: true,
                yes: true,
                ..Default::default()
            },
            &env,
            &mut inp,
            &mut out,
            TTY,
        )
        .unwrap_err();
        assert_eq!(env.tailscale_enable_calls.borrow().len(), 1);
        assert!(
            format!("{err:#}").contains("final Serve verification before credential emission"),
            "P2-6a: profile switch during final origin inspection must block credential emission: {err:#}"
        );
        let out_str = String::from_utf8(out).unwrap();
        assert!(
            !out_str.contains("Owner token:"),
            "P2-6a: must NOT print owner token when profile switched during final inspection:\n{out_str}"
        );
    }

    // 3b. Round 31 P2-6: Ordinary open-mode rollback discovers forwarding AND
    //     profile switches DURING that rollback inspection -> MUST set
    //     `serve_identity_uncertain` (no bare `--https=443 off` recommendation)!
    {
        let mut env = FakeEnv::new();
        env.voice_exists = true;
        env.service_installed = true;
        env.config.borrow_mut().public = false;
        env.tailscale_id = Some(ts_id("node-A", "a.ts.net"));
        *env.tailscale_state_queue.borrow_mut() = VecDeque::from([
            TailscaleServeState::Available, // locked pre-mutation probe
            TailscaleServeState::AlreadyServing {
                url: "https://a.ts.net".into(),
                host: "a.ts.net".into(),
            }, // ordinary rollback inspection discovers forwarding!
        ]);
        *env.ready_ok.borrow_mut() = false;
        // 1st verify_hub_ready runs and fails -> rollback's inspection fires the switch!
        *env.tailscale_id_on_serve_inspect_after_ready_count
            .borrow_mut() = Some((1, Some(ts_id("node-B", "b.ts.net"))));
        let mut inp = Cursor::new(Vec::new());
        let mut out = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                ..Default::default()
            },
            &env,
            &mut inp,
            &mut out,
            TTY,
        )
        .unwrap_err();
        let combined = format!("{}\n{err:#}", String::from_utf8(out).unwrap());
        assert!(env.config.borrow().public);
        assert!(
            combined.contains("during final open-mode rollback inspection"),
            "P2-6b: post-inspection identity check must run even when forwarding is discovered:\n{combined}"
        );
        assert!(
            !combined.contains("`tailscale serve --https=443 off`"),
            "P2-6b: must NOT recommend whole-port off after mid-inspection profile switch:\n{combined}"
        );
    }

    // 3c. Round 31 P2-6: Newly discovered restoration binding (disk_changed_during_rollback)
    //     experiences a profile switch DURING `new_insp` -> MUST set
    //     `serve_identity_uncertain` (no bare `--https=443 off` recommendation)!
    {
        let mut env = FakeEnv::new();
        env.service_installed = true;
        env.config.borrow_mut().public = false;
        env.config.borrow_mut().port = 8765;
        env.tailscale_id = Some(ts_id("node-A", "a.ts.net"));
        *env.tailscale_state.borrow_mut() = TailscaleServeState::AlreadyServing {
            url: "https://a.ts.net".into(),
            host: "a.ts.net".into(),
        };
        env.voice_exists = false;
        *env.mutate_config_on_voice_remove.borrow_mut() =
            Some(b"public = false\nport = 9123\n".to_vec());
        *env.ready_ok.borrow_mut() = false;
        // Switch profile right inside `new_insp` for the newly discovered port 9123!
        *env.tailscale_id_on_serve_inspect_for_port.borrow_mut() =
            Some((9123, Some(ts_id("node-B", "b.ts.net"))));
        let mut inp = Cursor::new(b"\ny\nsk-test-key\n".to_vec());
        let mut out = Vec::new();
        let err = run_setup(
            &SetupOptions {
                tailscale: true,
                yes: false,
                ..Default::default()
            },
            &env,
            &mut inp,
            &mut out,
            TTY,
        )
        .unwrap_err();
        let combined = format!("{}\n{err:#}", String::from_utf8(out).unwrap());
        // Round 57 P3-11: Assert BOTH preserved external raw bytes (never
        // clobbered by rollback) AND restored-service `--public` enforcement
        // independently instead of reading stale `env.config.public`.
        assert_eq!(
            env.config_raw_bytes.borrow().as_deref(),
            Some(b"public = false\nport = 9123\n".as_slice()),
            "P2-6c / R57-P3-11: external edit raw bytes must be preserved untouched"
        );
        assert!(
            env.restore_calls
                .borrow()
                .last()
                .is_some_and(|&(_, force_public)| force_public),
            "P2-6c / R57-P3-11: restored service must enforce force_public=true independently of external file bytes"
        );
        assert!(
            !combined.contains("`tailscale serve --https=443 off`"),
            "P2-6c: mid-inspection profile switch on newly discovered binding must suppress whole-port off:\n{combined}"
        );
    }

    // 4. Round 31 P3-1: Unsupported or malformed bind host MUST be rejected
    //    BEFORE creating `cryohub-voice.toml`, saving `cryohub.toml`, or
    //    mutating/inspecting OS services!
    for bad_host in ["mybox.local", "", "[127.0.0.1]", " 127.0.0.1 "] {
        let mut env = FakeEnv::new();
        env.config_existed_before = true;
        env.voice_exists = false;
        env.config.borrow_mut().host = bad_host.into();
        env.service_installed = true;
        let mut inp = Cursor::new(b"\ny\nsk-should-not-be-written\n".to_vec());
        let mut out = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: false,
                no_tailscale: true,
                ..Default::default()
            },
            &env,
            &mut inp,
            &mut out,
            TTY,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("non-IP bind host"),
            "P3-1 ({bad_host:?}): expected non-IP bind host error, got: {err:#}"
        );
        assert_eq!(
            *env.voice_create_calls.borrow(),
            0,
            "P3-1 ({bad_host:?}): must NOT create cryohub-voice.toml before bind host validation"
        );
        assert_eq!(*env.save_calls.borrow(), 0);
        assert!(env.service_calls.borrow().is_empty());
    }
}

#[cfg(unix)]
#[test]
fn round36_setup_finalization_rollback_checked_removal_and_relative_paths() {
    // Subprocess branch for Round 36 P3-1: tests single-component relative path
    // (`Path::new("rel-tokens.json")`) create, replace, and checked removal in an
    // isolated CWD without mutating the parent test runner's working directory.
    if std::env::var_os("CRYO_TEST_R36_RELATIVE_CWD").is_some() {
        let rel = std::path::Path::new("rel-tokens.json");
        let created = crate::hub::ensure_owner_token_at(rel)
            .expect("P3-1: single-component relative path create must succeed")
            .expect("P3-1: fresh relative store must mint owner token");
        assert!(rel.is_file());
        let ctx = crate::hub::auth::AuthCtx::load(rel).unwrap();
        assert_eq!(ctx.resolve(&created), Some(crate::hub::tokens::Role::Owner));
        ctx.mutate(|store| {
            let _ = store.create_invite("rel-invite", Vec::new())?;
            Ok(())
        })
        .expect("P3-1: single-component relative path replacement must succeed");
        let (bytes, id) = crate::persistence::read_regular_file_bounded(
            rel,
            "rel-tokens.json",
            crate::persistence::MAX_CONFIG_FILE_BYTES,
        )
        .unwrap()
        .unwrap();
        assert!(crate::persistence::remove_regular_file_checked(
            rel,
            "rel-tokens.json",
            crate::persistence::MAX_CONFIG_FILE_BYTES,
            id,
            &bytes,
        )
        .expect("P3-1: single-component relative path checked removal must succeed"));
        assert!(!rel.exists());
        return;
    }

    // 1. Round 36 P3-1: `sync_parent_dir("")` succeeds directly, AND isolated
    //    subprocess verifies create/replace/remove on `Path::new("rel-tokens.json")`.
    crate::persistence::sync_parent_dir(std::path::Path::new(""))
        .expect("P3-1: sync_parent_dir(\"\") must normalize to \".\" and succeed");
    {
        let rel_cwd = tempfile::tempdir().unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .current_dir(rel_cwd.path())
            .env("CRYO_TEST_R36_RELATIVE_CWD", "1")
            .args([
                "--exact",
                "hub::setup::tests::round36_setup_finalization_rollback_checked_removal_and_relative_paths",
                "--nocapture",
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "P3-1: isolated relative-CWD test failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // 2. Round 36 P2-2: `remove_regular_file_checked` MUST finalize its move-aside
    //    directory BEFORE syncing the parent directory AND propagate sync EIO!
    {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("checked-rm.toml");
        std::fs::write(&target, "port = 8765\n").unwrap();
        let (bytes, id) = crate::persistence::read_regular_file_bounded(
            &target,
            "checked-rm.toml",
            crate::persistence::MAX_CONFIG_FILE_BYTES,
        )
        .unwrap()
        .unwrap();
        crate::persistence::set_test_fail_parent_dir_sync(true);
        let rm_err = crate::persistence::remove_regular_file_checked(
            &target,
            "checked-rm.toml",
            crate::persistence::MAX_CONFIG_FILE_BYTES,
            id,
            &bytes,
        )
        .unwrap_err();
        crate::persistence::set_test_fail_parent_dir_sync(false);
        assert!(
            crate::persistence::is_post_removal_finalization_error(&rm_err)
                && format!("{rm_err:#}").contains("post-removal finalization failed")
                && format!("{rm_err:#}").contains("failed to sync parent directory"),
            "P2-2: remove_regular_file_checked must return typed PostRemovalFinalizationError on parent dir sync EIO: {rm_err:#}"
        );
        assert!(!target.exists());
        // Move-aside dir was already cleaned up before parent sync ran.
        let leftover: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert!(
            leftover.is_empty(),
            "P2-2: move-aside dir must be cleaned up before parent sync: {leftover:?}"
        );

        // Also verify typed PostRemovalFinalizationError when aside-dir removal fails:
        let target2 = tmp.path().join("checked-rm2.toml");
        std::fs::write(&target2, "port = 8766\n").unwrap();
        let (bytes2, id2) = crate::persistence::read_regular_file_bounded(
            &target2,
            "checked-rm2.toml",
            crate::persistence::MAX_CONFIG_FILE_BYTES,
        )
        .unwrap()
        .unwrap();
        crate::persistence::set_test_fail_aside_dir_remove(true);
        let rm_err2 = crate::persistence::remove_regular_file_checked(
            &target2,
            "checked-rm2.toml",
            crate::persistence::MAX_CONFIG_FILE_BYTES,
            id2,
            &bytes2,
        )
        .unwrap_err();
        crate::persistence::set_test_fail_aside_dir_remove(false);
        assert!(
            crate::persistence::is_post_removal_finalization_error(&rm_err2)
                && format!("{rm_err2:#}").contains("failed to remove move-aside directory"),
            "P2-2: remove_regular_file_checked must return typed PostRemovalFinalizationError on aside-dir removal failure: {rm_err2:#}"
        );
        assert!(!target2.exists());
    }

    // 3. Round 36 P2-1: Setup rollback ownership after clean publication followed
    //    by finalization failure (parent-directory sync EIO or staging unlink failure)
    //    for BOTH `cryohub.toml` updates AND newly created `cryohub-voice.toml`!
    struct RealConfigFakeServiceEnv {
        real: RealSetupEnv,
        fake: FakeEnv,
        fail_sync_on_save_config: std::cell::Cell<bool>,
        fail_sync_on_create_voice: std::cell::Cell<bool>,
        fail_tmp_unlink_on_create_voice: std::cell::Cell<bool>,
        fail_tmp_unlink_on_second_save_config: std::cell::Cell<u8>,
        observed_config_staging_path: std::cell::RefCell<Option<PathBuf>>,
    }

    impl SetupEnv for RealConfigFakeServiceEnv {
        fn acquire_setup_lock(&self) -> Result<Box<dyn SetupTransactionGuard>> {
            self.real.acquire_setup_lock()
        }
        fn read_config_bytes(&self) -> Result<Option<Vec<u8>>> {
            self.real.read_config_bytes()
        }
        fn read_config_state(&self) -> Result<Option<ConfigFileState>> {
            self.real.read_config_state()
        }
        fn write_config_bytes(&self, bytes: &[u8]) -> Result<()> {
            self.real.write_config_bytes(bytes)
        }
        fn write_config_bytes_checked(
            &self,
            bytes: &[u8],
            expected: Option<&ConfigFileState>,
        ) -> Result<ConfigFileState> {
            self.real.write_config_bytes_checked(bytes, expected)
        }
        fn load_config(&self) -> Result<HubConfig> {
            self.real.load_config()
        }
        fn save_config(&self, config: &HubConfig) -> Result<Vec<u8>> {
            self.real.save_config(config)
        }
        fn save_config_checked(
            &self,
            config: &HubConfig,
            expected: Option<&ConfigFileState>,
        ) -> Result<ConfigFileState> {
            let arm = self.fail_sync_on_save_config.replace(false);
            let countdown = self.fail_tmp_unlink_on_second_save_config.get();
            let arm_tmp_fallback = if countdown == 1 {
                self.fail_tmp_unlink_on_second_save_config.set(0);
                true
            } else {
                if countdown > 1 {
                    self.fail_tmp_unlink_on_second_save_config
                        .set(countdown - 1);
                }
                false
            };
            if arm {
                crate::persistence::set_test_fail_parent_dir_sync(true);
            }
            if arm_tmp_fallback {
                crate::persistence::set_test_force_exchange_fallback(true);
                crate::persistence::set_test_force_noreplace_fallback(true);
                crate::persistence::set_test_fail_tmp_file_remove(true);
            }
            let res = self.real.save_config_checked(config, expected);
            if arm {
                crate::persistence::set_test_fail_parent_dir_sync(false);
            }
            if arm_tmp_fallback {
                crate::persistence::set_test_force_exchange_fallback(false);
                crate::persistence::set_test_force_noreplace_fallback(false);
                crate::persistence::set_test_fail_tmp_file_remove(false);
                if let Err(ref e) = res {
                    let pm = crate::persistence::partial_publish_mismatch(e).expect(
                        "P3-2: fallback tmp unlink must attach PartialPublishMismatchError",
                    );
                    let staging = pm.leftover_staging_path.clone().expect(
                        "P3-2: must report leftover_staging_path on hard-link unlink failure",
                    );
                    assert!(
                        staging.exists(),
                        "P3-2: config staging file must exist right before rollback cleans it"
                    );
                    *self.observed_config_staging_path.borrow_mut() = Some(staging);
                }
            }
            res
        }
        fn remove_config(&self) -> Result<()> {
            self.real.remove_config()
        }
        fn remove_config_checked(&self, expected: &ConfigFileState) -> Result<bool> {
            self.real.remove_config_checked(expected)
        }
        fn config_path(&self) -> PathBuf {
            self.real.config_path()
        }
        fn voice_config_path(&self) -> PathBuf {
            self.real.voice_config_path()
        }
        fn voice_config_exists(&self) -> bool {
            self.real.voice_config_exists()
        }
        fn read_voice_config_state(&self) -> Result<Option<ConfigFileState>> {
            self.real.read_voice_config_state()
        }
        fn load_voice_config(&self) -> Result<Option<VoiceConfig>> {
            self.real.load_voice_config()
        }
        fn create_voice_config_exclusive(&self, config: &VoiceConfig) -> Result<Option<Vec<u8>>> {
            self.real.create_voice_config_exclusive(config)
        }
        fn create_voice_config_exclusive_state(
            &self,
            config: &VoiceConfig,
        ) -> Result<Option<ConfigFileState>> {
            let arm_sync = self.fail_sync_on_create_voice.replace(false);
            let arm_tmp = self.fail_tmp_unlink_on_create_voice.replace(false);
            if arm_sync {
                crate::persistence::set_test_fail_parent_dir_sync(true);
            }
            if arm_tmp {
                crate::persistence::set_test_fail_tmp_file_remove(true);
            }
            let res = self.real.create_voice_config_exclusive_state(config);
            if arm_sync {
                crate::persistence::set_test_fail_parent_dir_sync(false);
            }
            if arm_tmp {
                crate::persistence::set_test_fail_tmp_file_remove(false);
            }
            if arm_sync || arm_tmp {
                if let Err(ref e) = res {
                    let pm = crate::persistence::partial_publish_mismatch(e)
                        .expect("voice post-publish fault must attach PartialPublishMismatchError");
                    assert!(
                        pm.staged_bytes
                            .as_deref()
                            .and_then(|b| std::str::from_utf8(b).ok())
                            .is_some_and(|s| s.contains("sk-r36-secret")),
                        "P2-1: staged voice bytes must contain the actual API key"
                    );
                    if arm_tmp {
                        let staging = pm.leftover_staging_path.as_ref().expect(
                            "P2-1: staging unlink failure must report leftover_staging_path",
                        );
                        assert!(
                            staging.exists(),
                            "P2-1: leftover hard-linked staging file must exist before rollback cleans it"
                        );
                    }
                }
            }
            res
        }
        fn remove_voice_config_if_unchanged(&self, expected_bytes: &[u8]) -> Result<bool> {
            self.real.remove_voice_config_if_unchanged(expected_bytes)
        }
        fn remove_voice_config_checked(&self, expected: &ConfigFileState) -> Result<bool> {
            self.real.remove_voice_config_checked(expected)
        }
        fn read_secret_line(
            &self,
            prompt: &str,
            input: &mut dyn BufRead,
            output: &mut dyn Write,
            stdin_tty: bool,
        ) -> Result<Option<String>> {
            self.fake.read_secret_line(prompt, input, output, stdin_tty)
        }
        fn ensure_chamber_root(&self, dir: &std::path::Path) -> Result<()> {
            self.real.ensure_chamber_root(dir)
        }
        fn ensure_owner_token(&self) -> Result<String> {
            self.fake.ensure_owner_token()
        }
        fn validate_agent(&self, cmd: &str) -> Result<()> {
            self.fake.validate_agent(cmd)
        }
        fn normalize_agent_command(&self, raw: &str) -> Result<String> {
            self.fake.normalize_agent_command(raw)
        }
        fn snapshot_service(&self) -> Result<Option<crate::service::ServiceSnapshot>> {
            self.fake.snapshot_service()
        }
        fn install_or_restart_service(
            &self,
            config: &HubConfig,
            expected_snapshot: Option<&crate::service::ServiceSnapshot>,
            expected_receipt: Option<&crate::service::ServiceInstallReceipt>,
        ) -> Result<(PathBuf, crate::service::ServiceInstallReceipt)> {
            self.fake
                .install_or_restart_service(config, expected_snapshot, expected_receipt)
        }
        fn restore_service(
            &self,
            snapshot: Option<&crate::service::ServiceSnapshot>,
            created_receipt: Option<&crate::service::ServiceInstallReceipt>,
            force_public: bool,
            expected_open_config: Option<&crate::service::OpenRestoreConfigExpectation<'_>>,
        ) -> Result<crate::service::ServiceRestoreOutcome> {
            self.fake.restore_service(
                snapshot,
                created_receipt,
                force_public,
                expected_open_config,
            )
        }
        fn install_mutation_cancel_guard(&self) -> Result<Box<dyn Any>> {
            self.fake.install_mutation_cancel_guard()
        }
        fn is_cancelled(&self) -> bool {
            self.fake.is_cancelled()
        }
        fn verify_service_active(&self) -> Result<u32> {
            self.fake.verify_service_active()
        }
        fn verify_hub_ready(
            &self,
            connect_host: &str,
            port: u16,
            owner_token: &str,
            expected_host_header: Option<&str>,
            expected_pid: Option<u32>,
        ) -> Result<String> {
            self.fake.verify_hub_ready(
                connect_host,
                port,
                owner_token,
                expected_host_header,
                expected_pid,
            )
        }
        fn verify_remote_origin(
            &self,
            url: &str,
            owner_token: &str,
            expected_pid: Option<u32>,
        ) -> Result<()> {
            self.fake
                .verify_remote_origin(url, owner_token, expected_pid)
        }
        fn tailscale_identity(&self) -> Option<TailscaleIdentity> {
            self.fake.tailscale_identity()
        }
        fn tailscale_serve_state(
            &self,
            dns_name: &str,
            hub_host: &str,
            port: u16,
        ) -> TailscaleServeState {
            self.fake.tailscale_serve_state(dns_name, hub_host, port)
        }
        fn enable_tailscale_serve(&self, port: u16, interactive: bool) -> Result<()> {
            self.fake.enable_tailscale_serve(port, interactive)
        }
    }

    let tmp_cfg = tempfile::tempdir().unwrap();
    let cfg_home = tmp_cfg.path().join("xdg-cfg");
    let state_home = tmp_cfg.path().join("xdg-state");
    let chambers = tmp_cfg.path().join("chambers");
    std::fs::create_dir_all(cfg_home.join("cryo")).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    let _env_guard = crate::test_support::EnvVarGuard::set_paths(&[
        ("XDG_CONFIG_HOME", cfg_home.as_path()),
        ("XDG_STATE_HOME", state_home.as_path()),
    ]);

    // (3a) Updating existing `cryohub.toml` (port 8765 -> 9123) hits parent-dir
    //      sync EIO after clean exchange -> rollback MUST restore original port 8765!
    let orig_cfg_path = crate::hub::paths::hub_config_path();
    let orig_cfg_text = format!(
        "# user comment\nhost = \"127.0.0.1\"\nport = 8765\npublic = true\ndefault_agent = \"agy\"\nchamber_root = \"{}\"\n",
        chambers.display()
    );
    std::fs::write(&orig_cfg_path, &orig_cfg_text).unwrap();
    std::fs::write(
        crate::hub::paths::hub_voice_config_path(),
        "provider = \"openai\"\napi_key = \"existing\"\n",
    )
    .unwrap();
    {
        let env = RealConfigFakeServiceEnv {
            real: RealSetupEnv {
                service_label: "hub",
            },
            fake: FakeEnv::new(),
            fail_sync_on_save_config: std::cell::Cell::new(true),
            fail_sync_on_create_voice: std::cell::Cell::new(false),
            fail_tmp_unlink_on_create_voice: std::cell::Cell::new(false),
            fail_tmp_unlink_on_second_save_config: std::cell::Cell::new(0),
            observed_config_staging_path: std::cell::RefCell::new(None),
        };
        let mut inp = Cursor::new(Vec::new());
        let mut out = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                no_tailscale: true,
                port: Some(9123),
                ..Default::default()
            },
            &env,
            &mut inp,
            &mut out,
            TTY,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("failed to sync parent directory"),
            "P2-1 (config): expected parent sync failure: {err:#}"
        );
        let restored = std::fs::read_to_string(&orig_cfg_path).unwrap();
        assert_eq!(
            restored, orig_cfg_text,
            "P2-1 (config): rollback MUST restore original cryohub.toml verbatim after post-publish sync failure"
        );
    }

    // (3b) Creating brand-new `cryohub-voice.toml` hits parent-dir sync EIO (and
    //      staging-file unlink failure) -> rollback MUST delete the newly created
    //      voice config and API key from disk!
    for (case_name, fail_sync, fail_tmp) in [
        ("voice_sync_eio", true, false),
        ("voice_tmp_unlink", false, true),
    ] {
        let voice_path = crate::hub::paths::hub_voice_config_path();
        let _ = std::fs::remove_file(&voice_path);
        let env = RealConfigFakeServiceEnv {
            real: RealSetupEnv {
                service_label: "hub",
            },
            fake: FakeEnv::new(),
            fail_sync_on_save_config: std::cell::Cell::new(false),
            fail_sync_on_create_voice: std::cell::Cell::new(fail_sync),
            fail_tmp_unlink_on_create_voice: std::cell::Cell::new(fail_tmp),
            fail_tmp_unlink_on_second_save_config: std::cell::Cell::new(0),
            observed_config_staging_path: std::cell::RefCell::new(None),
        };
        // Interactive input: keep agent (empty), configure voice = y,
        // api_key = sk-r36-secret (prompts directly for key, no provider menu).
        let mut inp = Cursor::new(b"\ny\nsk-r36-secret\n".to_vec());
        let mut out = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: false,
                no_tailscale: true,
                ..Default::default()
            },
            &env,
            &mut inp,
            &mut out,
            TTY,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("post-publication finalization failed"),
            "P2-1 ({case_name}): expected post-publication finalization failure: {err:#}"
        );
        assert!(
            !voice_path.exists(),
            "P2-1 ({case_name}): rollback MUST remove newly created cryohub-voice.toml and API key!"
        );
        // Round 37 P2-1: Verify NO staging file (`.cryohub-voice.toml.cryo-tmp.*`)
        // or any other file in `cfg_home/cryo` still holds the API key!
        for entry in std::fs::read_dir(voice_path.parent().unwrap()).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            assert!(
                !name.starts_with(".cryohub-voice.toml.cryo-tmp."),
                "P2-1 ({case_name}): rollback MUST remove leftover staging file {name}"
            );
            if entry.file_type().unwrap().is_file() {
                let raw = std::fs::read(entry.path()).unwrap();
                assert!(
                    !String::from_utf8_lossy(&raw).contains("sk-r36-secret"),
                    "P2-1 ({case_name}): rollback MUST leave zero files containing the API key (found in {name})"
                );
            }
        }
    }

    // (3c) Round 38 P3-2: Authenticated (`exposure_survives == true`) config
    //      rollback hitting forced exchange + noreplace hard-link fallback and
    //      injected staging-file removal failure MUST clean up the leftover
    //      `.cryohub.toml.cryo-tmp.*` staging file via checked removal!
    {
        let open_cfg_text = format!(
            "host = \"127.0.0.1\"\nport = 8765\npublic = false\ndefault_agent = \"agy\"\nchamber_root = \"{}\"\n",
            chambers.display()
        );
        std::fs::write(&orig_cfg_path, &open_cfg_text).unwrap();
        std::fs::write(
            crate::hub::paths::hub_voice_config_path(),
            "provider = \"openai\"\napi_key = \"existing\"\n",
        )
        .unwrap();
        let mut fake = FakeEnv::new();
        fake.tailscale_id = Some(ts_id("node-p32", "lab.tailnet.ts.net"));
        *fake.tailscale_state.borrow_mut() =
            TailscaleServeState::Unknown("status unavailable".into());
        fake.fail_install_service = true;
        let env = RealConfigFakeServiceEnv {
            real: RealSetupEnv {
                service_label: "hub",
            },
            fake,
            fail_sync_on_save_config: std::cell::Cell::new(false),
            fail_sync_on_create_voice: std::cell::Cell::new(false),
            fail_tmp_unlink_on_create_voice: std::cell::Cell::new(false),
            // 1st save_config_checked is setup's forward write; 2nd is
            // authenticated rollback's `save_config_checked(&safe_cfg, ...)`.
            fail_tmp_unlink_on_second_save_config: std::cell::Cell::new(2),
            observed_config_staging_path: std::cell::RefCell::new(None),
        };
        let mut inp = Cursor::new(Vec::new());
        let mut out = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                port: Some(9124),
                ..Default::default()
            },
            &env,
            &mut inp,
            &mut out,
            TTY,
        )
        .unwrap_err();
        let observed = env
            .observed_config_staging_path
            .borrow()
            .clone()
            .expect("Round 38 P3-2: authenticated rollback must have triggered hard-link staging unlink failure");
        assert!(
            !observed.exists(),
            "Round 38 P3-2: authenticated config rollback MUST remove leftover staging file {}",
            observed.display()
        );
        for entry in std::fs::read_dir(orig_cfg_path.parent().unwrap()).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(
                !name.starts_with(".cryohub.toml.cryo-tmp."),
                "Round 38 P3-2: zero config staging files may survive rollback (found {name})"
            );
        }
        let disk_cfg: HubConfig =
            toml::from_str(&std::fs::read_to_string(&orig_cfg_path).unwrap()).unwrap();
        assert!(
            disk_cfg.public && disk_cfg.port == 8765,
            "Round 38 P3-2: safe public=true config must remain on disk (err={err:#})"
        );
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn round41_p2_1_setup_preflights_distinct_executable_migration_before_mutation() {
    let _env_lock = crate::test_support::EnvVarGuard::hold();
    let tmp = tempfile::tempdir().unwrap();
    // Include spaces and `&` in the old executable path to exercise production
    // systemd/XML escaping (Round 42 P3-3).
    let special_dir = tmp.path().join("bin with space & amp");
    std::fs::create_dir_all(&special_dir).unwrap();
    let old_exe = special_dir.join("old-cryohub");
    std::fs::write(&old_exe, b"#!/bin/sh\nexit 0\n").unwrap();
    let cur_exe = std::env::current_exe().unwrap();

    let make_snapshot = |exe: &std::path::Path,
                         extra_custom: bool|
     -> crate::service::ServiceSnapshot {
        #[cfg(target_os = "linux")]
        {
            let exec_start =
                crate::service::systemd_exec_start(&exe.to_string_lossy(), &["daemon", "--public"]);
            let extra = if extra_custom {
                "EnvironmentFile=/tmp/worker.env\n"
            } else {
                ""
            };
            crate::service::ServiceSnapshot {
                files: vec![(
                    tmp.path().join("hub.service"),
                    format!("[Service]\nExecStart={exec_start}\n{extra}").into_bytes(),
                )],
                file_modes: vec![0o644],
                file_identities: vec![None],
                unit_file_state: "enabled".into(),
                was_active: true,
                was_liveness_uncertain: false,
                has_unverified_drop_ins: false,
                preserve_shutdown: false,
            }
        }
        #[cfg(target_os = "macos")]
        {
            let exe_xml = crate::service::xml_escape(&exe.to_string_lossy());
            let extra = if extra_custom {
                format!("<key>Program</key><string>{exe_xml}</string>\n")
            } else {
                String::new()
            };
            crate::service::ServiceSnapshot {
                    plist_path: tmp.path().join("com.cryo.hub.test.plist"),
                    plist_bytes: Some(
                        format!(
                            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                             <plist version=\"1.0\"><dict>\n\
                               <key>Label</key><string>com.cryo.hub.test</string>\n\
                               {extra}\
                               <key>ProgramArguments</key><array><string>{exe_xml}</string><string>daemon</string><string>--public</string></array>\n\
                             </dict></plist>\n"
                        )
                        .into_bytes(),
                    ),
                    plist_mode: Some(0o644),
                    plist_identity: None,
                    was_loaded: true,
                    was_active: true,
                    disabled_override: Some(false),
                }
        }
    };

    // 1. Existing working service references `old_exe` (distinct inode from `current_exe()`).
    //    Running `run_setup` with `--no-tailscale` and a post-install readiness failure
    //    MUST fail at preflight BEFORE modifying config or replacing/quarantining the service!
    let snap_old = make_snapshot(&old_exe, false);
    assert_eq!(
        snap_old.restoration_viability(),
        crate::service::ServiceRestorationViability::ExecutableMismatch(old_exe.clone())
    );
    let mut env = FakeEnv::new();
    env.service_installed = true;
    *env.ready_ok.borrow_mut() = false;
    *env.service_snapshot_override.borrow_mut() = Some(snap_old);
    let mut inp = Cursor::new(Vec::new());
    let mut out = Vec::new();
    let err = run_setup(
        &SetupOptions {
            no_tailscale: true,
            port: Some(19876),
            yes: true,
            ..Default::default()
        },
        &env,
        &mut inp,
        &mut out,
        TTY,
    )
    .unwrap_err();
    let msg = format!("{err:#}");
    let expected_quoted = shell_words::quote(&cur_exe.display().to_string()).into_owned();
    assert!(
        msg.contains(&old_exe.display().to_string())
            && msg.contains(&format!("{expected_quoted} start"))
            && msg.contains("cryohub stop"),
        "Round 41 P2-1 / Round 42 P3-3: distinct executable preflight must report old exe and shell-quoted migration commands: {msg}"
    );
    assert_eq!(
        *env.save_calls.borrow(),
        0,
        "Round 41 P2-1: must refuse BEFORE writing cryohub.toml"
    );
    assert!(
        env.service_calls.borrow().is_empty(),
        "Round 41 P2-1: must refuse BEFORE replacing the existing service"
    );
    assert!(
        env.restore_calls.borrow().is_empty(),
        "Round 41 P2-1: must NOT trigger rollback or quarantine when preflight rejects migration"
    );
    assert_eq!(
        env.config.borrow().port,
        8765,
        "Round 41 P2-1: config must remain completely untouched"
    );

    // 2. Round 42 P2-1: Unverifiable custom directives (`EnvironmentFile` on Linux,
    //    `Program` + `ProgramArguments` on macOS) MUST be classified as `Unverifiable`
    //    and rejected BEFORE mutation (both for `old_exe` AND for `cur_exe`)!
    for custom_exe in [&old_exe, &cur_exe] {
        let snap_custom = make_snapshot(custom_exe, true);
        assert!(
            matches!(
                snap_custom.restoration_viability(),
                crate::service::ServiceRestorationViability::Unverifiable(_)
            ),
            "Round 42 P2-1: custom directive/Program unit must classify as Unverifiable"
        );
        let mut env_custom = FakeEnv::new();
        env_custom.service_installed = true;
        *env_custom.ready_ok.borrow_mut() = false;
        *env_custom.service_snapshot_override.borrow_mut() = Some(snap_custom);
        let mut inp_c = Cursor::new(Vec::new());
        let mut out_c = Vec::new();
        let err_c = run_setup(
            &SetupOptions {
                no_tailscale: true,
                port: Some(19876),
                yes: true,
                ..Default::default()
            },
            &env_custom,
            &mut inp_c,
            &mut out_c,
            TTY,
        )
        .unwrap_err();
        assert!(
            format!("{err_c:#}").contains("cannot be safely verified for transactional rollback"),
            "Round 42 P2-1: expected unverifiable preflight refusal: {err_c:#}"
        );
        assert_eq!(*env_custom.save_calls.borrow(), 0);
        assert!(env_custom.service_calls.borrow().is_empty());
        assert!(env_custom.restore_calls.borrow().is_empty());
    }

    // 2b. Round 43 P2-1 (Linux): A unit referencing `current_exe()` with a
    //     valid systemd specifier (`Environment="PATH=%h/.local/bin:/usr/bin"`)
    //     that strict static environment verification rejects MUST also classify
    //     as `Unverifiable` and fail BEFORE mutating config or service!
    #[cfg(target_os = "linux")]
    {
        let exec_start =
            crate::service::systemd_exec_start(&cur_exe.to_string_lossy(), &["daemon", "--public"]);
        let snap_specifier = crate::service::ServiceSnapshot {
            files: vec![(
                tmp.path().join("hub.service"),
                format!(
                    "[Service]\nExecStart={exec_start}\nEnvironment=\"PATH=%h/.local/bin:/usr/bin\"\n"
                )
                .into_bytes(),
            )],
            file_modes: vec![0o644],
            file_identities: vec![None],
            unit_file_state: "enabled".into(),
            was_active: true,
            was_liveness_uncertain: false,
            has_unverified_drop_ins: false,
            preserve_shutdown: false,
        };
        assert!(
            matches!(
                snap_specifier.restoration_viability(),
                crate::service::ServiceRestorationViability::Unverifiable(_)
            ),
            "Round 43 P2-1: unit with %h specifier in Environment= must classify as Unverifiable"
        );
        let mut env_spec = FakeEnv::new();
        env_spec.service_installed = true;
        *env_spec.ready_ok.borrow_mut() = false;
        *env_spec.service_snapshot_override.borrow_mut() = Some(snap_specifier);
        let mut inp_s = Cursor::new(Vec::new());
        let mut out_s = Vec::new();
        let err_s = run_setup(
            &SetupOptions {
                no_tailscale: true,
                port: Some(19876),
                yes: true,
                ..Default::default()
            },
            &env_spec,
            &mut inp_s,
            &mut out_s,
            TTY,
        )
        .unwrap_err();
        assert!(
            format!("{err_s:#}").contains("cannot be safely verified for transactional rollback"),
            "Round 43 P2-1: expected unverifiable preflight refusal for %h environment: {err_s:#}"
        );
        assert_eq!(*env_spec.save_calls.borrow(), 0);
        assert!(env_spec.service_calls.borrow().is_empty());
        assert!(env_spec.restore_calls.borrow().is_empty());

        // 2c. Round 44 P2-4 (Linux): Legacy systemd sandbox path aliases
        //     (`ReadOnlyDirectories`, `ReadWriteDirectories`, `InaccessibleDirectories`)
        //     map onto canonical D-Bus properties (`ReadOnlyPaths`, `ReadWritePaths`,
        //     `InaccessiblePaths`) and MUST also classify as `Unverifiable` BEFORE
        //     any setup mutation!
        for directive in [
            "ReadOnlyDirectories=/opt",
            "ReadWriteDirectories=/var/tmp",
            "InaccessibleDirectories=/srv",
        ] {
            let snap_alias = crate::service::ServiceSnapshot {
                files: vec![(
                    tmp.path().join("hub.service"),
                    format!("[Service]\nExecStart={exec_start}\n{directive}\n").into_bytes(),
                )],
                file_modes: vec![0o644],
                file_identities: vec![None],
                unit_file_state: "enabled".into(),
                was_active: true,
                was_liveness_uncertain: false,
                has_unverified_drop_ins: false,
                preserve_shutdown: false,
            };
            assert!(
                matches!(
                    snap_alias.restoration_viability(),
                    crate::service::ServiceRestorationViability::Unverifiable(_)
                ),
                "Round 44 P2-4: unit with `{directive}` must classify as Unverifiable"
            );
            let mut env_alias = FakeEnv::new();
            env_alias.service_installed = true;
            *env_alias.ready_ok.borrow_mut() = false;
            *env_alias.service_snapshot_override.borrow_mut() = Some(snap_alias);
            let mut inp_a = Cursor::new(Vec::new());
            let mut out_a = Vec::new();
            let err_a = run_setup(
                &SetupOptions {
                    no_tailscale: true,
                    port: Some(19876),
                    yes: true,
                    ..Default::default()
                },
                &env_alias,
                &mut inp_a,
                &mut out_a,
                TTY,
            )
            .unwrap_err();
            assert!(
                format!("{err_a:#}")
                    .contains("cannot be safely verified for transactional rollback"),
                "Round 44 P2-4: expected unverifiable preflight refusal for `{directive}`: {err_a:#}"
            );
            assert_eq!(*env_alias.save_calls.borrow(), 0);
            assert_eq!(*env_alias.owner_token_calls.borrow(), 0);
            assert!(env_alias.service_calls.borrow().is_empty());
            assert!(env_alias.restore_calls.borrow().is_empty());
        }
    }

    // 3. Legacy definition WITHOUT explicit `XDG_CONFIG_HOME` pointing to
    //    `current_exe()` remains `Viable` and proceeds normally (rolling back
    //    cleanly on post-install readiness failure)!
    let snap_migrated = make_snapshot(&cur_exe, false);
    assert_eq!(
        snap_migrated.restoration_viability(),
        crate::service::ServiceRestorationViability::Viable
    );
    let mut env_migrated = FakeEnv::new();
    env_migrated.service_installed = true;
    *env_migrated.ready_ok.borrow_mut() = false;
    *env_migrated.service_snapshot_override.borrow_mut() = Some(snap_migrated);
    let mut inp2 = Cursor::new(Vec::new());
    let mut out2 = Vec::new();
    let _ = run_setup(
        &SetupOptions {
            no_tailscale: true,
            port: Some(19876),
            yes: true,
            ..Default::default()
        },
        &env_migrated,
        &mut inp2,
        &mut out2,
        TTY,
    )
    .unwrap_err();
    assert_eq!(
        env_migrated.service_calls.borrow().len(),
        1,
        "Round 41 P2-1 / Round 42 P2-1: viable legacy/matching executable proceeds normally"
    );
    assert!(
        !env_migrated.restore_calls.borrow().is_empty(),
        "Round 41 P2-1: readiness failure rolls back cleanly on matching executable"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn round43_p2_2_second_install_shutdown_suppresses_outer_rollback_reactivation() {
    let _env_lock = crate::test_support::EnvVarGuard::hold();
    let mut env = FakeEnv::new();
    env.service_installed = true;
    env.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
    let mut snap_active = fake_service_snapshot();
    #[cfg(target_os = "linux")]
    {
        snap_active.unit_file_state = "enabled".into();
        snap_active.was_active = true;
    }
    #[cfg(target_os = "macos")]
    {
        snap_active.was_loaded = true;
        snap_active.was_active = true;
    }
    *env.service_snapshot_override.borrow_mut() = Some(snap_active);

    // 1st install succeeds (sets `service_touched = true` with `receipt_1`).
    // Tailscale adds `public_hosts` -> triggers 2nd install, which observes
    // `ActiveState=deactivating` and returns a clean shutdown-in-progress error
    // carrying the updated live receipt (`receipt_2`).
    let receipt_1 = crate::service::ServiceInstallReceipt {
        unit_path: Some(PathBuf::from("/tmp/fake.service")),
        file_id: None,
        file_bytes: Some(b"first-install".to_vec()),
        #[cfg(target_os = "linux")]
        removed_legacy_path: None,
    };
    let receipt_2 = crate::service::ServiceInstallReceipt {
        unit_path: Some(PathBuf::from("/tmp/fake.service")),
        file_id: None,
        file_bytes: Some(b"reverted-after-second-install".to_vec()),
        #[cfg(target_os = "linux")]
        removed_legacy_path: None,
    };
    env.install_results_queue
        .borrow_mut()
        .push_back(Ok(receipt_1));
    env.install_results_queue
        .borrow_mut()
        .push_back(Err(anyhow::Error::new(
            crate::service::ServiceShutdownInProgressError(anyhow::Error::new(
                crate::service::ServiceInstallCleanError(anyhow::Error::new(
                    crate::service::ServiceInstallPartialError {
                        receipt: receipt_2.clone(),
                        source: anyhow::anyhow!("entered deactivating before activation"),
                    },
                )),
            )),
        )));

    let mut inp = Cursor::new(Vec::new());
    let mut out = Vec::new();
    let err = run_setup(
        &SetupOptions {
            tailscale: true,
            yes: true,
            ..Default::default()
        },
        &env,
        &mut inp,
        &mut out,
        TTY,
    )
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("deactivating"),
        "Round 43 P2-2: expected shutdown-in-progress abort: {err:#}"
    );
    assert_eq!(
        env.service_calls.borrow().len(),
        2,
        "Round 43 P2-2: must have reached the second transactional install"
    );
    assert_eq!(
        env.restore_receipts.borrow().as_slice(),
        &[Some(receipt_2)],
        "Round 43 P2-2: outer rollback must retain the updated installation receipt for ownership verification"
    );
    let restored_snap = env
        .restore_snapshots
        .borrow()
        .first()
        .and_then(|s| s.clone())
        .expect("Round 43 P2-2: outer rollback must restore the original snapshot");
    assert!(
        !restored_snap.was_active,
        "Round 43 P2-2: outer rollback snapshot must suppress reactivation (was_active=false) after observed shutdown"
    );
    #[cfg(target_os = "linux")]
    assert!(
        restored_snap.was_liveness_uncertain && restored_snap.preserve_shutdown,
        "Round 43 P2-2 / Round 44 P3-1: Linux rollback snapshot must mark was_liveness_uncertain=true and preserve_shutdown=true"
    );
}

#[test]
fn round44_p2_3_and_p3_3_snapshot_preflight_zero_mutations_and_custom_worker_prompt() {
    // Child branch for Round 46 P3-6: verify empty `PATH=""` does not match a
    // bare executable in cwd `.` without mutating the parent process's cwd.
    if let Some(empty_bin) = std::env::var_os("CRYO_EMPTY_PATH_CWD_CHILD") {
        let res = crate::lifecycle::resolve_agent_executable_in_path(
            "cryo-only-in-cwd-tool",
            Some(std::path::Path::new(&empty_bin)),
            Some(std::ffi::OsStr::new("")),
        );
        assert!(
            res.is_err(),
            "Round 45 P3-6: empty PATH=\"\" must not resolve bare command from cwd `.`: {res:?}"
        );
        return;
    }

    let _env_lock = crate::test_support::EnvVarGuard::hold();

    // 1. Round 44 P2-3: When `snapshot_service()` fails (e.g. missing `busctl`,
    //    failed `Ping`, or unsupported loaded-unit schema on Linux), `run_setup`
    //    MUST abort BEFORE creating voice config, writing `cryohub.toml`, or
    //    creating the owner token!
    let mut env_fail = FakeEnv::new();
    env_fail.config_existed_before = false;
    env_fail.fail_snapshot_err = Some(
        "busctl is required for verified systemd unit inspection; run `CRYO_NO_SERVICE=1 cryohub start --foreground` instead (and retrieve your login token with `cryohub token owner`)".into(),
    );
    let mut inp_f = Cursor::new(b"\ny\nsecret-voice-key\n".to_vec());
    let mut out_f = Vec::new();
    let err_f = run_setup(
        &SetupOptions {
            no_tailscale: true,
            ..Default::default()
        },
        &env_fail,
        &mut inp_f,
        &mut out_f,
        TTY,
    )
    .unwrap_err();
    assert!(
        format!("{err_f:#}").contains("CRYO_NO_SERVICE=1 cryohub start --foreground")
            && format!("{err_f:#}").contains("cryohub token owner"),
        "Round 44 P2-3/P3-2: expected busctl snapshot preflight error: {err_f:#}"
    );
    assert_eq!(
        *env_fail.voice_create_calls.borrow(),
        0,
        "Round 44 P2-3: snapshot preflight failure must not create voice config"
    );
    assert_eq!(
        *env_fail.save_calls.borrow(),
        0,
        "Round 44 P2-3: snapshot preflight failure must not write cryohub.toml"
    );
    assert_eq!(
        *env_fail.owner_token_calls.borrow(),
        0,
        "Round 44 P2-3: snapshot preflight failure must not create owner token"
    );
    assert!(
        env_fail.service_calls.borrow().is_empty(),
        "Round 44 P2-3: snapshot preflight failure must not invoke service install"
    );

    // 2. Round 44 P3-3: When zero built-in runners are detected on PATH:
    //    (a) Interactive setup STILL offers the free-form worker prompt so
    //        custom-only installations can configure their runner cleanly!
    let mut env_custom = FakeEnv::new();
    env_custom.installed_agents = vec!["my-custom-runner".into()];
    let mut inp_c = Cursor::new(b"my-custom-runner --fast\nn\n".to_vec());
    let mut out_c = Vec::new();
    run_setup(
        &SetupOptions {
            no_tailscale: true,
            ..Default::default()
        },
        &env_custom,
        &mut inp_c,
        &mut out_c,
        TTY,
    )
    .unwrap();
    let stdout_c = String::from_utf8_lossy(&out_c);
    assert!(
        stdout_c.contains("Default worker agent") && stdout_c.contains("--default-agent"),
        "Round 44 P3-3: interactive setup with zero built-in runners must prompt for custom command:\n{stdout_c}"
    );
    assert_eq!(
        env_custom.config.borrow().default_agent,
        "my-custom-runner --fast",
        "Round 44 P3-3: interactive custom worker command must be persisted"
    );

    //    (b) Non-interactive (`--yes`) setup with zero built-in runners keeps
    //        default and advertises `--default-agent <cmd>`.
    let mut env_ni = FakeEnv::new();
    env_ni.installed_agents = vec!["my-custom-runner".into()];
    let mut inp_ni = Cursor::new(Vec::new());
    let mut out_ni = Vec::new();
    run_setup(
        &SetupOptions {
            no_tailscale: true,
            yes: true,
            ..Default::default()
        },
        &env_ni,
        &mut inp_ni,
        &mut out_ni,
        TTY,
    )
    .unwrap();
    let stdout_ni = String::from_utf8_lossy(&out_ni);
    assert!(
        stdout_ni.contains("--default-agent"),
        "Round 44 P3-3: non-interactive setup with zero built-in runners must advertise --default-agent:\n{stdout_ni}"
    );

    // 3. Round 45 P3-6 & Round 46 P3-6: Empty `PATH=""` validation MUST NOT
    //    implicitly search cwd `.` (matching `spawn_agent_with_dir`'s empty-PATH
    //    semantics), executed in an isolated child process so the test never
    //    mutates the parent process-wide working directory.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let tmp_cwd = tempfile::tempdir().unwrap();
        let empty_bin = tempfile::tempdir().unwrap();
        let cwd_tool = tmp_cwd.path().join("cryo-only-in-cwd-tool");
        std::fs::write(&cwd_tool, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&cwd_tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .current_dir(tmp_cwd.path())
            .env("CRYO_EMPTY_PATH_CWD_CHILD", empty_bin.path())
            .args([
                "--exact",
                "hub::setup::tests::round44_p2_3_and_p3_3_snapshot_preflight_zero_mutations_and_custom_worker_prompt",
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "Round 46 P3-6: isolated empty-PATH cwd child check failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // 4. Round 46 P3-4: Relative `chamber_root` MUST be rejected BEFORE any
    //    setup mutation (voice config, cryohub.toml, owner token, or service).
    {
        let env_rel = FakeEnv::new();
        env_rel.config.borrow_mut().chamber_root = PathBuf::from("chambers");
        let mut inp_r = Cursor::new(Vec::new());
        let mut out_r = Vec::new();
        let err_r = run_setup(
            &SetupOptions {
                no_tailscale: true,
                yes: true,
                ..Default::default()
            },
            &env_rel,
            &mut inp_r,
            &mut out_r,
            TTY,
        )
        .unwrap_err();
        assert!(
            format!("{err_r:#}").contains("chamber_root")
                && format!("{err_r:#}").contains("must be an absolute path"),
            "Round 46 P3-4: relative chamber_root must be rejected before setup mutations: {err_r:#}"
        );
        assert_eq!(*env_rel.voice_create_calls.borrow(), 0);
        assert_eq!(*env_rel.save_calls.borrow(), 0);
        assert_eq!(*env_rel.owner_token_calls.borrow(), 0);
        assert!(env_rel.service_calls.borrow().is_empty());
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn round47_p2_2_readiness_shutdown_suppresses_rollback_and_p3_7_config_validation() {
    let _env_lock = crate::test_support::EnvVarGuard::hold();

    let make_active_snap = || {
        let mut snap = fake_service_snapshot();
        #[cfg(target_os = "linux")]
        {
            snap.unit_file_state = "enabled".into();
            snap.was_active = true;
        }
        #[cfg(target_os = "macos")]
        {
            snap.was_loaded = true;
            snap.was_active = true;
        }
        snap
    };
    let make_shutdown_err = || {
        anyhow::Error::new(crate::service::ServiceShutdownInProgressError(
            anyhow::anyhow!("unit entered deactivating during readiness polling"),
        ))
    };

    // 1. Round 47 P2-2: Shutdown observed during readiness polling MUST suppress
    //    snapshot reactivation across ALL readiness checkpoints:
    //    (a) Initial post-install `verify_service_active`
    //    (b) Initial post-install `verify_hub_ready`
    //    (c) Tailscale `AlreadyServing` reload `verify_service_active`
    //    (d) Tailscale `Available` pre-enable `verify_hub_ready`
    //    (e) Tailscale `Available` post-enable reload `verify_service_active`
    //    (f) Tailscale `Available` post-enable `verify_hub_ready`
    enum ReadyCase {
        InitialActive,
        InitialReady,
        AlreadyServingActive,
        AvailablePreEnableReady,
        AvailablePostEnableActive,
        AvailablePostEnableReady,
    }
    for (name, case) in [
        ("initial_verify_service_active", ReadyCase::InitialActive),
        ("initial_verify_hub_ready", ReadyCase::InitialReady),
        (
            "tailscale_already_serving_active",
            ReadyCase::AlreadyServingActive,
        ),
        (
            "tailscale_available_pre_enable_ready",
            ReadyCase::AvailablePreEnableReady,
        ),
        (
            "tailscale_available_post_enable_active",
            ReadyCase::AvailablePostEnableActive,
        ),
        (
            "tailscale_available_post_enable_ready",
            ReadyCase::AvailablePostEnableReady,
        ),
    ] {
        let mut env = FakeEnv::new();
        env.service_installed = true;
        *env.service_snapshot_override.borrow_mut() = Some(make_active_snap());
        let mut opts = SetupOptions {
            yes: true,
            ..Default::default()
        };
        match case {
            ReadyCase::InitialActive => {
                opts.no_tailscale = true;
                env.service_active_results_queue
                    .borrow_mut()
                    .push_back(Err(make_shutdown_err()));
            }
            ReadyCase::InitialReady => {
                opts.no_tailscale = true;
                env.ready_results_queue
                    .borrow_mut()
                    .push_back(Err(make_shutdown_err()));
            }
            ReadyCase::AlreadyServingActive => {
                opts.tailscale = true;
                env.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
                *env.tailscale_state.borrow_mut() = TailscaleServeState::AlreadyServing {
                    url: "https://box.ts.net".into(),
                    host: "box.ts.net".into(),
                };
                env.service_active_results_queue
                    .borrow_mut()
                    .push_back(Ok(TEST_PID));
                env.service_active_results_queue
                    .borrow_mut()
                    .push_back(Err(make_shutdown_err()));
            }
            ReadyCase::AvailablePreEnableReady => {
                opts.tailscale = true;
                env.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
                *env.tailscale_state.borrow_mut() = TailscaleServeState::Available;
                env.ready_results_queue
                    .borrow_mut()
                    .push_back(Ok("http://127.0.0.1:8765".into()));
                env.ready_results_queue
                    .borrow_mut()
                    .push_back(Err(make_shutdown_err()));
            }
            ReadyCase::AvailablePostEnableActive => {
                opts.tailscale = true;
                env.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
                *env.tailscale_state.borrow_mut() = TailscaleServeState::Available;
                env.service_active_results_queue
                    .borrow_mut()
                    .push_back(Ok(TEST_PID));
                env.service_active_results_queue
                    .borrow_mut()
                    .push_back(Ok(TEST_PID));
                env.service_active_results_queue
                    .borrow_mut()
                    .push_back(Ok(TEST_PID));
                env.service_active_results_queue
                    .borrow_mut()
                    .push_back(Err(make_shutdown_err()));
            }
            ReadyCase::AvailablePostEnableReady => {
                opts.tailscale = true;
                env.tailscale_id = Some(ts_id("node-1", "box.ts.net"));
                *env.tailscale_state.borrow_mut() = TailscaleServeState::Available;
                env.ready_results_queue
                    .borrow_mut()
                    .push_back(Ok("http://127.0.0.1:8765".into()));
                env.ready_results_queue
                    .borrow_mut()
                    .push_back(Ok("http://127.0.0.1:8765".into()));
                env.ready_results_queue
                    .borrow_mut()
                    .push_back(Ok("http://127.0.0.1:8765".into()));
                env.ready_results_queue
                    .borrow_mut()
                    .push_back(Err(make_shutdown_err()));
            }
        }
        let mut inp = Cursor::new(Vec::new());
        let mut out = Vec::new();
        let err = run_setup(&opts, &env, &mut inp, &mut out, TTY).unwrap_err();
        assert!(
            format!("{err:#}").contains("deactivating"),
            "Round 47 P2-2 ({name}): expected shutdown-in-progress error: {err:#}"
        );
        let restored_snap = env
            .restore_snapshots
            .borrow()
            .first()
            .and_then(|s| s.clone())
            .unwrap_or_else(|| {
                panic!("Round 47 P2-2 ({name}): outer rollback must restore snapshot")
            });
        assert!(
            !restored_snap.was_active,
            "Round 47 P2-2 ({name}): rollback snapshot must suppress reactivation (was_active=false)"
        );
        #[cfg(target_os = "linux")]
        assert!(
            restored_snap.was_liveness_uncertain && restored_snap.preserve_shutdown,
            "Round 47 P2-2 ({name}): Linux rollback snapshot must set was_liveness_uncertain & preserve_shutdown"
        );
    }

    // 2. Round 47 P3-7: `effective_config()` MUST reject a relative `chamber_root`
    //    BEFORE saving CLI overrides (`--port 9001`), AND `hub::serve()` (daemon
    //    startup path) MUST also reject a relative `chamber_root` before binding!
    let tmp = tempfile::tempdir().unwrap();
    let cfg_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    std::fs::create_dir_all(cfg_home.join("cryo")).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    let cfg_path = cfg_home.join("cryo/cryohub.toml");
    let orig_toml =
        "host = \"127.0.0.1\"\nport = 8765\nchamber_root = \"chambers\"\npublic = true\n";
    std::fs::write(&cfg_path, orig_toml).unwrap();
    drop(_env_lock);
    let _guard = crate::test_support::EnvVarGuard::set_paths(&[
        ("XDG_CONFIG_HOME", cfg_home.as_path()),
        ("XDG_STATE_HOME", state_home.as_path()),
    ]);
    let eff_err = crate::hub::config::effective_config(None, Some(9001), None, None).unwrap_err();
    assert!(
        format!("{eff_err:#}").contains("chamber_root")
            && format!("{eff_err:#}").contains("must be an absolute path"),
        "Round 47 P3-7: effective_config must reject relative chamber_root: {eff_err:#}"
    );
    assert_eq!(
        std::fs::read_to_string(&cfg_path).unwrap(),
        orig_toml,
        "Round 47 P3-7: effective_config must NOT persist --port 9001 before rejecting relative chamber_root"
    );
    let rt = tokio::runtime::Runtime::new().unwrap();
    let serve_err = rt
        .block_on(crate::hub::serve("127.0.0.1", 8765, true))
        .unwrap_err();
    assert!(
        format!("{serve_err:#}").contains("chamber_root")
            && format!("{serve_err:#}").contains("must be an absolute path"),
        "Round 47 P3-7: hub::serve() daemon path must also reject relative chamber_root: {serve_err:#}"
    );
}

/// Round 54 P2-5 & P3-1:
/// 1. Real-filesystem `cryohub setup` rollback cleans up newly minted owner
///    credentials (both absent and invite-only stores) AND empty chamber-root
///    directories created by setup on post-token cancellation or verified clean
///    service failure, AND rolls back immediately on token finalization failures.
/// 2. Descriptor-relative `create_owned_dirs` pins the parent directory FD
///    before `mkdirat` so retargeting a parent symlink between `mkdirat` and
///    capture removes ONLY the directory actually created and never claims an
///    unrelated empty directory under the new symlink target!
#[test]
fn round54_p2_5_and_p3_1_setup_token_and_dir_rollback_with_symlink_retarget() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_home = tmp.path().join("cfg");
    let state_home = tmp.path().join("state");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(cfg_home.join("cryo")).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let _env_guard = crate::test_support::EnvVarGuard::set_paths(&[
        ("HOME", home.as_path()),
        ("XDG_CONFIG_HOME", cfg_home.as_path()),
        ("XDG_STATE_HOME", state_home.as_path()),
    ]);

    struct RealTokenDirHybrid {
        real: RealSetupEnv,
        fake: FakeEnv,
        cancel_after_token: std::cell::Cell<bool>,
    }
    impl SetupEnv for RealTokenDirHybrid {
        fn acquire_setup_lock(&self) -> Result<Box<dyn SetupTransactionGuard>> {
            self.fake.acquire_setup_lock()
        }
        fn read_config_bytes(&self) -> Result<Option<Vec<u8>>> {
            self.real.read_config_bytes()
        }
        fn read_config_state(&self) -> Result<Option<ConfigFileState>> {
            self.real.read_config_state()
        }
        fn write_config_bytes(&self, bytes: &[u8]) -> Result<()> {
            self.real.write_config_bytes(bytes)
        }
        fn write_config_bytes_checked(
            &self,
            bytes: &[u8],
            expected: Option<&ConfigFileState>,
        ) -> Result<ConfigFileState> {
            self.real.write_config_bytes_checked(bytes, expected)
        }
        fn load_config(&self) -> Result<HubConfig> {
            self.real.load_config()
        }
        fn save_config(&self, config: &HubConfig) -> Result<Vec<u8>> {
            self.real.save_config(config)
        }
        fn save_config_checked(
            &self,
            config: &HubConfig,
            expected: Option<&ConfigFileState>,
        ) -> Result<ConfigFileState> {
            self.real.save_config_checked(config, expected)
        }
        fn remove_config(&self) -> Result<()> {
            self.real.remove_config()
        }
        fn remove_config_checked(&self, expected: &ConfigFileState) -> Result<bool> {
            self.real.remove_config_checked(expected)
        }
        fn config_path(&self) -> PathBuf {
            self.real.config_path()
        }
        fn voice_config_path(&self) -> PathBuf {
            self.real.voice_config_path()
        }
        fn voice_config_exists(&self) -> bool {
            self.fake.voice_config_exists()
        }
        fn read_voice_config_state(&self) -> Result<Option<ConfigFileState>> {
            self.fake.read_voice_config_state()
        }
        fn load_voice_config(&self) -> Result<Option<VoiceConfig>> {
            self.fake.load_voice_config()
        }
        fn create_voice_config_exclusive(&self, config: &VoiceConfig) -> Result<Option<Vec<u8>>> {
            self.fake.create_voice_config_exclusive(config)
        }
        fn remove_voice_config_if_unchanged(&self, expected_bytes: &[u8]) -> Result<bool> {
            self.fake.remove_voice_config_if_unchanged(expected_bytes)
        }
        fn read_secret_line(
            &self,
            prompt: &str,
            input: &mut dyn BufRead,
            output: &mut dyn Write,
            stdin_tty: bool,
        ) -> Result<Option<String>> {
            self.fake.read_secret_line(prompt, input, output, stdin_tty)
        }
        fn ensure_chamber_root(&self, dir: &std::path::Path) -> Result<()> {
            self.real.ensure_chamber_root(dir)
        }
        fn ensure_chamber_root_tracked(
            &self,
            dir: &std::path::Path,
        ) -> Result<Option<crate::hub::config::OwnedDirGuard>> {
            self.real.ensure_chamber_root_tracked(dir)
        }
        fn ensure_owner_token(&self) -> Result<String> {
            self.ensure_owner_token_with_receipt().map(|(t, _)| t)
        }
        fn ensure_owner_token_with_receipt(
            &self,
        ) -> Result<(String, Option<crate::hub::auth::TokenMutationReceipt>)> {
            let res = self.real.ensure_owner_token_with_receipt();
            if self.cancel_after_token.get() {
                *self.fake.cancelled.borrow_mut() = true;
            }
            res
        }
        fn validate_agent(&self, cmd: &str) -> Result<()> {
            self.fake.validate_agent(cmd)
        }
        fn normalize_agent_command(&self, raw: &str) -> Result<String> {
            self.fake.normalize_agent_command(raw)
        }
        fn snapshot_service(&self) -> Result<Option<crate::service::ServiceSnapshot>> {
            self.fake.snapshot_service()
        }
        fn install_or_restart_service(
            &self,
            config: &HubConfig,
            expected_snapshot: Option<&crate::service::ServiceSnapshot>,
            expected_receipt: Option<&crate::service::ServiceInstallReceipt>,
        ) -> Result<(PathBuf, crate::service::ServiceInstallReceipt)> {
            self.fake
                .install_or_restart_service(config, expected_snapshot, expected_receipt)
        }
        fn restore_service(
            &self,
            snapshot: Option<&crate::service::ServiceSnapshot>,
            created_receipt: Option<&crate::service::ServiceInstallReceipt>,
            force_public: bool,
            expected_open_config: Option<&crate::service::OpenRestoreConfigExpectation<'_>>,
        ) -> Result<crate::service::ServiceRestoreOutcome> {
            self.fake.restore_service(
                snapshot,
                created_receipt,
                force_public,
                expected_open_config,
            )
        }
        fn install_mutation_cancel_guard(&self) -> Result<Box<dyn std::any::Any>> {
            self.fake.install_mutation_cancel_guard()
        }
        fn is_cancelled(&self) -> bool {
            self.fake.is_cancelled()
        }
        fn verify_service_active(&self) -> Result<u32> {
            self.fake.verify_service_active()
        }
        fn verify_hub_ready(
            &self,
            host: &str,
            port: u16,
            token: &str,
            host_header: Option<&str>,
            expected_pid: Option<u32>,
        ) -> Result<String> {
            self.fake
                .verify_hub_ready(host, port, token, host_header, expected_pid)
        }
        fn verify_remote_origin(
            &self,
            url: &str,
            token: &str,
            expected_pid: Option<u32>,
        ) -> Result<()> {
            self.fake.verify_remote_origin(url, token, expected_pid)
        }
        fn tailscale_identity(&self) -> Option<TailscaleIdentity> {
            self.fake.tailscale_identity()
        }
        fn tailscale_serve_state(
            &self,
            dns_name: &str,
            hub_host: &str,
            port: u16,
        ) -> TailscaleServeState {
            self.fake.tailscale_serve_state(dns_name, hub_host, port)
        }
        fn enable_tailscale_serve(&self, port: u16, interactive: bool) -> Result<()> {
            self.fake.enable_tailscale_serve(port, interactive)
        }
    }

    let cfg_path = cfg_home.join("cryo/cryohub.toml");
    let tokens_path = cfg_home.join("cryo/cryohub-tokens.json");
    let new_chamber_root = tmp.path().join("setup-new-chambers/nested");
    let orig_toml = format!(
        "host = \"127.0.0.1\"\nport = 8765\nchamber_root = \"{}\"\npublic = false\n",
        new_chamber_root.display()
    );

    // 1a. Absent token store + newly created chamber_root + post-token cancellation:
    std::fs::write(&cfg_path, &orig_toml).unwrap();
    let _ = std::fs::remove_file(&tokens_path);
    let _ = std::fs::remove_dir_all(tmp.path().join("setup-new-chambers"));
    let hybrid_absent = RealTokenDirHybrid {
        real: RealSetupEnv {
            service_label: "hub",
        },
        fake: FakeEnv::new(),
        cancel_after_token: std::cell::Cell::new(true),
    };
    let mut input = Cursor::new(Vec::new());
    let mut output = Vec::new();
    let err_absent = run_setup(
        &SetupOptions {
            yes: true,
            no_tailscale: true,
            ..Default::default()
        },
        &hybrid_absent,
        &mut input,
        &mut output,
        TTY,
    )
    .unwrap_err();
    assert!(
        format!("{err_absent:#}").contains("interrupted"),
        "R54-P2-5 (absent): expected cancellation error: {err_absent:#}"
    );
    assert!(
        !tokens_path.exists(),
        "R54-P2-5 (absent): newly created cryohub-tokens.json MUST be rolled back on post-token cancellation"
    );
    assert!(
        !tmp.path().join("setup-new-chambers").exists(),
        "R54-P2-5 (absent): newly created empty chamber_root directories MUST be rolled back"
    );
    assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), orig_toml);

    // 1b. Invite-only token store + clean ServiceInstallCleanError:
    let invite_only = r#"{"owner":null,"invites":[{"name":"alice","token":"inv-r54","chambers":["lab"],"access":"collaborator"}]}"#;
    std::fs::write(&cfg_path, &orig_toml).unwrap();
    std::fs::write(&tokens_path, invite_only).unwrap();
    let mut fake_clean_fail = FakeEnv::new();
    fake_clean_fail.fail_install_service_clean = true;
    let hybrid_invite = RealTokenDirHybrid {
        real: RealSetupEnv {
            service_label: "hub",
        },
        fake: fake_clean_fail,
        cancel_after_token: std::cell::Cell::new(false),
    };
    let mut input2 = Cursor::new(Vec::new());
    let mut output2 = Vec::new();
    let _err_invite = run_setup(
        &SetupOptions {
            yes: true,
            no_tailscale: true,
            ..Default::default()
        },
        &hybrid_invite,
        &mut input2,
        &mut output2,
        TTY,
    )
    .unwrap_err();
    let restored_store = crate::hub::tokens::load_tokens(&tokens_path).unwrap();
    assert!(
        restored_store.owner.is_none(),
        "R54-P2-5 (invite-only): clean service-install failure MUST roll back newly minted owner token"
    );
    assert!(
        restored_store.invites.iter().any(|i| i.name == "alice"),
        "R54-P2-5 (invite-only): existing invite 'alice' must be preserved"
    );
    assert!(
        !tmp.path().join("setup-new-chambers").exists(),
        "R54-P2-5 (invite-only): newly created empty chamber_root MUST be rolled back"
    );

    // 1c. Both finalization failure injections on RealSetupEnv::ensure_owner_token_with_receipt:
    for (case_name, fail_file) in [("aside_file_remove", true), ("aside_dir_remove", false)] {
        std::fs::write(&tokens_path, invite_only).unwrap();
        let real_env = RealSetupEnv {
            service_label: "hub",
        };
        if fail_file {
            crate::persistence::set_test_fail_aside_file_remove(true);
        } else {
            crate::persistence::set_test_fail_aside_dir_remove(true);
        }
        let err_fin = real_env.ensure_owner_token_with_receipt().unwrap_err();
        crate::persistence::set_test_fail_aside_file_remove(false);
        crate::persistence::set_test_fail_aside_dir_remove(false);
        assert!(
            !format!("{err_fin:#}").contains("also failed to roll back published token store"),
            "R54-P2-5 ({case_name}): RealSetupEnv finalization failure must cleanly roll back: {err_fin:#}"
        );
        let after_fin = crate::hub::tokens::load_tokens(&tokens_path).unwrap();
        assert!(
            after_fin.owner.is_none() && after_fin.invites.iter().any(|i| i.name == "alice"),
            "R54-P2-5 ({case_name}): invite-only store must be restored cleanly after finalization failure"
        );
    }

    // 2. Round 54 P3-1: Retarget parent symlink `link` from `target_a` to
    //    `target_b` (which already contains an unrelated empty dir `chambers`)
    //    right after `mkdirat` -> rollback MUST remove ONLY `target_a/chambers`
    //    and leave `target_b/chambers` completely untouched!
    #[cfg(unix)]
    {
        let target_a = tmp.path().join("sym-target-a");
        let target_b = tmp.path().join("sym-target-b");
        std::fs::create_dir_all(&target_a).unwrap();
        std::fs::create_dir_all(target_b.join("chambers")).unwrap();
        let link = tmp.path().join("sym-parent-link");
        std::os::unix::fs::symlink(&target_a, &link).unwrap();

        let link_for_hook = link.clone();
        let target_b_for_hook = target_b.clone();
        let retargeted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let retargeted_hook = retargeted.clone();
        crate::hub::config::set_test_after_mkdirat_hook(Some(Box::new(move |_| {
            if !retargeted_hook.swap(true, std::sync::atomic::Ordering::SeqCst) {
                let _ = std::fs::remove_file(&link_for_hook);
                std::os::unix::fs::symlink(&target_b_for_hook, &link_for_hook).unwrap();
            }
        })));
        let mut dir_guard = crate::hub::config::create_owned_dirs(&link.join("chambers")).unwrap();
        crate::hub::config::set_test_after_mkdirat_hook(None);
        assert!(
            retargeted.load(std::sync::atomic::Ordering::SeqCst),
            "R54-P3-1: parent symlink retarget hook must have fired after mkdirat"
        );
        assert!(
            target_a.join("chambers").is_dir(),
            "R54-P3-1: mkdirat must have created target_a/chambers"
        );
        dir_guard.rollback().unwrap();
        assert!(
            !target_a.join("chambers").exists(),
            "R54-P3-1: rollback must remove the actually created target_a/chambers via pinned parent_fd"
        );
        assert!(
            target_b.join("chambers").is_dir(),
            "R54-P3-1: rollback MUST NOT remove unrelated pre-existing target_b/chambers after parent symlink retarget!"
        );

        // 2b. Round 55 P3-1: Move the newly created `chambers` child aside and
        //     substitute a pre-existing empty directory owned by the same user
        //     immediately after publication -> because ownership was pinned
        //     BEFORE `renameat_dir_noreplace`, rollback MUST detect the inode
        //     mismatch and leave the substituted empty directory untouched!
        let sub_parent = tmp.path().join("child-sub-parent");
        let displaced = tmp.path().join("child-sub-displaced");
        let pre_existing_empty = tmp.path().join("child-sub-preexisting-empty");
        std::fs::create_dir_all(&sub_parent).unwrap();
        std::fs::create_dir_all(&pre_existing_empty).unwrap();
        let sub_target = sub_parent.join("chambers");
        let sub_target_hook = sub_target.clone();
        let displaced_hook = displaced.clone();
        let pre_empty_hook = pre_existing_empty.clone();
        let substituted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let substituted_hook = substituted.clone();
        crate::hub::config::set_test_after_mkdirat_hook(Some(Box::new(move |_| {
            if !substituted_hook.swap(true, std::sync::atomic::Ordering::SeqCst) {
                std::fs::rename(&sub_target_hook, &displaced_hook).unwrap();
                std::fs::rename(&pre_empty_hook, &sub_target_hook).unwrap();
            }
        })));
        let mut sub_guard = crate::hub::config::create_owned_dirs(&sub_target).unwrap();
        crate::hub::config::set_test_after_mkdirat_hook(None);
        assert!(
            substituted.load(std::sync::atomic::Ordering::SeqCst),
            "R55-P3-1: child-substitution hook must have fired"
        );
        sub_guard.rollback().unwrap();
        assert!(
            sub_target.is_dir(),
            "R55-P3-1: rollback MUST NOT remove an empty replacement directory substituted after publication!"
        );

        // 2c. Round 56 P3-2: Substitute a pre-existing empty directory AFTER
        //     rollback's pre-check `fstatat` succeeds and BEFORE atomic
        //     isolation/removal -> rollback MUST isolate, detect the inode
        //     mismatch, restore the replacement directory intact without
        //     deleting it, and leave zero temporary `.cryo-dir-rm.*` siblings!
        use std::os::unix::fs::MetadataExt;
        let rb_parent = tmp.path().join("r56-rb-race-parent");
        let rb_displaced = tmp.path().join("r56-rb-displaced");
        let rb_replacement = tmp.path().join("r56-rb-replacement");
        std::fs::create_dir_all(&rb_parent).unwrap();
        std::fs::create_dir_all(&rb_replacement).unwrap();
        let repl_meta = std::fs::metadata(&rb_replacement).unwrap();
        let repl_id = (repl_meta.dev(), repl_meta.ino());

        let rb_target = rb_parent.join("chambers");
        let mut rb_guard = crate::hub::config::create_owned_dirs(&rb_target).unwrap();
        let rb_target_hook = rb_target.clone();
        let rb_displaced_hook = rb_displaced.clone();
        let rb_replacement_hook = rb_replacement.clone();
        let rb_hook_fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let rb_hook_fired_cb = rb_hook_fired.clone();
        crate::hub::config::set_test_before_dir_rollback_isolate_hook(Some(Box::new(
            move |name| {
                if name == "chambers"
                    && !rb_hook_fired_cb.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    std::fs::rename(&rb_target_hook, &rb_displaced_hook).unwrap();
                    std::fs::rename(&rb_replacement_hook, &rb_target_hook).unwrap();
                }
            },
        )));
        rb_guard.rollback().unwrap();
        crate::hub::config::set_test_before_dir_rollback_isolate_hook(None);
        assert!(
            rb_hook_fired.load(std::sync::atomic::Ordering::SeqCst),
            "R56-P3-2: rollback-isolation race hook must have fired"
        );
        let preserved_meta = std::fs::metadata(&rb_target)
            .expect("R56-P3-2: replacement directory must be preserved intact after rollback race");
        assert!(preserved_meta.is_dir());
        assert_eq!(
            (preserved_meta.dev(), preserved_meta.ino()),
            repl_id,
            "R56-P3-2: preserved directory must retain the exact replacement inode"
        );
        let leftovers: Vec<_> = std::fs::read_dir(&rb_parent)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".cryo-dir-rm."))
            .collect();
        assert!(
            leftovers.is_empty(),
            "R56-P3-2: rollback must leave zero temporary isolation dirs, found: {leftovers:?}"
        );

        // 2d. Round 57 P2-5:
        //     (i) Already-populated directory is skipped BEFORE isolation (never moved!).
        let pop_root = tmp.path().join("r57-populated-skip");
        let mut pop_guard = crate::hub::config::create_owned_dirs(&pop_root).unwrap();
        std::fs::write(pop_root.join("user-file.txt"), "keep").unwrap();
        let moved_populated = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let moved_populated_cb = moved_populated.clone();
        crate::hub::config::set_test_before_dir_rollback_isolate_hook(Some(Box::new(move |_| {
            moved_populated_cb.store(true, std::sync::atomic::Ordering::SeqCst);
        })));
        pop_guard.rollback().unwrap();
        crate::hub::config::set_test_before_dir_rollback_isolate_hook(None);
        assert!(
            !moved_populated.load(std::sync::atomic::Ordering::SeqCst),
            "R57-P2-5: already-populated directory must be skipped BEFORE isolation"
        );
        assert_eq!(
            std::fs::read_to_string(pop_root.join("user-file.txt")).unwrap(),
            "keep"
        );

        //     (ii) Post-isolation population + concurrent recreation of original
        //          pathname -> rollback MUST return Err naming the preserved
        //          `.cryo-dir-rm.*` path, stop ancestor cleanup (keeping parent
        //          intact), and preserve the populated contents!
        let nested_base = tmp.path().join("r57-nested-base");
        std::fs::create_dir_all(&nested_base).unwrap();
        let nested_parent = nested_base.join("outer");
        let nested_child = nested_parent.join("inner");
        let mut nested_guard = crate::hub::config::create_owned_dirs(&nested_child).unwrap();
        let preserved_iso_seen = std::sync::Arc::new(std::sync::Mutex::new(None::<PathBuf>));
        let preserved_iso_cb = preserved_iso_seen.clone();
        crate::hub::config::set_test_after_dir_rollback_isolate_hook(Some(Box::new(
            move |orig_p, iso_p| {
                if orig_p.file_name().and_then(|n| n.to_str()) == Some("inner") {
                    std::fs::write(iso_p.join("late.txt"), "precious").unwrap();
                    std::fs::create_dir(orig_p).unwrap();
                    *preserved_iso_cb.lock().unwrap() = Some(iso_p.to_path_buf());
                }
            },
        )));
        let rb_err = nested_guard.rollback().unwrap_err();
        crate::hub::config::set_test_after_dir_rollback_isolate_hook(None);
        let preserved_iso = preserved_iso_seen
            .lock()
            .unwrap()
            .clone()
            .expect("R57-P2-5: after-isolate hook must have fired");
        assert!(
            format!("{rb_err:#}").contains(&preserved_iso.display().to_string()),
            "R57-P2-5: rollback error must report preserved path '{}', got: {rb_err:#}",
            preserved_iso.display()
        );
        assert!(
            nested_parent.is_dir(),
            "R57-P2-5: ancestor cleanup must halt when child restoration fails"
        );
        assert_eq!(
            std::fs::read_to_string(preserved_iso.join("late.txt")).unwrap(),
            "precious",
            "R57-P2-5: populated contents inside preserved isolation dir must remain intact"
        );

        // 2e. Round 57 P2-12: Replacing the `.cryo-tmp.*` staged source right
        //     before `atomic_exchange_paths` MUST fail publication AND preserve
        //     the displaced original instead of claiming Ok or deleting it!
        let p212_dir = tmp.path().join("r57-p2-12");
        std::fs::create_dir_all(&p212_dir).unwrap();
        let target_file = p212_dir.join("cryohub.toml");
        let orig_bytes = b"host = \"127.0.0.1\"\nport = 8765\npublic = true\n";
        std::fs::write(&target_file, orig_bytes).unwrap();
        let (_, orig_id) = crate::persistence::read_regular_file_bounded(
            &target_file,
            "cryohub.toml",
            crate::persistence::MAX_CONFIG_FILE_BYTES,
        )
        .unwrap()
        .unwrap();
        let p212_dir_hook = p212_dir.clone();
        let swapped_staged = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let swapped_staged_cb = swapped_staged.clone();
        crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |_| {
            for ent in std::fs::read_dir(&p212_dir_hook).unwrap().flatten() {
                if ent
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".cryohub.toml.cryo-tmp.")
                {
                    let attacker = p212_dir_hook.join("attacker-tmp");
                    std::fs::write(&attacker, b"host = \"0.0.0.0\"\npublic = false\n").unwrap();
                    std::fs::rename(&attacker, ent.path()).unwrap();
                    swapped_staged_cb.store(true, std::sync::atomic::Ordering::SeqCst);
                    break;
                }
            }
        })));
        let pub_err = crate::persistence::write_file_checked_no_follow(
            &target_file,
            "cryohub.toml",
            b"host = \"127.0.0.1\"\nport = 9999\npublic = true\n",
            crate::persistence::MAX_CONFIG_FILE_BYTES,
            None,
            crate::persistence::ExpectedFileState::MustMatch {
                id: orig_id,
                bytes: orig_bytes,
            },
        )
        .unwrap_err();
        crate::persistence::set_test_pre_mutate_hook(None);
        assert!(
            swapped_staged.load(std::sync::atomic::Ordering::SeqCst),
            "R57-P2-12: staged-file replacement hook must have fired"
        );
        let partial = crate::persistence::partial_publish_mismatch(&pub_err)
            .expect("R57-P2-12: replaced staging file must return PartialPublishMismatchError");
        assert!(
            partial.staged_still_at_dest.is_none(),
            "R57-P2-12: must NOT claim staged ownership at destination"
        );
        let disp_path = partial
            .displaced_path
            .as_ref()
            .expect("R57-P2-12: displaced original must be preserved instead of deleted!");
        assert_eq!(
            std::fs::read(disp_path).unwrap(),
            orig_bytes,
            "R57-P2-12: preserved displaced original must match exact pre-exchange bytes"
        );
    }

    // 2f. Round 58 P2-8: If the staging `.cryo-tmp.*` file is replaced AND
    //     publication fails (because destination disappeared concurrently),
    //     `TempFileGuard::drop` MUST NOT unlink the concurrently replaced
    //     staging file!
    {
        let p28_dir = tmp.path().join("r58-p2-8-staged-guard");
        std::fs::create_dir_all(&p28_dir).unwrap();
        let target_file = p28_dir.join("cryohub.toml");
        let orig_bytes = b"host = \"127.0.0.1\"\nport = 8111\npublic = true\n";
        std::fs::write(&target_file, orig_bytes).unwrap();
        let (_, orig_id) = crate::persistence::read_regular_file_bounded(
            &target_file,
            "cryohub.toml",
            crate::persistence::MAX_CONFIG_FILE_BYTES,
        )
        .unwrap()
        .unwrap();
        let p28_dir_hook = p28_dir.clone();
        let target_hook = target_file.clone();
        let replaced_tmp_path = std::sync::Arc::new(std::sync::Mutex::new(None::<PathBuf>));
        let replaced_tmp_cb = replaced_tmp_path.clone();
        crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |_| {
            for ent in std::fs::read_dir(&p28_dir_hook).unwrap().flatten() {
                if ent
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".cryohub.toml.cryo-tmp.")
                {
                    let attacker = p28_dir_hook.join("attacker-replacement");
                    std::fs::write(&attacker, b"external-replacement-must-survive").unwrap();
                    std::fs::rename(&attacker, ent.path()).unwrap();
                    *replaced_tmp_cb.lock().unwrap() = Some(ent.path());
                    // Delete destination so atomic_exchange_paths returns NotFound
                    // and unwinds through `TempFileGuard::drop`!
                    std::fs::remove_file(&target_hook).unwrap();
                    break;
                }
            }
        })));
        let pub_err = crate::persistence::write_file_checked_no_follow(
            &target_file,
            "cryohub.toml",
            b"host = \"127.0.0.1\"\nport = 9999\npublic = true\n",
            crate::persistence::MAX_CONFIG_FILE_BYTES,
            None,
            crate::persistence::ExpectedFileState::MustMatch {
                id: orig_id,
                bytes: orig_bytes,
            },
        )
        .unwrap_err();
        crate::persistence::set_test_pre_mutate_hook(None);
        assert!(
            crate::persistence::is_file_identity_mismatch(&pub_err),
            "R58-P2-8: disappeared destination must return FileIdentityMismatchError: {pub_err:#}"
        );
        let kept_tmp = replaced_tmp_path
            .lock()
            .unwrap()
            .clone()
            .expect("R58-P2-8: pre-mutate hook must have replaced staging file");
        assert!(
            kept_tmp.exists(),
            "R58-P2-8: TempFileGuard::drop MUST NOT unlink a concurrently replaced staging file!"
        );
        assert_eq!(
            std::fs::read(&kept_tmp).unwrap(),
            b"external-replacement-must-survive",
            "R58-P2-8: replaced staging file contents must remain intact after error unwinding"
        );
    }

    // 2g. Round 59 P2-8: If the staging pathname is replaced DURING
    //     `TempFileGuard::matches_owned_staging`'s bounded read (after the
    //     read succeeded on the original FD, right before unlink), the post-read
    //     non-following `symlink_metadata(path)` check MUST catch the swap and
    //     preserve the replacement untouched!
    {
        let p28b_dir = tmp.path().join("r59-p2-8-mid-verify-swap");
        std::fs::create_dir_all(&p28b_dir).unwrap();
        let target_file = p28b_dir.join("cryohub.toml");
        let orig_bytes = b"host = \"127.0.0.1\"\nport = 8112\npublic = true\n";
        std::fs::write(&target_file, orig_bytes).unwrap();
        let (_, orig_id) = crate::persistence::read_regular_file_bounded(
            &target_file,
            "cryohub.toml",
            crate::persistence::MAX_CONFIG_FILE_BYTES,
        )
        .unwrap()
        .unwrap();
        let target_del = target_file.clone();
        // Force failed publication (destination disappears before atomic exchange)
        // so `TempFileGuard::drop` runs `matches_owned_staging`.
        crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |_| {
            std::fs::remove_file(&target_del).unwrap();
        })));
        let p28b_dir_hook = p28b_dir.clone();
        let swapped_mid_verify = std::sync::Arc::new(std::sync::Mutex::new(None::<PathBuf>));
        let swapped_cb = swapped_mid_verify.clone();
        crate::persistence::set_test_after_staging_verify_hook(Some(Box::new(move |tmp_p| {
            let attacker = p28b_dir_hook.join("mid-verify-replacement");
            std::fs::write(&attacker, b"mid-verify-replacement-must-survive").unwrap();
            std::fs::rename(&attacker, tmp_p).unwrap();
            *swapped_cb.lock().unwrap() = Some(tmp_p.to_path_buf());
        })));
        let err_mid = crate::persistence::write_file_checked_no_follow(
            &target_file,
            "cryohub.toml",
            b"host = \"127.0.0.1\"\nport = 9998\npublic = true\n",
            crate::persistence::MAX_CONFIG_FILE_BYTES,
            None,
            crate::persistence::ExpectedFileState::MustMatch {
                id: orig_id,
                bytes: orig_bytes,
            },
        )
        .unwrap_err();
        crate::persistence::set_test_pre_mutate_hook(None);
        crate::persistence::set_test_after_staging_verify_hook(None);
        assert!(
            crate::persistence::is_file_identity_mismatch(&err_mid),
            "R59-P2-8: disappeared destination must return FileIdentityMismatchError: {err_mid:#}"
        );
        let kept = swapped_mid_verify
            .lock()
            .unwrap()
            .clone()
            .expect("R59-P2-8: mid-verification replacement hook must have fired");
        assert!(
            kept.exists(),
            "R59-P2-8: TempFileGuard::drop MUST NOT unlink a file replaced during verification!"
        );
        assert_eq!(
            std::fs::read(&kept).unwrap(),
            b"mid-verify-replacement-must-survive",
            "R59-P2-8: mid-verification replacement bytes must remain intact"
        );
    }

    // 2h. Round 60 P2-7: On a SUCCESSFUL `atomic_exchange_paths`, if the
    //     displaced `tmp_path` is replaced AFTER displaced-object verification
    //     (e.g., while `matches_staged(path)` runs) and immediately before
    //     cleanup unlinks `tmp_path`, the final non-following identity check
    //     MUST catch the replacement, preserve it untouched, and surface
    //     `PartialPublishMismatchError` with `displaced_path`!
    {
        let p27_dir = tmp.path().join("r60-p2-7-success-exchange-swap");
        std::fs::create_dir_all(&p27_dir).unwrap();
        let target_file = p27_dir.join("cryohub.toml");
        let orig_bytes = b"host = \"127.0.0.1\"\nport = 8113\npublic = true\n";
        let next_bytes = b"host = \"127.0.0.1\"\nport = 9113\npublic = true\n";
        std::fs::write(&target_file, orig_bytes).unwrap();
        let (_, orig_id) = crate::persistence::read_regular_file_bounded(
            &target_file,
            "cryohub.toml",
            crate::persistence::MAX_CONFIG_FILE_BYTES,
        )
        .unwrap()
        .unwrap();
        let p27_dir_hook = p27_dir.clone();
        let swapped_disp = std::sync::Arc::new(std::sync::Mutex::new(None::<PathBuf>));
        let swapped_cb = swapped_disp.clone();
        crate::persistence::set_test_after_staging_verify_hook(Some(Box::new(move |tmp_p| {
            let attacker = p27_dir_hook.join("displaced-replacement");
            std::fs::write(&attacker, b"displaced-replacement-must-survive").unwrap();
            std::fs::rename(&attacker, tmp_p).unwrap();
            *swapped_cb.lock().unwrap() = Some(tmp_p.to_path_buf());
        })));
        let err_ok_swap = crate::persistence::write_file_checked_no_follow(
            &target_file,
            "cryohub.toml",
            next_bytes,
            crate::persistence::MAX_CONFIG_FILE_BYTES,
            None,
            crate::persistence::ExpectedFileState::MustMatch {
                id: orig_id,
                bytes: orig_bytes,
            },
        )
        .unwrap_err();
        crate::persistence::set_test_after_staging_verify_hook(None);
        let pm = crate::persistence::partial_publish_mismatch(&err_ok_swap)
            .expect("R60-P2-7: successful exchange cleanup identity mismatch must surface PartialPublishMismatchError");
        assert!(
            pm.published_cleanly_before_finalization_failure,
            "R60-P2-7: new file was cleanly published before finalization mismatch"
        );
        let kept = swapped_disp
            .lock()
            .unwrap()
            .clone()
            .expect("R60-P2-7: post-exchange hook must have fired");
        assert_eq!(
            pm.displaced_path.as_deref(),
            Some(kept.as_path()),
            "R60-P2-7: PartialPublishMismatchError must report preserved displaced_path"
        );
        assert!(
            kept.exists(),
            "R60-P2-7: successful atomic_exchange cleanup MUST NOT unlink a replaced tmp_path!"
        );
        assert_eq!(
            std::fs::read(&kept).unwrap(),
            b"displaced-replacement-must-survive",
            "R60-P2-7: replacement contents at displaced tmp_path must remain intact"
        );
        assert_eq!(
            std::fs::read(&target_file).unwrap(),
            next_bytes,
            "R60-P2-7: published destination file should contain next_bytes"
        );
    }

    // 2h-b. Round 61 P2-2: Same-length in-place edit (`port = 8113` -> `port = 8114`)
    //       on the displaced `tmp_path` during SUCCESSFUL `atomic_exchange_paths`
    //       (keeping identical dev, ino, and byte length!) MUST be caught and
    //       preserved untouched!
    {
        let p22_dir = tmp.path().join("r61-p2-2-inplace-exchange");
        std::fs::create_dir_all(&p22_dir).unwrap();
        let target_file = p22_dir.join("cryohub.toml");
        let orig_bytes = b"host = \"127.0.0.1\"\nport = 8113\npublic = true\n";
        let edited_bytes = b"host = \"127.0.0.1\"\nport = 8114\npublic = true\n";
        assert_eq!(orig_bytes.len(), edited_bytes.len());
        let next_bytes = b"host = \"127.0.0.1\"\nport = 9113\npublic = true\n";
        std::fs::write(&target_file, orig_bytes).unwrap();
        let (_, orig_id) = crate::persistence::read_regular_file_bounded(
            &target_file,
            "cryohub.toml",
            crate::persistence::MAX_CONFIG_FILE_BYTES,
        )
        .unwrap()
        .unwrap();
        let edited_path = std::sync::Arc::new(std::sync::Mutex::new(None::<PathBuf>));
        let edited_cb = edited_path.clone();
        crate::persistence::set_test_after_staging_verify_hook(Some(Box::new(move |tmp_p| {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().write(true).open(tmp_p).unwrap();
            f.write_all(edited_bytes).unwrap();
            f.flush().unwrap();
            *edited_cb.lock().unwrap() = Some(tmp_p.to_path_buf());
        })));
        let err_inplace = crate::persistence::write_file_checked_no_follow(
            &target_file,
            "cryohub.toml",
            next_bytes,
            crate::persistence::MAX_CONFIG_FILE_BYTES,
            None,
            crate::persistence::ExpectedFileState::MustMatch {
                id: orig_id,
                bytes: orig_bytes,
            },
        )
        .unwrap_err();
        crate::persistence::set_test_after_staging_verify_hook(None);
        let pm = crate::persistence::partial_publish_mismatch(&err_inplace)
            .expect("R61-P2-2: same-length in-place edit on displaced tmp_path must surface PartialPublishMismatchError");
        let kept = edited_path.lock().unwrap().clone().unwrap();
        assert_eq!(pm.displaced_path.as_deref(), Some(kept.as_path()));
        assert_eq!(
            std::fs::read(&kept).unwrap(),
            edited_bytes,
            "R61-P2-2: same-length in-place edit (`port = 8114`) on displaced file MUST survive untouched!"
        );
    }

    // 2h-c. Round 61 P2-2: Isolation fallback (`aside_path`) MUST ALSO revalidate
    //       exact displaced contents & identity before removing `aside_path`!
    {
        let p22_iso_dir = tmp.path().join("r61-p2-2-inplace-isolation");
        std::fs::create_dir_all(&p22_iso_dir).unwrap();
        let target_file = p22_iso_dir.join("cryohub.toml");
        let orig_bytes = b"host = \"127.0.0.1\"\nport = 8113\npublic = true\n";
        let edited_bytes = b"host = \"127.0.0.1\"\nport = 8114\npublic = true\n";
        let next_bytes = b"host = \"127.0.0.1\"\nport = 9114\npublic = true\n";
        std::fs::write(&target_file, orig_bytes).unwrap();
        let (_, orig_id) = crate::persistence::read_regular_file_bounded(
            &target_file,
            "cryohub.toml",
            crate::persistence::MAX_CONFIG_FILE_BYTES,
        )
        .unwrap()
        .unwrap();
        crate::persistence::set_test_force_exchange_fallback(true);
        let edited_aside = std::sync::Arc::new(std::sync::Mutex::new(None::<PathBuf>));
        let edited_cb = edited_aside.clone();
        crate::persistence::set_test_after_staging_verify_hook(Some(Box::new(move |aside_p| {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .open(aside_p)
                .unwrap();
            f.write_all(edited_bytes).unwrap();
            f.flush().unwrap();
            *edited_cb.lock().unwrap() = Some(aside_p.to_path_buf());
        })));
        let err_iso = crate::persistence::write_file_checked_no_follow(
            &target_file,
            "cryohub.toml",
            next_bytes,
            crate::persistence::MAX_CONFIG_FILE_BYTES,
            None,
            crate::persistence::ExpectedFileState::MustMatch {
                id: orig_id,
                bytes: orig_bytes,
            },
        )
        .unwrap_err();
        crate::persistence::set_test_force_exchange_fallback(false);
        crate::persistence::set_test_after_staging_verify_hook(None);
        let pm = crate::persistence::partial_publish_mismatch(&err_iso)
            .expect("R61-P2-2 (isolation): same-length edit on aside_path must surface PartialPublishMismatchError");
        let kept = edited_aside.lock().unwrap().clone().unwrap();
        assert_eq!(pm.displaced_path.as_deref(), Some(kept.as_path()));
        assert_eq!(
            std::fs::read(&kept).unwrap(),
            edited_bytes,
            "R61-P2-2 (isolation): same-length edit on aside_path MUST be preserved untouched!"
        );
    }

    // 2h-d. Round 61 P3-2: Swap-back cleanup identity mismatch MUST surface
    //       `PartialPublishMismatchError` with `displaced_path` rather than
    //       hiding the preserved file behind an ordinary `FileIdentityMismatchError`!
    {
        let p32_dir = tmp.path().join("r61-p3-2-swapback-cleanup");
        std::fs::create_dir_all(&p32_dir).unwrap();
        let target_file = p32_dir.join("cryohub.toml");
        let orig_bytes = b"host = \"127.0.0.1\"\nport = 8115\npublic = true\n";
        let external_bytes = b"host = \"127.0.0.1\"\nport = 8116\npublic = true\n";
        let next_bytes = b"host = \"127.0.0.1\"\nport = 9115\npublic = true\n";
        std::fs::write(&target_file, orig_bytes).unwrap();
        let (_, orig_id) = crate::persistence::read_regular_file_bounded(
            &target_file,
            "cryohub.toml",
            crate::persistence::MAX_CONFIG_FILE_BYTES,
        )
        .unwrap()
        .unwrap();
        let target_mut = target_file.clone();
        crate::persistence::set_test_pre_mutate_hook(Some(Box::new(move |_| {
            std::fs::write(&target_mut, external_bytes).unwrap();
        })));
        let p32_dir_hook = p32_dir.clone();
        let swapped_p = std::sync::Arc::new(std::sync::Mutex::new(None::<PathBuf>));
        let swapped_cb = swapped_p.clone();
        crate::persistence::set_test_after_staging_verify_hook(Some(Box::new(move |tmp_p| {
            let attacker = p32_dir_hook.join("swapback-replacement");
            std::fs::write(&attacker, b"swapback-replacement-must-survive").unwrap();
            std::fs::rename(&attacker, tmp_p).unwrap();
            *swapped_cb.lock().unwrap() = Some(tmp_p.to_path_buf());
        })));
        let err_sb = crate::persistence::write_file_checked_no_follow(
            &target_file,
            "cryohub.toml",
            next_bytes,
            crate::persistence::MAX_CONFIG_FILE_BYTES,
            None,
            crate::persistence::ExpectedFileState::MustMatch {
                id: orig_id,
                bytes: orig_bytes,
            },
        )
        .unwrap_err();
        crate::persistence::set_test_pre_mutate_hook(None);
        crate::persistence::set_test_after_staging_verify_hook(None);
        let pm = crate::persistence::partial_publish_mismatch(&err_sb)
            .expect("R61-P3-2: swap-back cleanup identity mismatch must surface PartialPublishMismatchError");
        let kept = swapped_p.lock().unwrap().clone().unwrap();
        assert_eq!(pm.displaced_path.as_deref(), Some(kept.as_path()));
        assert_eq!(
            std::fs::read(&kept).unwrap(),
            b"swapback-replacement-must-survive",
            "R61-P3-2: swapped-back replacement file must be preserved untouched"
        );
        assert_eq!(
            std::fs::read(&target_file).unwrap(),
            external_bytes,
            "R61-P3-2: concurrent external edit at target must remain restored"
        );
    }
}

#[cfg(unix)]
#[test]
fn round57_batch4_pinned_dirs_cancel_tailscale_and_loopback_host() {
    let tmp = tempfile::tempdir().unwrap();

    // 1. R57-P2-3 (a): `effective_config_locked_for_start` MUST verify the
    //    pinned directory identity and refuse to write `cryohub.toml` into a
    //    retargeted directory B whose lock was never acquired!
    {
        let cfg_home = tmp.path().join("r57-p2-3-start-cfg");
        let state_home = tmp.path().join("r57-p2-3-start-state");
        let dir_a = tmp.path().join("r57-p2-3-start-a");
        let dir_b = tmp.path().join("r57-p2-3-start-b");
        std::fs::create_dir_all(&cfg_home).unwrap();
        std::fs::create_dir_all(&state_home).unwrap();
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        let cryo_link = cfg_home.join("cryo");
        std::os::unix::fs::symlink(&dir_a, &cryo_link).unwrap();

        let _env = crate::test_support::EnvVarGuard::set_paths(&[
            ("XDG_CONFIG_HOME", &cfg_home),
            ("XDG_STATE_HOME", &state_home),
        ]);
        let lock = crate::hub::config::acquire_hub_lock().unwrap();
        let next_link = cfg_home.join(".cryo-retarget");
        std::os::unix::fs::symlink(&dir_b, &next_link).unwrap();
        std::fs::rename(&next_link, &cryo_link).unwrap();

        let err = crate::hub::config::effective_config_locked_for_start(
            &lock,
            None,
            Some(9876),
            Some(true),
            None,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("changed identity"),
            "R57-P2-3 (start): expected pinned dir identity error, got: {err:#}"
        );
        assert!(
            !dir_b.join("cryohub.toml").exists() && !dir_a.join("cryohub.toml").exists(),
            "R57-P2-3 (start): must NOT write cryohub.toml into retargeted dir B or dir A after retarget"
        );
    }

    // 2. R57-P2-3 (b): `run_setup` with real `HubTransactionLock` retargeted
    //    DURING `snapshot_service` MUST fail closed BEFORE writing
    //    `cryohub.toml`, `cryohub-voice.toml`, or `cryohub-tokens.json` into dir B!
    {
        let cfg_home = tmp.path().join("r57-p2-3-setup-cfg");
        let state_home = tmp.path().join("r57-p2-3-setup-state");
        let dir_a = tmp.path().join("r57-p2-3-setup-a");
        let dir_b = tmp.path().join("r57-p2-3-setup-b");
        std::fs::create_dir_all(&cfg_home).unwrap();
        std::fs::create_dir_all(&state_home).unwrap();
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        let cryo_link = cfg_home.join("cryo");
        std::os::unix::fs::symlink(&dir_a, &cryo_link).unwrap();

        let _env = crate::test_support::EnvVarGuard::set_paths(&[
            ("XDG_CONFIG_HOME", &cfg_home),
            ("XDG_STATE_HOME", &state_home),
        ]);

        struct RetargetOnSnapshotEnv {
            real: RealSetupEnv,
            fake: FakeEnv,
            link: PathBuf,
            dir_b: PathBuf,
            retargeted: std::cell::Cell<bool>,
        }
        impl SetupEnv for RetargetOnSnapshotEnv {
            fn acquire_setup_lock(&self) -> Result<Box<dyn SetupTransactionGuard>> {
                self.real.acquire_setup_lock()
            }
            fn read_config_bytes(&self) -> Result<Option<Vec<u8>>> {
                self.real.read_config_bytes()
            }
            fn read_config_state(&self) -> Result<Option<ConfigFileState>> {
                self.real.read_config_state()
            }
            fn write_config_bytes(&self, bytes: &[u8]) -> Result<()> {
                self.real.write_config_bytes(bytes)
            }
            fn write_config_bytes_checked(
                &self,
                bytes: &[u8],
                expected: Option<&ConfigFileState>,
            ) -> Result<ConfigFileState> {
                self.real.write_config_bytes_checked(bytes, expected)
            }
            fn load_config(&self) -> Result<HubConfig> {
                self.real.load_config()
            }
            fn save_config(&self, config: &HubConfig) -> Result<Vec<u8>> {
                self.real.save_config(config)
            }
            fn save_config_checked(
                &self,
                config: &HubConfig,
                expected: Option<&ConfigFileState>,
            ) -> Result<ConfigFileState> {
                self.real.save_config_checked(config, expected)
            }
            fn remove_config(&self) -> Result<()> {
                self.real.remove_config()
            }
            fn remove_config_checked(&self, expected: &ConfigFileState) -> Result<bool> {
                self.real.remove_config_checked(expected)
            }
            fn config_path(&self) -> PathBuf {
                self.real.config_path()
            }
            fn voice_config_path(&self) -> PathBuf {
                self.real.voice_config_path()
            }
            fn voice_config_exists(&self) -> bool {
                self.real.voice_config_exists()
            }
            fn read_voice_config_state(&self) -> Result<Option<ConfigFileState>> {
                self.real.read_voice_config_state()
            }
            fn load_voice_config(&self) -> Result<Option<VoiceConfig>> {
                self.real.load_voice_config()
            }
            fn create_voice_config_exclusive(
                &self,
                config: &VoiceConfig,
            ) -> Result<Option<Vec<u8>>> {
                self.real.create_voice_config_exclusive(config)
            }
            fn create_voice_config_exclusive_state(
                &self,
                config: &VoiceConfig,
            ) -> Result<Option<ConfigFileState>> {
                self.real.create_voice_config_exclusive_state(config)
            }
            fn remove_voice_config_if_unchanged(&self, expected_bytes: &[u8]) -> Result<bool> {
                self.real.remove_voice_config_if_unchanged(expected_bytes)
            }
            fn remove_voice_config_checked(&self, expected: &ConfigFileState) -> Result<bool> {
                self.real.remove_voice_config_checked(expected)
            }
            fn read_secret_line(
                &self,
                prompt: &str,
                input: &mut dyn BufRead,
                output: &mut dyn Write,
                stdin_tty: bool,
            ) -> Result<Option<String>> {
                self.fake.read_secret_line(prompt, input, output, stdin_tty)
            }
            fn ensure_chamber_root(&self, dir: &Path) -> Result<()> {
                self.real.ensure_chamber_root(dir)
            }
            fn ensure_chamber_root_tracked(
                &self,
                dir: &Path,
            ) -> Result<Option<crate::hub::config::OwnedDirGuard>> {
                self.real.ensure_chamber_root_tracked(dir)
            }
            fn ensure_owner_token(&self) -> Result<String> {
                self.real.ensure_owner_token()
            }
            fn ensure_owner_token_with_receipt(
                &self,
            ) -> Result<(String, Option<crate::hub::auth::TokenMutationReceipt>)> {
                self.real.ensure_owner_token_with_receipt()
            }
            fn validate_agent(&self, cmd: &str) -> Result<()> {
                self.fake.validate_agent(cmd)
            }
            fn normalize_agent_command(&self, raw: &str) -> Result<String> {
                self.fake.normalize_agent_command(raw)
            }
            fn snapshot_service(&self) -> Result<Option<crate::service::ServiceSnapshot>> {
                if !self.retargeted.replace(true) {
                    let tmp_l = self.link.with_file_name(".cryo-next");
                    let _ = std::fs::remove_file(&tmp_l);
                    std::os::unix::fs::symlink(&self.dir_b, &tmp_l).unwrap();
                    std::fs::rename(&tmp_l, &self.link).unwrap();
                }
                Ok(None)
            }
            fn install_or_restart_service(
                &self,
                config: &HubConfig,
                expected_snapshot: Option<&crate::service::ServiceSnapshot>,
                expected_receipt: Option<&crate::service::ServiceInstallReceipt>,
            ) -> Result<(PathBuf, crate::service::ServiceInstallReceipt)> {
                self.fake
                    .install_or_restart_service(config, expected_snapshot, expected_receipt)
            }
            fn restore_service(
                &self,
                snapshot: Option<&crate::service::ServiceSnapshot>,
                created_receipt: Option<&crate::service::ServiceInstallReceipt>,
                force_public: bool,
                expected_open_config: Option<&crate::service::OpenRestoreConfigExpectation<'_>>,
            ) -> Result<crate::service::ServiceRestoreOutcome> {
                self.fake.restore_service(
                    snapshot,
                    created_receipt,
                    force_public,
                    expected_open_config,
                )
            }
            fn install_mutation_cancel_guard(&self) -> Result<Box<dyn Any>> {
                self.fake.install_mutation_cancel_guard()
            }
            fn is_cancelled(&self) -> bool {
                self.fake.is_cancelled()
            }
            fn verify_service_active(&self) -> Result<u32> {
                self.fake.verify_service_active()
            }
            fn verify_hub_ready(
                &self,
                host: &str,
                port: u16,
                owner_token: &str,
                host_header: Option<&str>,
                expected_pid: Option<u32>,
            ) -> Result<String> {
                self.fake
                    .verify_hub_ready(host, port, owner_token, host_header, expected_pid)
            }
            fn verify_remote_origin(
                &self,
                url: &str,
                owner_token: &str,
                expected_pid: Option<u32>,
            ) -> Result<()> {
                self.fake
                    .verify_remote_origin(url, owner_token, expected_pid)
            }
            fn tailscale_identity(&self) -> Option<TailscaleIdentity> {
                self.fake.tailscale_identity()
            }
            fn tailscale_serve_state(
                &self,
                dns_name: &str,
                hub_host: &str,
                port: u16,
            ) -> TailscaleServeState {
                self.fake.tailscale_serve_state(dns_name, hub_host, port)
            }
            fn enable_tailscale_serve(&self, port: u16, interactive: bool) -> Result<()> {
                self.fake.enable_tailscale_serve(port, interactive)
            }
        }

        let env_retarget = RetargetOnSnapshotEnv {
            real: RealSetupEnv {
                service_label: "hub",
            },
            fake: FakeEnv::new(),
            link: cryo_link.clone(),
            dir_b: dir_b.clone(),
            retargeted: std::cell::Cell::new(false),
        };
        let mut inp = Cursor::new(Vec::<u8>::new());
        let mut out = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                no_tailscale: true,
                ..Default::default()
            },
            &env_retarget,
            &mut inp,
            &mut out,
            TTY,
        )
        .unwrap_err();
        assert!(
            env_retarget.retargeted.get(),
            "R57-P2-3 (setup): retarget hook in snapshot_service must have fired"
        );
        assert!(
            format!("{err:#}").contains("changed identity"),
            "R57-P2-3 (setup): expected pinned dir identity error, got: {err:#}"
        );
        for d in [&dir_a, &dir_b] {
            assert!(!d.join("cryohub.toml").exists());
            assert!(!d.join("cryohub-voice.toml").exists());
            assert!(!d.join("cryohub-tokens.json").exists());
        }
    }

    // 3. R57-P2-4: Cancellation arriving during setup's initial locked
    //    Tailscale inspection MUST abort BEFORE creating chamber directories
    //    or persisting `cryohub.toml` (never retaining `public = true`)!
    {
        struct CancelOnLockedTailscaleEnv {
            fake: FakeEnv,
            locked: std::cell::Cell<bool>,
            chamber_root_calls: std::cell::Cell<usize>,
            save_calls: std::cell::Cell<usize>,
        }
        impl SetupEnv for CancelOnLockedTailscaleEnv {
            fn acquire_setup_lock(&self) -> Result<Box<dyn SetupTransactionGuard>> {
                self.locked.set(true);
                self.fake.acquire_setup_lock()
            }
            fn read_config_bytes(&self) -> Result<Option<Vec<u8>>> {
                self.fake.read_config_bytes()
            }
            fn write_config_bytes(&self, bytes: &[u8]) -> Result<()> {
                self.fake.write_config_bytes(bytes)
            }
            fn load_config(&self) -> Result<HubConfig> {
                self.fake.load_config()
            }
            fn save_config(&self, config: &HubConfig) -> Result<Vec<u8>> {
                self.save_calls.set(self.save_calls.get() + 1);
                self.fake.save_config(config)
            }
            fn remove_config(&self) -> Result<()> {
                self.fake.remove_config()
            }
            fn config_path(&self) -> PathBuf {
                self.fake.config_path()
            }
            fn voice_config_path(&self) -> PathBuf {
                self.fake.voice_config_path()
            }
            fn voice_config_exists(&self) -> bool {
                self.fake.voice_config_exists()
            }
            fn read_voice_config_state(&self) -> Result<Option<ConfigFileState>> {
                self.fake.read_voice_config_state()
            }
            fn load_voice_config(&self) -> Result<Option<VoiceConfig>> {
                self.fake.load_voice_config()
            }
            fn create_voice_config_exclusive(
                &self,
                config: &VoiceConfig,
            ) -> Result<Option<Vec<u8>>> {
                self.fake.create_voice_config_exclusive(config)
            }
            fn remove_voice_config_if_unchanged(&self, expected_bytes: &[u8]) -> Result<bool> {
                self.fake.remove_voice_config_if_unchanged(expected_bytes)
            }
            fn read_secret_line(
                &self,
                prompt: &str,
                input: &mut dyn BufRead,
                output: &mut dyn Write,
                stdin_tty: bool,
            ) -> Result<Option<String>> {
                self.fake.read_secret_line(prompt, input, output, stdin_tty)
            }
            fn ensure_chamber_root(&self, dir: &Path) -> Result<()> {
                self.chamber_root_calls
                    .set(self.chamber_root_calls.get() + 1);
                self.fake.ensure_chamber_root(dir)
            }
            fn ensure_owner_token(&self) -> Result<String> {
                self.fake.ensure_owner_token()
            }
            fn validate_agent(&self, cmd: &str) -> Result<()> {
                self.fake.validate_agent(cmd)
            }
            fn normalize_agent_command(&self, raw: &str) -> Result<String> {
                self.fake.normalize_agent_command(raw)
            }
            fn snapshot_service(&self) -> Result<Option<crate::service::ServiceSnapshot>> {
                self.fake.snapshot_service()
            }
            fn install_or_restart_service(
                &self,
                config: &HubConfig,
                expected_snapshot: Option<&crate::service::ServiceSnapshot>,
                expected_receipt: Option<&crate::service::ServiceInstallReceipt>,
            ) -> Result<(PathBuf, crate::service::ServiceInstallReceipt)> {
                self.fake
                    .install_or_restart_service(config, expected_snapshot, expected_receipt)
            }
            fn restore_service(
                &self,
                snapshot: Option<&crate::service::ServiceSnapshot>,
                created_receipt: Option<&crate::service::ServiceInstallReceipt>,
                force_public: bool,
                expected_open_config: Option<&crate::service::OpenRestoreConfigExpectation<'_>>,
            ) -> Result<crate::service::ServiceRestoreOutcome> {
                self.fake.restore_service(
                    snapshot,
                    created_receipt,
                    force_public,
                    expected_open_config,
                )
            }
            fn install_mutation_cancel_guard(&self) -> Result<Box<dyn Any>> {
                self.fake.install_mutation_cancel_guard()
            }
            fn is_cancelled(&self) -> bool {
                self.fake.is_cancelled()
            }
            fn verify_service_active(&self) -> Result<u32> {
                self.fake.verify_service_active()
            }
            fn verify_hub_ready(
                &self,
                host: &str,
                port: u16,
                owner_token: &str,
                host_header: Option<&str>,
                expected_pid: Option<u32>,
            ) -> Result<String> {
                self.fake
                    .verify_hub_ready(host, port, owner_token, host_header, expected_pid)
            }
            fn verify_remote_origin(
                &self,
                url: &str,
                owner_token: &str,
                expected_pid: Option<u32>,
            ) -> Result<()> {
                self.fake
                    .verify_remote_origin(url, owner_token, expected_pid)
            }
            fn tailscale_identity(&self) -> Option<TailscaleIdentity> {
                self.fake.tailscale_identity()
            }
            fn tailscale_identity_checked(&self) -> TailscaleIdentityLookup {
                if self.locked.get() {
                    *self.fake.cancelled.borrow_mut() = true;
                    return TailscaleIdentityLookup::Uncertain("interrupted by SIGINT".into());
                }
                self.fake.tailscale_identity_checked()
            }
            fn tailscale_serve_state(
                &self,
                dns_name: &str,
                hub_host: &str,
                port: u16,
            ) -> TailscaleServeState {
                self.fake.tailscale_serve_state(dns_name, hub_host, port)
            }
            fn enable_tailscale_serve(&self, port: u16, interactive: bool) -> Result<()> {
                self.fake.enable_tailscale_serve(port, interactive)
            }
        }

        let mut base_fake = FakeEnv::new();
        base_fake.config_existed_before = false;
        base_fake.config.borrow_mut().public = false;
        let cancel_env = CancelOnLockedTailscaleEnv {
            fake: base_fake,
            locked: std::cell::Cell::new(false),
            chamber_root_calls: std::cell::Cell::new(0),
            save_calls: std::cell::Cell::new(0),
        };
        let mut inp = Cursor::new(Vec::<u8>::new());
        let mut out = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                ..Default::default()
            },
            &cancel_env,
            &mut inp,
            &mut out,
            TTY,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("interrupted by signal"),
            "R57-P2-4: expected cancellation error, got: {err:#}"
        );
        assert_eq!(
            cancel_env.chamber_root_calls.get(),
            0,
            "R57-P2-4: cancelled Tailscale inspection must NOT create chamber directories"
        );
        assert_eq!(
            cancel_env.save_calls.get(),
            0,
            "R57-P2-4: cancelled Tailscale inspection must NOT persist cryohub.toml!"
        );
        assert!(
            cancel_env.fake.config_raw_bytes.borrow().is_none(),
            "R57-P2-4: absent cryohub.toml must remain absent on read-only inspection cancel"
        );
    }

    // 4. R57-P3-6: `127.0.0.2` is NOT implicitly allowed by the HTTP host guard,
    //    so `add_public_host` MUST include it while continuing to exclude the
    //    three implicitly allowed hosts (`127.0.0.1`, `localhost`, `::1`).
    {
        let mut hosts = Vec::new();
        assert!(!add_public_host(&mut hosts, "127.0.0.1"));
        assert!(!add_public_host(&mut hosts, "localhost"));
        assert!(!add_public_host(&mut hosts, "::1"));
        assert!(
            add_public_host(&mut hosts, "127.0.0.2"),
            "R57-P3-6: non-default 127/8 alias 127.0.0.2 must be added to public_hosts"
        );
        assert_eq!(hosts, vec!["127.0.0.2"]);
    }

    // 5. R57-P3-7: When HTTPS verification FAILS AND the Tailscale Serve route
    //    disappeared during the HTTPS probe, setup MUST revalidate and fail
    //    rather than returning `Ok(SetupOutcome { tailscale_enabled: true })`!
    {
        struct RouteDropsOnFailedHttpsEnv {
            fake: FakeEnv,
        }
        impl SetupEnv for RouteDropsOnFailedHttpsEnv {
            fn acquire_setup_lock(&self) -> Result<Box<dyn SetupTransactionGuard>> {
                self.fake.acquire_setup_lock()
            }
            fn read_config_bytes(&self) -> Result<Option<Vec<u8>>> {
                self.fake.read_config_bytes()
            }
            fn write_config_bytes(&self, bytes: &[u8]) -> Result<()> {
                self.fake.write_config_bytes(bytes)
            }
            fn load_config(&self) -> Result<HubConfig> {
                self.fake.load_config()
            }
            fn save_config(&self, config: &HubConfig) -> Result<Vec<u8>> {
                self.fake.save_config(config)
            }
            fn remove_config(&self) -> Result<()> {
                self.fake.remove_config()
            }
            fn config_path(&self) -> PathBuf {
                self.fake.config_path()
            }
            fn voice_config_path(&self) -> PathBuf {
                self.fake.voice_config_path()
            }
            fn voice_config_exists(&self) -> bool {
                self.fake.voice_config_exists()
            }
            fn read_voice_config_state(&self) -> Result<Option<ConfigFileState>> {
                self.fake.read_voice_config_state()
            }
            fn load_voice_config(&self) -> Result<Option<VoiceConfig>> {
                self.fake.load_voice_config()
            }
            fn create_voice_config_exclusive(
                &self,
                config: &VoiceConfig,
            ) -> Result<Option<Vec<u8>>> {
                self.fake.create_voice_config_exclusive(config)
            }
            fn remove_voice_config_if_unchanged(&self, expected_bytes: &[u8]) -> Result<bool> {
                self.fake.remove_voice_config_if_unchanged(expected_bytes)
            }
            fn read_secret_line(
                &self,
                prompt: &str,
                input: &mut dyn BufRead,
                output: &mut dyn Write,
                stdin_tty: bool,
            ) -> Result<Option<String>> {
                self.fake.read_secret_line(prompt, input, output, stdin_tty)
            }
            fn ensure_chamber_root(&self, dir: &Path) -> Result<()> {
                self.fake.ensure_chamber_root(dir)
            }
            fn ensure_owner_token(&self) -> Result<String> {
                self.fake.ensure_owner_token()
            }
            fn validate_agent(&self, cmd: &str) -> Result<()> {
                self.fake.validate_agent(cmd)
            }
            fn normalize_agent_command(&self, raw: &str) -> Result<String> {
                self.fake.normalize_agent_command(raw)
            }
            fn snapshot_service(&self) -> Result<Option<crate::service::ServiceSnapshot>> {
                self.fake.snapshot_service()
            }
            fn install_or_restart_service(
                &self,
                config: &HubConfig,
                expected_snapshot: Option<&crate::service::ServiceSnapshot>,
                expected_receipt: Option<&crate::service::ServiceInstallReceipt>,
            ) -> Result<(PathBuf, crate::service::ServiceInstallReceipt)> {
                self.fake
                    .install_or_restart_service(config, expected_snapshot, expected_receipt)
            }
            fn restore_service(
                &self,
                snapshot: Option<&crate::service::ServiceSnapshot>,
                created_receipt: Option<&crate::service::ServiceInstallReceipt>,
                force_public: bool,
                expected_open_config: Option<&crate::service::OpenRestoreConfigExpectation<'_>>,
            ) -> Result<crate::service::ServiceRestoreOutcome> {
                self.fake.restore_service(
                    snapshot,
                    created_receipt,
                    force_public,
                    expected_open_config,
                )
            }
            fn install_mutation_cancel_guard(&self) -> Result<Box<dyn Any>> {
                self.fake.install_mutation_cancel_guard()
            }
            fn is_cancelled(&self) -> bool {
                self.fake.is_cancelled()
            }
            fn verify_service_active(&self) -> Result<u32> {
                self.fake.verify_service_active()
            }
            fn verify_hub_ready(
                &self,
                host: &str,
                port: u16,
                owner_token: &str,
                host_header: Option<&str>,
                expected_pid: Option<u32>,
            ) -> Result<String> {
                self.fake
                    .verify_hub_ready(host, port, owner_token, host_header, expected_pid)
            }
            fn verify_remote_origin(
                &self,
                _url: &str,
                _owner_token: &str,
                _expected_pid: Option<u32>,
            ) -> Result<()> {
                // Route disappears during the failing HTTPS verification probe!
                *self.fake.tailscale_state.borrow_mut() = TailscaleServeState::Available;
                anyhow::bail!("simulated TLS verification error")
            }
            fn tailscale_identity(&self) -> Option<TailscaleIdentity> {
                self.fake.tailscale_identity()
            }
            fn tailscale_serve_state(
                &self,
                dns_name: &str,
                hub_host: &str,
                port: u16,
            ) -> TailscaleServeState {
                self.fake.tailscale_serve_state(dns_name, hub_host, port)
            }
            fn enable_tailscale_serve(&self, port: u16, interactive: bool) -> Result<()> {
                self.fake.enable_tailscale_serve(port, interactive)
            }
        }

        let mut base = FakeEnv::new();
        base.tailscale_id = Some(ts_id("node-1", "mybox.tailnet.ts.net"));
        *base.tailscale_state.borrow_mut() = TailscaleServeState::AlreadyServing {
            url: "https://mybox.tailnet.ts.net".into(),
            host: "mybox.tailnet.ts.net".into(),
        };
        let drop_env = RouteDropsOnFailedHttpsEnv { fake: base };
        let mut inp = Cursor::new(Vec::<u8>::new());
        let mut out = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                tailscale: true,
                ..Default::default()
            },
            &drop_env,
            &mut inp,
            &mut out,
            TTY,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("no longer") || format!("{err:#}").contains("Tailscale"),
            "R57-P3-7: disappeared Tailscale route during failed HTTPS probe must fail setup instead of returning tailscale_enabled=true, got: {err:#}"
        );
    }

    // 6. R58-P3-2: `is_dir_fd_empty` resets `errno` before `readdir` even if
    //    a prior failing syscall left a non-zero `errno`, accurately detecting
    //    both empty and non-empty directories.
    {
        let empty_dir = tmp.path().join("r58-p3-2-empty");
        let full_dir = tmp.path().join("r58-p3-2-full");
        std::fs::create_dir_all(&empty_dir).unwrap();
        std::fs::create_dir_all(&full_dir).unwrap();
        std::fs::write(full_dir.join("child.txt"), b"x").unwrap();

        let empty_fd = std::fs::File::open(&empty_dir).unwrap();
        // Deliberately pollute errno with ENOENT right before calling is_dir_fd_empty!
        let _ = std::fs::metadata(tmp.path().join("definitely-missing-errno-seed"));
        assert!(
            crate::persistence::is_dir_fd_empty(&empty_fd).unwrap(),
            "R58-P3-2: is_dir_fd_empty must clear stale errno before readdir and report empty dir as Ok(true)"
        );

        let full_fd = std::fs::File::open(&full_dir).unwrap();
        assert!(
            !crate::persistence::is_dir_fd_empty(&full_fd).unwrap(),
            "R58-P3-2: populated directory must report Ok(false)"
        );
    }

    // 7. R58-P2-5 & R58-P3-3:
    //    (a) A late pinned-directory retarget occurring during `verify_hub_ready`
    //        MUST fail at the post-readiness / common rollback-protected barrier
    //        and roll back without announcing success.
    //    (b) Cancellation arriving during the later `AlreadyServing` Tailscale
    //        inspection MUST abort BEFORE `merge_and_save_public_host` writes
    //        `cryohub.toml`!
    {
        struct RetargetGuard {
            retargeted: std::sync::Arc<std::sync::atomic::AtomicBool>,
        }
        impl SetupTransactionGuard for RetargetGuard {
            fn verify_dirs_unchanged(&self) -> Result<()> {
                if self.retargeted.load(std::sync::atomic::Ordering::SeqCst) {
                    anyhow::bail!("simulated pinned config dir retarget during late inspection");
                }
                Ok(())
            }
        }

        struct LateRetargetEnv {
            fake: FakeEnv,
            retargeted: std::sync::Arc<std::sync::atomic::AtomicBool>,
            tailscale_calls: std::cell::Cell<usize>,
        }
        impl SetupEnv for LateRetargetEnv {
            fn acquire_setup_lock(&self) -> Result<Box<dyn SetupTransactionGuard>> {
                Ok(Box::new(RetargetGuard {
                    retargeted: self.retargeted.clone(),
                }))
            }
            fn read_config_bytes(&self) -> Result<Option<Vec<u8>>> {
                self.fake.read_config_bytes()
            }
            fn write_config_bytes(&self, bytes: &[u8]) -> Result<()> {
                self.fake.write_config_bytes(bytes)
            }
            fn load_config(&self) -> Result<HubConfig> {
                self.fake.load_config()
            }
            fn save_config(&self, config: &HubConfig) -> Result<Vec<u8>> {
                self.fake.save_config(config)
            }
            fn remove_config(&self) -> Result<()> {
                self.fake.remove_config()
            }
            fn config_path(&self) -> PathBuf {
                self.fake.config_path()
            }
            fn voice_config_path(&self) -> PathBuf {
                self.fake.voice_config_path()
            }
            fn voice_config_exists(&self) -> bool {
                self.fake.voice_config_exists()
            }
            fn read_voice_config_state(&self) -> Result<Option<ConfigFileState>> {
                self.fake.read_voice_config_state()
            }
            fn load_voice_config(&self) -> Result<Option<VoiceConfig>> {
                self.fake.load_voice_config()
            }
            fn create_voice_config_exclusive(
                &self,
                config: &VoiceConfig,
            ) -> Result<Option<Vec<u8>>> {
                self.fake.create_voice_config_exclusive(config)
            }
            fn remove_voice_config_if_unchanged(&self, expected_bytes: &[u8]) -> Result<bool> {
                self.fake.remove_voice_config_if_unchanged(expected_bytes)
            }
            fn read_secret_line(
                &self,
                prompt: &str,
                input: &mut dyn BufRead,
                output: &mut dyn Write,
                stdin_tty: bool,
            ) -> Result<Option<String>> {
                self.fake.read_secret_line(prompt, input, output, stdin_tty)
            }
            fn ensure_chamber_root(&self, dir: &Path) -> Result<()> {
                self.fake.ensure_chamber_root(dir)
            }
            fn ensure_owner_token(&self) -> Result<String> {
                self.fake.ensure_owner_token()
            }
            fn validate_agent(&self, cmd: &str) -> Result<()> {
                self.fake.validate_agent(cmd)
            }
            fn normalize_agent_command(&self, raw: &str) -> Result<String> {
                self.fake.normalize_agent_command(raw)
            }
            fn snapshot_service(&self) -> Result<Option<crate::service::ServiceSnapshot>> {
                self.fake.snapshot_service()
            }
            fn install_or_restart_service(
                &self,
                config: &HubConfig,
                expected_snapshot: Option<&crate::service::ServiceSnapshot>,
                expected_receipt: Option<&crate::service::ServiceInstallReceipt>,
            ) -> Result<(PathBuf, crate::service::ServiceInstallReceipt)> {
                self.fake
                    .install_or_restart_service(config, expected_snapshot, expected_receipt)
            }
            fn restore_service(
                &self,
                snapshot: Option<&crate::service::ServiceSnapshot>,
                created_receipt: Option<&crate::service::ServiceInstallReceipt>,
                force_public: bool,
                expected_open_config: Option<&crate::service::OpenRestoreConfigExpectation<'_>>,
            ) -> Result<crate::service::ServiceRestoreOutcome> {
                self.fake.restore_service(
                    snapshot,
                    created_receipt,
                    force_public,
                    expected_open_config,
                )
            }
            fn install_mutation_cancel_guard(&self) -> Result<Box<dyn Any>> {
                self.fake.install_mutation_cancel_guard()
            }
            fn is_cancelled(&self) -> bool {
                self.fake.is_cancelled()
            }
            fn verify_service_active(&self) -> Result<u32> {
                self.fake.verify_service_active()
            }
            fn verify_hub_ready(
                &self,
                host: &str,
                port: u16,
                owner_token: &str,
                host_header: Option<&str>,
                expected_pid: Option<u32>,
            ) -> Result<String> {
                // Retarget the pinned directory DURING post-install readiness!
                self.retargeted
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                self.fake
                    .verify_hub_ready(host, port, owner_token, host_header, expected_pid)
            }
            fn verify_remote_origin(
                &self,
                url: &str,
                owner_token: &str,
                expected_pid: Option<u32>,
            ) -> Result<()> {
                self.fake
                    .verify_remote_origin(url, owner_token, expected_pid)
            }
            fn tailscale_identity(&self) -> Option<TailscaleIdentity> {
                self.fake.tailscale_identity()
            }
            fn tailscale_serve_state(
                &self,
                dns_name: &str,
                hub_host: &str,
                port: u16,
            ) -> TailscaleServeState {
                self.tailscale_calls.set(self.tailscale_calls.get() + 1);
                self.fake.tailscale_serve_state(dns_name, hub_host, port)
            }
            fn enable_tailscale_serve(&self, port: u16, interactive: bool) -> Result<()> {
                self.fake.enable_tailscale_serve(port, interactive)
            }
        }

        let mut late_base = FakeEnv::new();
        late_base.config_existed_before = false;
        let late_env = LateRetargetEnv {
            fake: late_base,
            retargeted: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            tailscale_calls: std::cell::Cell::new(0),
        };
        let mut inp = Cursor::new(Vec::<u8>::new());
        let mut out = Vec::new();
        let err_late = run_setup(
            &SetupOptions {
                yes: true,
                no_tailscale: true,
                ..Default::default()
            },
            &late_env,
            &mut inp,
            &mut out,
            TTY,
        )
        .unwrap_err();
        assert!(
            format!("{err_late:#}").contains("retarget"),
            "R58-P2-5: late pinned dir retarget during readiness must fail setup and trigger rollback: {err_late:#}"
        );
        assert!(
            late_env.fake.config_raw_bytes.borrow().is_none(),
            "R58-P2-5: late retarget must roll back cryohub.toml cleanly"
        );
        assert!(
            !late_env.fake.restore_calls.borrow().is_empty(),
            "R58-P2-5: late retarget must roll back installed service"
        );

        // (b) R58-P3-3: Cancellation arriving during the later `AlreadyServing`
        //     Tailscale inspection MUST abort BEFORE `merge_and_save_public_host`
        //     writes the Tailscale host into `cryohub.toml`!
        struct CancelOnSecondInspectEnv {
            fake: FakeEnv,
            insp_count: std::cell::Cell<usize>,
            save_calls: std::cell::Cell<usize>,
        }
        impl SetupEnv for CancelOnSecondInspectEnv {
            fn acquire_setup_lock(&self) -> Result<Box<dyn SetupTransactionGuard>> {
                self.fake.acquire_setup_lock()
            }
            fn read_config_bytes(&self) -> Result<Option<Vec<u8>>> {
                self.fake.read_config_bytes()
            }
            fn write_config_bytes(&self, bytes: &[u8]) -> Result<()> {
                self.fake.write_config_bytes(bytes)
            }
            fn load_config(&self) -> Result<HubConfig> {
                self.fake.load_config()
            }
            fn save_config(&self, config: &HubConfig) -> Result<Vec<u8>> {
                self.save_calls.set(self.save_calls.get() + 1);
                self.fake.save_config(config)
            }
            fn save_config_checked(
                &self,
                cfg: &HubConfig,
                expected: Option<&ConfigFileState>,
            ) -> Result<ConfigFileState> {
                self.save_calls.set(self.save_calls.get() + 1);
                self.fake.save_config_checked(cfg, expected)
            }
            fn remove_config(&self) -> Result<()> {
                self.fake.remove_config()
            }
            fn config_path(&self) -> PathBuf {
                self.fake.config_path()
            }
            fn voice_config_path(&self) -> PathBuf {
                self.fake.voice_config_path()
            }
            fn voice_config_exists(&self) -> bool {
                self.fake.voice_config_exists()
            }
            fn read_voice_config_state(&self) -> Result<Option<ConfigFileState>> {
                self.fake.read_voice_config_state()
            }
            fn load_voice_config(&self) -> Result<Option<VoiceConfig>> {
                self.fake.load_voice_config()
            }
            fn create_voice_config_exclusive(
                &self,
                config: &VoiceConfig,
            ) -> Result<Option<Vec<u8>>> {
                self.fake.create_voice_config_exclusive(config)
            }
            fn remove_voice_config_if_unchanged(&self, expected_bytes: &[u8]) -> Result<bool> {
                self.fake.remove_voice_config_if_unchanged(expected_bytes)
            }
            fn read_secret_line(
                &self,
                prompt: &str,
                input: &mut dyn BufRead,
                output: &mut dyn Write,
                stdin_tty: bool,
            ) -> Result<Option<String>> {
                self.fake.read_secret_line(prompt, input, output, stdin_tty)
            }
            fn ensure_chamber_root(&self, dir: &Path) -> Result<()> {
                self.fake.ensure_chamber_root(dir)
            }
            fn ensure_owner_token(&self) -> Result<String> {
                self.fake.ensure_owner_token()
            }
            fn validate_agent(&self, cmd: &str) -> Result<()> {
                self.fake.validate_agent(cmd)
            }
            fn normalize_agent_command(&self, raw: &str) -> Result<String> {
                self.fake.normalize_agent_command(raw)
            }
            fn snapshot_service(&self) -> Result<Option<crate::service::ServiceSnapshot>> {
                self.fake.snapshot_service()
            }
            fn install_or_restart_service(
                &self,
                config: &HubConfig,
                expected_snapshot: Option<&crate::service::ServiceSnapshot>,
                expected_receipt: Option<&crate::service::ServiceInstallReceipt>,
            ) -> Result<(PathBuf, crate::service::ServiceInstallReceipt)> {
                self.fake
                    .install_or_restart_service(config, expected_snapshot, expected_receipt)
            }
            fn restore_service(
                &self,
                snapshot: Option<&crate::service::ServiceSnapshot>,
                created_receipt: Option<&crate::service::ServiceInstallReceipt>,
                force_public: bool,
                expected_open_config: Option<&crate::service::OpenRestoreConfigExpectation<'_>>,
            ) -> Result<crate::service::ServiceRestoreOutcome> {
                self.fake.restore_service(
                    snapshot,
                    created_receipt,
                    force_public,
                    expected_open_config,
                )
            }
            fn install_mutation_cancel_guard(&self) -> Result<Box<dyn Any>> {
                self.fake.install_mutation_cancel_guard()
            }
            fn is_cancelled(&self) -> bool {
                self.fake.is_cancelled()
            }
            fn verify_service_active(&self) -> Result<u32> {
                self.fake.verify_service_active()
            }
            fn verify_hub_ready(
                &self,
                host: &str,
                port: u16,
                owner_token: &str,
                host_header: Option<&str>,
                expected_pid: Option<u32>,
            ) -> Result<String> {
                self.fake
                    .verify_hub_ready(host, port, owner_token, host_header, expected_pid)
            }
            fn verify_remote_origin(
                &self,
                url: &str,
                owner_token: &str,
                expected_pid: Option<u32>,
            ) -> Result<()> {
                self.fake
                    .verify_remote_origin(url, owner_token, expected_pid)
            }
            fn tailscale_identity(&self) -> Option<TailscaleIdentity> {
                self.fake.tailscale_identity()
            }
            fn tailscale_serve_state(
                &self,
                dns_name: &str,
                hub_host: &str,
                port: u16,
            ) -> TailscaleServeState {
                let n = self.insp_count.get() + 1;
                self.insp_count.set(n);
                if n >= 3 {
                    // Cancel during the post-readiness AlreadyServing inspection!
                    *self.fake.cancelled.borrow_mut() = true;
                }
                self.fake.tailscale_serve_state(dns_name, hub_host, port)
            }
            fn enable_tailscale_serve(&self, port: u16, interactive: bool) -> Result<()> {
                self.fake.enable_tailscale_serve(port, interactive)
            }
        }

        let mut ts_base = FakeEnv::new();
        ts_base.tailscale_id = Some(ts_id("node-2", "latebox.tailnet.ts.net"));
        *ts_base.tailscale_state.borrow_mut() = TailscaleServeState::AlreadyServing {
            url: "https://latebox.tailnet.ts.net".into(),
            host: "latebox.tailnet.ts.net".into(),
        };
        let cancel_as_env = CancelOnSecondInspectEnv {
            fake: ts_base,
            insp_count: std::cell::Cell::new(0),
            save_calls: std::cell::Cell::new(0),
        };
        let mut inp2 = Cursor::new(Vec::<u8>::new());
        let mut out2 = Vec::new();
        let err_as = run_setup(
            &SetupOptions {
                yes: true,
                tailscale: true,
                ..Default::default()
            },
            &cancel_as_env,
            &mut inp2,
            &mut out2,
            TTY,
        )
        .unwrap_err();
        assert!(
            format!("{err_as:#}").contains("interrupted by signal"),
            "R58-P3-3: cancellation during later AlreadyServing inspection must abort cleanly: {err_as:#}"
        );
        assert_eq!(
            cancel_as_env.save_calls.get(),
            1,
            "R58-P3-3: cancellation after AlreadyServing inspection must NOT perform a second config save in merge_and_save_public_host"
        );
    }
}

/// Round 60 P3-4: Initial pre-lock Tailscale inspections (both explicit
/// `--tailscale` preflight and interactive detection) MUST install the
/// cancellation guard while running `tailscale` helpers and drop it before
/// interactive prompts.
#[test]
fn round60_p3_4_initial_tailscale_inspections_scope_cancel_guard() {
    use std::any::Any;
    use std::cell::Cell;
    use std::rc::Rc;

    struct ActiveGuard(Rc<Cell<usize>>);
    impl Drop for ActiveGuard {
        fn drop(&mut self) {
            self.0.set(self.0.get() - 1);
        }
    }

    struct GuardTrackingEnv {
        fake: FakeEnv,
        active_guards: Rc<Cell<usize>>,
        saw_guard_on_ts_id: Cell<bool>,
        saw_guard_on_ts_serve: Cell<bool>,
        cancel_on_ts_id: bool,
    }

    impl SetupEnv for GuardTrackingEnv {
        fn acquire_setup_lock(&self) -> Result<Box<dyn SetupTransactionGuard>> {
            self.fake.acquire_setup_lock()
        }
        fn read_config_bytes(&self) -> Result<Option<Vec<u8>>> {
            self.fake.read_config_bytes()
        }
        fn write_config_bytes(&self, bytes: &[u8]) -> Result<()> {
            self.fake.write_config_bytes(bytes)
        }
        fn load_config(&self) -> Result<HubConfig> {
            self.fake.load_config()
        }
        fn save_config(&self, config: &HubConfig) -> Result<Vec<u8>> {
            self.fake.save_config(config)
        }
        fn save_config_checked(
            &self,
            cfg: &HubConfig,
            expected: Option<&ConfigFileState>,
        ) -> Result<ConfigFileState> {
            self.fake.save_config_checked(cfg, expected)
        }
        fn remove_config(&self) -> Result<()> {
            self.fake.remove_config()
        }
        fn config_path(&self) -> PathBuf {
            self.fake.config_path()
        }
        fn voice_config_path(&self) -> PathBuf {
            self.fake.voice_config_path()
        }
        fn voice_config_exists(&self) -> bool {
            self.fake.voice_config_exists()
        }
        fn read_voice_config_state(&self) -> Result<Option<ConfigFileState>> {
            self.fake.read_voice_config_state()
        }
        fn load_voice_config(&self) -> Result<Option<VoiceConfig>> {
            self.fake.load_voice_config()
        }
        fn create_voice_config_exclusive(&self, config: &VoiceConfig) -> Result<Option<Vec<u8>>> {
            self.fake.create_voice_config_exclusive(config)
        }
        fn remove_voice_config_if_unchanged(&self, expected_bytes: &[u8]) -> Result<bool> {
            self.fake.remove_voice_config_if_unchanged(expected_bytes)
        }
        fn read_secret_line(
            &self,
            prompt: &str,
            input: &mut dyn BufRead,
            output: &mut dyn Write,
            stdin_tty: bool,
        ) -> Result<Option<String>> {
            self.fake.read_secret_line(prompt, input, output, stdin_tty)
        }
        fn ensure_chamber_root(&self, dir: &Path) -> Result<()> {
            self.fake.ensure_chamber_root(dir)
        }
        fn ensure_owner_token(&self) -> Result<String> {
            self.fake.ensure_owner_token()
        }
        fn validate_agent(&self, cmd: &str) -> Result<()> {
            self.fake.validate_agent(cmd)
        }
        fn normalize_agent_command(&self, raw: &str) -> Result<String> {
            self.fake.normalize_agent_command(raw)
        }
        fn snapshot_service(&self) -> Result<Option<crate::service::ServiceSnapshot>> {
            self.fake.snapshot_service()
        }
        fn install_or_restart_service(
            &self,
            config: &HubConfig,
            expected_snapshot: Option<&crate::service::ServiceSnapshot>,
            expected_receipt: Option<&crate::service::ServiceInstallReceipt>,
        ) -> Result<(PathBuf, crate::service::ServiceInstallReceipt)> {
            self.fake
                .install_or_restart_service(config, expected_snapshot, expected_receipt)
        }
        fn restore_service(
            &self,
            snapshot: Option<&crate::service::ServiceSnapshot>,
            created_receipt: Option<&crate::service::ServiceInstallReceipt>,
            force_public: bool,
            expected_open_config: Option<&crate::service::OpenRestoreConfigExpectation<'_>>,
        ) -> Result<crate::service::ServiceRestoreOutcome> {
            self.fake.restore_service(
                snapshot,
                created_receipt,
                force_public,
                expected_open_config,
            )
        }
        fn install_mutation_cancel_guard(&self) -> Result<Box<dyn Any>> {
            self.active_guards.set(self.active_guards.get() + 1);
            Ok(Box::new(ActiveGuard(self.active_guards.clone())))
        }
        fn is_cancelled(&self) -> bool {
            self.fake.is_cancelled()
        }
        fn verify_service_active(&self) -> Result<u32> {
            self.fake.verify_service_active()
        }
        fn verify_hub_ready(
            &self,
            host: &str,
            port: u16,
            owner_token: &str,
            host_header: Option<&str>,
            expected_pid: Option<u32>,
        ) -> Result<String> {
            self.fake
                .verify_hub_ready(host, port, owner_token, host_header, expected_pid)
        }
        fn verify_remote_origin(
            &self,
            url: &str,
            owner_token: &str,
            expected_pid: Option<u32>,
        ) -> Result<()> {
            self.fake
                .verify_remote_origin(url, owner_token, expected_pid)
        }
        fn tailscale_identity(&self) -> Option<TailscaleIdentity> {
            if self.active_guards.get() > 0 {
                self.saw_guard_on_ts_id.set(true);
            }
            if self.cancel_on_ts_id {
                *self.fake.cancelled.borrow_mut() = true;
                return None;
            }
            self.fake.tailscale_identity()
        }
        fn tailscale_serve_state(
            &self,
            dns_name: &str,
            hub_host: &str,
            port: u16,
        ) -> TailscaleServeState {
            if self.active_guards.get() > 0 {
                self.saw_guard_on_ts_serve.set(true);
            }
            self.fake.tailscale_serve_state(dns_name, hub_host, port)
        }
        fn enable_tailscale_serve(&self, port: u16, interactive: bool) -> Result<()> {
            self.fake.enable_tailscale_serve(port, interactive)
        }
    }

    // 1. Explicit `--tailscale` preflight runs under cancel guard and propagates cancellation cleanly.
    let mut base = FakeEnv::new();
    base.tailscale_id = Some(ts_id("node-ts1", "ts1.tailnet.ts.net"));
    let env = GuardTrackingEnv {
        fake: base,
        active_guards: Rc::new(Cell::new(0)),
        saw_guard_on_ts_id: Cell::new(false),
        saw_guard_on_ts_serve: Cell::new(false),
        cancel_on_ts_id: true,
    };
    let mut inp = Cursor::new(Vec::<u8>::new());
    let mut out = Vec::new();
    let err = run_setup(
        &SetupOptions {
            yes: true,
            tailscale: true,
            ..Default::default()
        },
        &env,
        &mut inp,
        &mut out,
        TTY,
    )
    .unwrap_err();
    assert!(
        env.saw_guard_on_ts_id.get(),
        "R60-P3-4: --tailscale preflight must hold mutation cancel guard during tailscale_identity_checked"
    );
    assert_eq!(
        env.active_guards.get(),
        0,
        "R60-P3-4: preflight cancel guard must be dropped on exit"
    );
    assert!(
        format!("{err:#}").contains("interrupted by signal"),
        "R60-P3-4: cancellation during --tailscale preflight must surface signal error: {err:#}"
    );

    // 2. Interactive Tailscale inspection runs under cancel guard and drops it before prompt_yes_no.
    struct PromptGuardCheckReader {
        inner: Cursor<Vec<u8>>,
        active_guards: Rc<Cell<usize>>,
        saw_active_during_prompt: Rc<Cell<bool>>,
    }
    impl std::io::Read for PromptGuardCheckReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.active_guards.get() > 0 {
                self.saw_active_during_prompt.set(true);
            }
            self.inner.read(buf)
        }
    }
    impl std::io::BufRead for PromptGuardCheckReader {
        fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
            if self.active_guards.get() > 0 {
                self.saw_active_during_prompt.set(true);
            }
            self.inner.fill_buf()
        }
        fn consume(&mut self, amt: usize) {
            self.inner.consume(amt);
        }
    }

    let mut base2 = FakeEnv::new();
    base2.tailscale_id = Some(ts_id("node-ts2", "ts2.tailnet.ts.net"));
    let active2 = Rc::new(Cell::new(0));
    let saw_during_prompt = Rc::new(Cell::new(false));
    let env2 = GuardTrackingEnv {
        fake: base2,
        active_guards: active2.clone(),
        saw_guard_on_ts_id: Cell::new(false),
        saw_guard_on_ts_serve: Cell::new(false),
        cancel_on_ts_id: false,
    };
    let mut reader = PromptGuardCheckReader {
        inner: Cursor::new(b"\n\nn\n".to_vec()),
        active_guards: active2.clone(),
        saw_active_during_prompt: saw_during_prompt.clone(),
    };
    let mut out2 = Vec::new();
    run_setup(&SetupOptions::default(), &env2, &mut reader, &mut out2, TTY)
        .expect("R60-P3-4: interactive setup should succeed");
    assert!(
        env2.saw_guard_on_ts_id.get() && env2.saw_guard_on_ts_serve.get(),
        "R60-P3-4: interactive Tailscale inspection must hold mutation cancel guard"
    );
    assert!(
        !saw_during_prompt.get(),
        "R60-P3-4: mutation cancel guard MUST be dropped before interactive prompts!"
    );
    assert_eq!(active2.get(), 0);
}

/// Round 61 P2-9: Even in local-only setup (`--no-tailscale`) when readiness
/// succeeds, an external edit to `cryohub.toml` arriving during readiness MUST
/// cause setup to abort cleanly WITHOUT printing stale settings AND preserve
/// the concurrent external edit untouched!
#[test]
fn round61_p2_9_local_setup_rejects_external_config_edit_during_readiness() {
    let env = FakeEnv::new();
    let external_cfg = HubConfig {
        port: 9999,
        default_agent: "codex".to_string(),
        ..Default::default()
    };
    *env.mutate_config_externally_on_ready.borrow_mut() = Some(external_cfg.clone());

    let mut inp = Cursor::new(Vec::<u8>::new());
    let mut out = Vec::new();
    let err = run_setup(
        &SetupOptions {
            yes: true,
            no_tailscale: true,
            port: Some(8765),
            ..Default::default()
        },
        &env,
        &mut inp,
        &mut out,
        TTY,
    )
    .unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("changed externally"),
        "R61-P2-9: local-only setup must detect external config edit during readiness: {msg}"
    );
    let stdout = String::from_utf8_lossy(&out);
    assert!(
        !stdout.contains("Cryohub service running at"),
        "R61-P2-9: aborted setup must NOT report stale settings on stdout:\n{stdout}"
    );
    let persisted_raw = env
        .config_raw_bytes
        .borrow()
        .clone()
        .expect("R61-P2-9: concurrent external edit must remain persisted");
    let persisted: HubConfig =
        toml::from_str(std::str::from_utf8(&persisted_raw).unwrap()).unwrap();
    assert_eq!(
        persisted.port, 9999,
        "R61-P2-9: concurrent external port edit must be preserved untouched"
    );
    assert_eq!(
        persisted.default_agent, "codex",
        "R61-P2-9: concurrent external default_agent edit must be preserved untouched"
    );
}

/// Round 62 P2-2: A same-length in-place write occurring AFTER the final
/// ownership read (`read_to_end`) has consumed the old bytes and BEFORE the
/// post-read descriptor metadata check MUST be detected via pre-read vs
/// post-read `(len, mtime, ctime)` metadata comparison in BOTH
/// `write_file_checked_no_follow` AND `remove_regular_file_checked`!
#[cfg(unix)]
#[test]
fn round62_p2_2_same_length_edit_after_final_read_before_post_meta_is_preserved() {
    use std::io::{Seek, SeekFrom, Write};
    use std::os::unix::fs::MetadataExt;
    use std::sync::{Arc, Mutex};

    struct HookGuard;
    impl Drop for HookGuard {
        fn drop(&mut self) {
            crate::persistence::set_test_after_final_read_hook(None);
        }
    }
    let _hook_guard = HookGuard;

    let tmp = tempfile::tempdir().unwrap();

    // Helper: write a same-length in-place edit via an already-open FD after
    // advancing the filesystem clock (or mtime) so the pre-read vs post-read
    // metadata timestamp/ctime changes unambiguously.
    let same_length_inplace_edit = |path: &std::path::Path, replacement: &'static [u8]| {
        let mut f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        let orig_meta = f.metadata().unwrap();
        // Wait briefly if needed so coarse-tick filesystems advance mtime/ctime.
        let mut edited = false;
        for _ in 0..40 {
            f.seek(SeekFrom::Start(0)).unwrap();
            f.write_all(replacement).unwrap();
            f.flush().unwrap();
            let cur_meta = f.metadata().unwrap();
            if cur_meta.mtime() != orig_meta.mtime()
                || cur_meta.mtime_nsec() != orig_meta.mtime_nsec()
                || cur_meta.ctime() != orig_meta.ctime()
                || cur_meta.ctime_nsec() != orig_meta.ctime_nsec()
            {
                edited = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            edited,
            "test precondition: same-length write must advance mtime or ctime"
        );
    };

    // 1. `write_file_checked_no_follow`: same-length edit on the displaced file
    //    after final read (before post-read metadata check) must be caught and
    //    preserved untouched (never unlinked)!
    let cfg_write = tmp.path().join("r62-write-race.toml");
    let orig_bytes = b"port = 8113\n";
    let ext_bytes = b"port = 8114\n";
    assert_eq!(orig_bytes.len(), ext_bytes.len());
    std::fs::write(&cfg_write, orig_bytes).unwrap();
    let (_, orig_id) = crate::persistence::read_regular_file_bounded(
        &cfg_write,
        "cryohub.toml",
        crate::persistence::MAX_CONFIG_FILE_BYTES,
    )
    .unwrap()
    .unwrap();
    let fired_w = Arc::new(Mutex::new(false));
    let fired_w_cb = Arc::clone(&fired_w);
    let w_parent = cfg_write.parent().unwrap().to_path_buf();
    crate::persistence::set_test_after_final_read_hook(Some(Box::new(move |p| {
        if p.parent() == Some(w_parent.as_path())
            && p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.contains("r62-write-race.toml"))
        {
            let mut done = fired_w_cb.lock().unwrap();
            if !*done {
                *done = true;
                same_length_inplace_edit(p, ext_bytes);
            }
        }
    })));
    let err_w = crate::persistence::write_file_checked_no_follow(
        &cfg_write,
        "cryohub.toml",
        b"port = 9999\n",
        crate::persistence::MAX_CONFIG_FILE_BYTES,
        None,
        crate::persistence::ExpectedFileState::MustMatch {
            id: orig_id,
            bytes: orig_bytes,
        },
    )
    .unwrap_err();
    crate::persistence::set_test_after_final_read_hook(None);
    assert!(*fired_w.lock().unwrap(), "after-final-read hook must fire");
    let pm = crate::persistence::partial_publish_mismatch(&err_w).unwrap_or_else(|| {
        panic!(
            "R62-P2-2: expected PartialPublishMismatchError preserving displaced file: {err_w:#}"
        )
    });
    let displaced = pm
        .displaced_path
        .as_ref()
        .expect("R62-P2-2: displaced file with same-length concurrent edit must be preserved");
    assert_eq!(
        std::fs::read(displaced).unwrap(),
        ext_bytes,
        "R62-P2-2: same-length edit during final read must be preserved untouched!"
    );

    // 2. `remove_regular_file_checked` (isolation branch): same-length edit on
    //    the isolated `<aside_dir>/target` after final read must abort removal
    //    and restore the edited file intact at the original path!
    let cfg_rm = tmp.path().join("r62-remove-race.toml");
    std::fs::write(&cfg_rm, orig_bytes).unwrap();
    let (_, rm_id) = crate::persistence::read_regular_file_bounded(
        &cfg_rm,
        "cryohub.toml",
        crate::persistence::MAX_CONFIG_FILE_BYTES,
    )
    .unwrap()
    .unwrap();
    let fired_r = Arc::new(Mutex::new(false));
    let fired_r_cb = Arc::clone(&fired_r);
    let rm_parent = cfg_rm.parent().unwrap().to_path_buf();
    crate::persistence::set_test_after_final_read_hook(Some(Box::new(move |p| {
        if p.file_name().and_then(|n| n.to_str()) == Some("target")
            && p.parent().and_then(|d| d.parent()) == Some(rm_parent.as_path())
        {
            let mut done = fired_r_cb.lock().unwrap();
            if !*done {
                *done = true;
                same_length_inplace_edit(p, ext_bytes);
            }
        }
    })));
    let err_r = crate::persistence::remove_regular_file_checked(
        &cfg_rm,
        "cryohub.toml",
        crate::persistence::MAX_CONFIG_FILE_BYTES,
        rm_id,
        orig_bytes,
    )
    .unwrap_err();
    crate::persistence::set_test_after_final_read_hook(None);
    assert!(
        *fired_r.lock().unwrap(),
        "after-final-read hook must fire on isolated remove"
    );
    assert!(
        crate::persistence::is_file_identity_mismatch(&err_r),
        "R62-P2-2: remove_regular_file_checked must fail with FileIdentityMismatchError: {err_r:#}"
    );
    assert_eq!(
        std::fs::read(&cfg_rm).unwrap(),
        ext_bytes,
        "R62-P2-2: same-length edit during isolated removal final read must be restored & preserved!"
    );
}

/// Round 62 P2-4, P3-3, and P3-4:
/// 1. Managed service stopping or changing PID after initial readiness (e.g.
///    during late Tailscale/HTTPS verification) MUST abort at the common
///    success barrier without reporting `Cryohub service running`.
/// 2. Shutdown (`ActiveState=deactivating`) observed at the final success
///    barrier MUST still suppress rollback reactivation.
/// 3. Removing or externally editing a newly created `cryohub-voice.toml`
///    during readiness MUST prevent falsely announcing the removed voice
///    configuration while preserving concurrent external edits.
/// 4. `format_local_url` brackets IPv6 literals and normalizes wildcards.
#[test]
fn round62_p2_4_p3_3_p3_4_success_barrier_liveness_voice_and_ipv6_urls() {
    // 1a. Service stops before final success barrier -> aborts and never prints running.
    let env_stopped = FakeEnv::new();
    env_stopped
        .service_active_results_queue
        .borrow_mut()
        .push_back(Ok(TEST_PID));
    env_stopped
        .service_active_results_queue
        .borrow_mut()
        .push_back(Err(anyhow::anyhow!("Managed Cryohub OS service stopped")));
    let mut inp1 = Cursor::new(Vec::<u8>::new());
    let mut out1 = Vec::new();
    let err1 = run_setup(
        &SetupOptions {
            yes: true,
            no_tailscale: true,
            ..Default::default()
        },
        &env_stopped,
        &mut inp1,
        &mut out1,
        TTY,
    )
    .unwrap_err();
    assert!(
        format!("{err1:#}").contains("stopped"),
        "R62-P2-4: expected service-stopped barrier error: {err1:#}"
    );
    assert!(
        !String::from_utf8_lossy(&out1).contains("Cryohub service running at"),
        "R62-P2-4: stopped service must never print success banner"
    );

    // 1b. Managed PID changes before final success barrier -> aborts!
    let env_pid_swap = FakeEnv::new();
    env_pid_swap
        .service_active_results_queue
        .borrow_mut()
        .push_back(Ok(TEST_PID));
    env_pid_swap
        .service_active_results_queue
        .borrow_mut()
        .push_back(Ok(TEST_PID + 99));
    let mut inp1b = Cursor::new(Vec::<u8>::new());
    let mut out1b = Vec::new();
    let err1b = run_setup(
        &SetupOptions {
            yes: true,
            no_tailscale: true,
            ..Default::default()
        },
        &env_pid_swap,
        &mut inp1b,
        &mut out1b,
        TTY,
    )
    .unwrap_err();
    assert!(
        format!("{err1b:#}").contains("changed PID"),
        "R62-P2-4: expected PID-change barrier error: {err1b:#}"
    );

    // 2. Operator shutdown (`deactivating`) at the final barrier suppresses rollback reactivation.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let mut env_sd = FakeEnv::new();
        env_sd.service_installed = true;
        let mut snap = fake_service_snapshot();
        #[cfg(target_os = "linux")]
        {
            snap.unit_file_state = "enabled".into();
            snap.was_active = true;
        }
        #[cfg(target_os = "macos")]
        {
            snap.was_loaded = true;
            snap.was_active = true;
        }
        *env_sd.service_snapshot_override.borrow_mut() = Some(snap);
        env_sd
            .service_active_results_queue
            .borrow_mut()
            .push_back(Ok(TEST_PID));
        env_sd
            .service_active_results_queue
            .borrow_mut()
            .push_back(Err(anyhow::Error::new(
                crate::service::ServiceShutdownInProgressError(anyhow::anyhow!(
                    "systemd --user reports hub is deactivating"
                )),
            )));
        let mut inp2 = Cursor::new(Vec::<u8>::new());
        let mut out2 = Vec::new();
        let err2 = run_setup(
            &SetupOptions {
                yes: true,
                no_tailscale: true,
                ..Default::default()
            },
            &env_sd,
            &mut inp2,
            &mut out2,
            TTY,
        )
        .unwrap_err();
        assert!(format!("{err2:#}").contains("deactivating"), "{err2:#}");
        let restored = env_sd
            .restore_snapshots
            .borrow()
            .first()
            .and_then(|s| s.clone())
            .expect("R62-P2-4: rollback must restore snapshot");
        assert!(
            !restored.was_active,
            "R62-P2-4: shutdown observed at final barrier must suppress rollback reactivation"
        );
    }

    // 3a. R62-P3-3: Newly created voice config deleted during readiness MUST NOT
    //     be announced on stdout and must report `voice_configured == false`.
    let env_vdel = FakeEnv::new();
    *env_vdel.delete_voice_externally_on_ready.borrow_mut() = true;
    let mut inp3a = Cursor::new(b"\ny\nsecret-voice-key\n".to_vec());
    let mut out3a = Vec::new();
    let res3a = run_setup(
        &SetupOptions {
            no_tailscale: true,
            ..Default::default()
        },
        &env_vdel,
        &mut inp3a,
        &mut out3a,
        TTY,
    )
    .expect("hub setup should still succeed when optional voice file is deleted externally");
    let stdout3a = String::from_utf8_lossy(&out3a);
    assert!(
        !stdout3a.contains("Voice agent configured in"),
        "R62-P3-3: must NOT announce removed cryohub-voice.toml:\n{stdout3a}"
    );
    assert!(
        !res3a.voice_configured,
        "R62-P3-3: SetupOutcome.voice_configured must be false when voice file was removed"
    );

    // 3b. R62-P3-3: Concurrent edit to newly created voice config during readiness
    //     is preserved untouched without falsely announcing our created 0600 file.
    let env_vedit = FakeEnv::new();
    *env_vedit.append_comment_to_voice_on_ready.borrow_mut() = true;
    let mut inp3b = Cursor::new(b"\ny\nsecret-voice-key\n".to_vec());
    let mut out3b = Vec::new();
    let _res3b = run_setup(
        &SetupOptions {
            no_tailscale: true,
            ..Default::default()
        },
        &env_vedit,
        &mut inp3b,
        &mut out3b,
        TTY,
    )
    .expect("hub setup should succeed while preserving external voice config edit");
    let stdout3b = String::from_utf8_lossy(&out3b);
    assert!(
        !stdout3b.contains("Voice agent configured in"),
        "R62-P3-3: must NOT falsely announce overwritten voice config:\n{stdout3b}"
    );
    assert!(
        String::from_utf8(env_vedit.voice_raw_bytes.borrow().clone().unwrap())
            .unwrap()
            .contains("# external voice comment"),
        "R62-P3-3: concurrent voice config edit must be preserved untouched"
    );

    // 4. R62-P3-4 & R63-P3-2: IPv6 bracketing, wildcard normalization, and
    //    `format_display_url` preserving `localhost` for unprobed display URLs.
    assert_eq!(format_local_url("::1", 8765), "http://[::1]:8765");
    assert_eq!(format_local_url("::", 8765), "http://[::1]:8765");
    assert_eq!(format_local_url("0.0.0.0", 8765), "http://127.0.0.1:8765");
    assert_eq!(format_local_url("127.0.0.1", 8765), "http://127.0.0.1:8765");
    assert_eq!(
        format_display_url("localhost", 8765),
        "http://localhost:8765",
        "R63-P3-2: unprobed display URL must preserve localhost verbatim"
    );
    assert_eq!(format_display_url("::1", 8765), "http://[::1]:8765");
    assert_eq!(format_display_url("::", 8765), "http://[::1]:8765");
    assert_eq!(format_display_url("0.0.0.0", 8765), "http://127.0.0.1:8765");
}

/// Round 63 P2-8, P2-9, P3-1, and P3-3:
/// 1. R63-P2-8: External `cryohub.toml` drift during pre-activation Tailscale
///    inspection MUST abort BEFORE invoking `enable_tailscale_serve` (zero
///    Serve enable calls) while preserving the external edit.
/// 2. R63-P2-9: Tailscale profile switch / Serve route drop occurring during
///    the final success-barrier readiness check MUST abort without emitting
///    remote Tailscale links, owner token, or QR code.
/// 3. R63-P3-1: `effective_config_locked_for_start_with_policy(..., false)`
///    rejects `port = 0` on the final locked config reread (not just preview).
/// 4. R63-P3-3: A permissions-only `chmod 0644` on `cryohub-voice.toml` during
///    readiness suppresses the misleading `(mode 0600)` announcement AND
///    prevents rollback from deleting the chmod'd file.
#[test]
fn round63_p2_8_p2_9_p3_1_p3_3_tailscale_activation_final_order_port0_and_voice_mode() {
    // 1. R63-P2-8: External config edit during `pre_mutate_insp` aborts BEFORE
    //    `enable_tailscale_serve` with zero Serve enable calls!
    {
        let mut env = FakeEnv::new();
        env.voice_exists = true;
        env.tailscale_id = Some(ts_id("node-1", "box.tail1234.ts.net"));
        let ext_bytes =
            b"host = \"127.0.0.1\"\nport = 9876\npublic = true\ndefault_agent = \"agy\"\n".to_vec();
        *env.mutate_config_on_serve_probe_after_ready.borrow_mut() = Some(ext_bytes.clone());
        let mut inp = Cursor::new(Vec::new());
        let mut out = Vec::new();
        let err = run_setup(
            &SetupOptions {
                tailscale: true,
                yes: true,
                ..Default::default()
            },
            &env,
            &mut inp,
            &mut out,
            TTY,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("changed externally before enabling Tailscale Serve"),
            "R63-P2-8: expected pre-activation config-drift rejection, got: {msg}"
        );
        assert!(
            env.tailscale_enable_calls.borrow().is_empty(),
            "R63-P2-8: MUST NOT invoke enable_tailscale_serve after config drift during inspection!"
        );
        assert_eq!(
            env.config_raw_bytes.borrow().as_deref(),
            Some(ext_bytes.as_slice()),
            "R63-P2-8: concurrent external config edit must be preserved untouched"
        );
    }

    // 2. R63-P2-9: Tailscale profile switch occurring AFTER `verify_remote_origin`
    //    during the final success-barrier readiness check MUST abort without
    //    printing remote links, credentials, or QR code!
    {
        let mut env = FakeEnv::new();
        env.voice_exists = true;
        env.tailscale_id = Some(ts_id("node-A", "a.tail1234.ts.net"));
        // After 5th verify_hub_ready (1: initial, 2: pre-inspect, 3: pre-enable
        // barrier, 4: post-enable with public_host, 5: final success-barrier
        // local HTTP readiness), the next Tailscale inspection is the final
        // success-barrier `revalidate_tailscale_origin_before_credentials`!
        *env.tailscale_id_on_serve_inspect_after_ready_count
            .borrow_mut() = Some((5, Some(ts_id("node-B", "b.tail1234.ts.net"))));
        let mut inp = Cursor::new(Vec::new());
        let mut out = Vec::new();
        let err = run_setup(
            &SetupOptions {
                tailscale: true,
                yes: true,
                print_token: true,
                ..Default::default()
            },
            &env,
            &mut inp,
            &mut out,
            TTY,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("Active Tailscale profile changed"),
            "R63-P2-9: final success-barrier Tailscale revalidation must reject profile switch: {msg}"
        );
        let stdout = String::from_utf8_lossy(&out);
        assert!(
            !stdout.contains(TEST_TOKEN) && !stdout.contains("https://a.tail1234.ts.net"),
            "R63-P2-9: aborted setup must NOT print credentials or stale Tailscale URL:\n{stdout}"
        );
    }

    // 3. R63-P3-1: `effective_config_locked_for_start_with_policy(..., false)`
    //    rejects `port = 0` on the final locked reread even when caller passed `port = None`.
    #[cfg(unix)]
    {
        let tmp = tempfile::tempdir().unwrap();
        let cfg_home = tmp.path().join("cfg");
        let state_home = tmp.path().join("state");
        std::fs::create_dir_all(cfg_home.join("cryo")).unwrap();
        std::fs::create_dir_all(&state_home).unwrap();
        let _env = crate::test_support::EnvVarGuard::set_paths(&[
            ("XDG_CONFIG_HOME", &cfg_home),
            ("XDG_STATE_HOME", &state_home),
        ]);
        let cfg_file = cfg_home.join("cryo/cryohub.toml");
        std::fs::write(&cfg_file, "host = \"127.0.0.1\"\nport = 0\n").unwrap();
        let lock = crate::hub::config::acquire_hub_lock().unwrap();
        let err = crate::hub::config::effective_config_locked_for_start_with_policy(
            &lock, None, None, None, None, false,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("Invalid port 0"),
            "R63-P3-1: persistent start must reject port 0 on final reread: {err:#}"
        );
    }

    // 4. R63-P3-3: Real filesystem voice config permissions change (`chmod 0644`)
    //    during readiness suppresses `(mode 0600)` announcement AND prevents
    //    rollback deletion!
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let cfg_home = tmp.path().join("r63-p3-3-cfg");
        let state_home = tmp.path().join("r63-p3-3-state");
        std::fs::create_dir_all(&cfg_home).unwrap();
        std::fs::create_dir_all(&state_home).unwrap();
        let _env = crate::test_support::EnvVarGuard::set_paths(&[
            ("XDG_CONFIG_HOME", &cfg_home),
            ("XDG_STATE_HOME", &state_home),
        ]);

        let real_env = RealSetupEnv {
            service_label: "hub",
        };
        let voice_cfg = VoiceConfig {
            provider: "doubao".into(),
            doubao: Some(DoubaoVoiceConfig::with_api_key("r63-voice-secret".into())),
            ..Default::default()
        };
        let created_st = real_env
            .create_voice_config_exclusive_state(&voice_cfg)
            .unwrap()
            .expect("should create brand-new cryohub-voice.toml");
        assert_eq!(created_st.file_mode, Some(0o600));
        let voice_path = real_env.voice_config_path();
        assert_eq!(
            real_env.read_voice_config_state().unwrap().as_ref(),
            Some(&created_st)
        );

        // External actor changes permissions from 0600 -> 0644 without touching bytes.
        std::fs::set_permissions(&voice_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let after_chmod = real_env
            .read_voice_config_state()
            .unwrap()
            .expect("file still exists");
        assert_eq!(after_chmod.file_mode, Some(0o644));
        assert_ne!(
            after_chmod, created_st,
            "R63-P3-3: mode-only change must mismatch original created_voice_state"
        );

        // Rollback removal MUST fail closed and preserve the chmod'd file!
        let rm_err = real_env
            .remove_voice_config_checked(&created_st)
            .unwrap_err();
        assert!(
            crate::persistence::is_file_identity_mismatch(&rm_err),
            "R63-P3-3: rollback must reject deleting voice file whose permissions changed: {rm_err:#}"
        );
        assert!(
            voice_path.is_file(),
            "R63-P3-3: chmod'd voice file MUST be preserved untouched by rollback!"
        );
        assert_eq!(
            std::fs::metadata(&voice_path).unwrap().permissions().mode() & 0o777,
            0o644
        );
    }
}

/// Round 64 regressions:
/// 1. R64-P2-10: Tailscale Serve becoming `Conflict` or `Unknown` on the SAME
///    Tailscale profile during the pre-enable readiness probe MUST be caught
///    by the post-readiness Serve inspection and refuse/skip activation with
///    ZERO `enable_tailscale_serve` calls.
/// 2. R64-P3-2: Foreground `--port 0` keeps `0` as a runtime-only override and
///    preserves the existing persistent non-zero port (or default `8765`) in
///    `cryohub.toml` instead of writing `port = 0`.
#[test]
fn round64_p2_10_serve_readiness_drift_and_p3_2_ephemeral_foreground_port() {
    // 1a. R64-P2-10 / R67-P3-2 (`--tailscale` explicit): Serve turns into
    //     `Conflict` during the FINAL pre-enable `verify_hub_ready` probe
    //     (call #3, right before `final_pre_enable_insp`) while the active
    //     Tailscale profile remains identical (`node-A`). Must bail with
    //     ZERO `enable_tailscale_serve` calls!
    {
        let mut env = FakeEnv::new();
        env.service_installed = true;
        env.config.borrow_mut().public = false;
        env.tailscale_id = Some(ts_id("node-A", "a.ts.net"));
        *env.tailscale_state_on_ready_call.borrow_mut() = Some((
            3,
            TailscaleServeState::Conflict("foreign :443 appeared during readiness".into()),
        ));
        let opts = SetupOptions {
            tailscale: true,
            yes: true,
            ..Default::default()
        };
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let err = run_setup(&opts, &env, &mut input, &mut output, TTY).unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("foreign :443 appeared during readiness"),
            "R64-P2-10: expected post-readiness Serve conflict error, got: {msg}"
        );
        assert_eq!(
            env.tailscale_enable_calls.borrow().len(),
            0,
            "R64-P2-10: conflict appearing during pre-enable readiness MUST NOT invoke enable_tailscale_serve"
        );
        assert!(
            env.ready_calls.borrow().len() >= 3,
            "R67-P3-2: conflict must have been injected on final pre-enable readiness call #3 (got {})",
            env.ready_calls.borrow().len()
        );
    }

    // 1b. R64-P2-10 / R67-P3-2 (interactive non-forced Tailscale consent with
    //     `yes: false`): user consents interactively (`y`), then Serve becomes
    //     `Unknown` on readiness call #3 (right before `final_pre_enable_insp`).
    //     Must skip Serve cleanly with ZERO `enable_tailscale_serve` calls!
    {
        let mut env = FakeEnv::new();
        env.service_installed = true;
        env.config.borrow_mut().public = false;
        env.tailscale_id = Some(ts_id("node-A", "a.ts.net"));
        *env.tailscale_state_on_ready_call.borrow_mut() = Some((
            3,
            TailscaleServeState::Unknown("serve status timed out during readiness".into()),
        ));
        let opts = SetupOptions {
            yes: false,
            ..Default::default()
        };
        // Interactive prompts: chamber root (Enter), default agent (Enter),
        // remote/Tailscale consent ("y"), voice ("n").
        let mut input = Cursor::new(b"\n\ny\nn\n".to_vec());
        let mut output = Vec::new();
        let outcome = run_setup(&opts, &env, &mut input, &mut output, TTY).unwrap();
        assert!(
            !outcome.tailscale_enabled,
            "R67-P3-2: unreadable Serve state after final pre-enable readiness must skip Tailscale Serve"
        );
        assert_eq!(
            env.tailscale_enable_calls.borrow().len(),
            0,
            "R67-P3-2: Unknown Serve state after readiness MUST NOT invoke enable_tailscale_serve"
        );
        assert!(
            env.ready_calls.borrow().len() >= 3,
            "R67-P3-2: interactive consent path must reach readiness call #3 (got {})",
            env.ready_calls.borrow().len()
        );
    }

    // 1c. R67-P2-17: Managed service PID stops/changes AFTER blocking
    //     Tailscale Serve inspection immediately before `enable_tailscale_serve`
    //     -> must abort WITHOUT invoking `enable_tailscale_serve`!
    {
        let mut env = FakeEnv::new();
        env.service_installed = true;
        env.config.borrow_mut().public = false;
        env.tailscale_id = Some(ts_id("node-A", "a.ts.net"));
        // Call 1 (initial active): Ok(4242)
        // Call 2 (pre-ready active): Ok(4242)
        // Call 3 (post-Tailscale-inspection pre-enable active): Err(stopped!)
        env.service_active_results_queue
            .borrow_mut()
            .push_back(Ok(4242));
        env.service_active_results_queue
            .borrow_mut()
            .push_back(Ok(4242));
        env.service_active_results_queue
            .borrow_mut()
            .push_back(Err(anyhow::anyhow!(
                "service stopped during Tailscale inspection"
            )));
        let opts = SetupOptions {
            tailscale: true,
            yes: true,
            ..Default::default()
        };
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let err = run_setup(&opts, &env, &mut input, &mut output, TTY).unwrap_err();
        assert!(
            format!("{err:#}").contains("service stopped during Tailscale inspection"),
            "R67-P2-17: expected post-Tailscale-inspection active failure, got: {err:#}"
        );
        assert_eq!(
            env.tailscale_enable_calls.borrow().len(),
            0,
            "R67-P2-17: stopped service must abort BEFORE enable_tailscale_serve"
        );
    }

    // 1d. R67-P3-4 / R68-P3-4 / R68-P3-7: Failed fresh setup when exposure
    //     survives (`Uncertain` Tailscale lookup, non-forced `tailscale: false`,
    //     `yes: true`) MUST reach BOTH chamber-root creation AND service
    //     installation, and then remove the newly created empty `chamber_root`
    //     both when installation fails cleanly (`!service_touched`) AND when
    //     installation touches the service and rollback removes it
    //     (`ServiceRestoreOutcome::Removed`)!
    for clean_failure in [true, false] {
        let tmp_dir = tempfile::tempdir().unwrap();
        let fresh_root = tmp_dir
            .path()
            .join(format!("r68-p3-4-fresh-chambers-{clean_failure}"));
        let mut env = FakeEnv::new();
        env.config_existed_before = false;
        env.track_real_chamber_root = true;
        env.config.borrow_mut().chamber_root = fresh_root.clone();
        env.service_installed = false;
        if clean_failure {
            env.fail_install_service_clean = true;
        } else {
            env.fail_install_service = true;
            env.restore_service_outcome = Some(crate::service::ServiceRestoreOutcome::Removed);
        }
        *env.tailscale_id_lookup_override.borrow_mut() = Some(TailscaleIdentityLookup::Uncertain(
            "tailscaled unreachable".into(),
        ));
        let opts = SetupOptions {
            tailscale: false,
            no_tailscale: false,
            yes: true,
            ..Default::default()
        };
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let _ = run_setup(&opts, &env, &mut input, &mut output, TTY).unwrap_err();
        assert_eq!(
            env.service_calls.borrow().len(),
            1,
            "R68-P3-7: setup must actually reach chamber-root creation and service installation (clean_failure={clean_failure})"
        );
        assert!(
            !fresh_root.exists(),
            "R68-P3-4: failed fresh setup with confirmed-inactive service must clean up newly created empty chamber_root even when exposure_survives (clean_failure={clean_failure})"
        );
    }

    // 2. R64-P3-2: Foreground `--port 0` preserves existing persistent port
    //    (and default 8765 when absent) on disk while returning runtime port 0.
    {
        let tmp = tempfile::tempdir().unwrap();
        let cfg_home = tmp.path().join("r64-p3-2-cfg");
        let state_home = tmp.path().join("r64-p3-2-state");
        std::fs::create_dir_all(cfg_home.join("cryo")).unwrap();
        std::fs::create_dir_all(&state_home).unwrap();
        let _env = crate::test_support::EnvVarGuard::set_paths(&[
            ("XDG_CONFIG_HOME", &cfg_home),
            ("XDG_STATE_HOME", &state_home),
        ]);
        let cfg_path = cfg_home.join("cryo/cryohub.toml");

        // (a) No prior cryohub.toml -> persists default 8765, returns runtime 0.
        let lock = crate::hub::config::acquire_hub_lock().unwrap();
        let res_fresh = crate::hub::config::effective_config_locked_for_start_with_policy(
            &lock,
            None,
            Some(0),
            None,
            None,
            true,
        )
        .unwrap();
        assert_eq!(res_fresh.config.port, 0);
        let persisted_fresh = crate::hub::config::load_config_at(&cfg_path).unwrap();
        assert_eq!(
            persisted_fresh.port, 8765,
            "R64-P3-2: foreground --port 0 must persist default non-zero port 8765, not 0"
        );

        // (b) Existing cryohub.toml with port 9123 -> preserves 9123 untouched, returns runtime 0.
        std::fs::write(&cfg_path, "host = \"127.0.0.1\"\nport = 9123\n").unwrap();
        let res_existing = crate::hub::config::effective_config_locked_for_start_with_policy(
            &lock,
            None,
            Some(0),
            None,
            None,
            true,
        )
        .unwrap();
        assert_eq!(res_existing.config.port, 0);
        assert!(
            res_existing.receipt.is_none(),
            "R64-P3-2: foreground --port 0 with no other overrides should not rewrite cryohub.toml"
        );
        let persisted_existing = crate::hub::config::load_config_at(&cfg_path).unwrap();
        assert_eq!(
            persisted_existing.port, 9123,
            "R64-P3-2: foreground --port 0 must preserve existing persistent port 9123"
        );
        drop(lock);
    }
}

#[test]
fn round70_setup_delayed_pid_and_refreshed_serve_profile_switch() {
    // 1. R70-P1-1: Healthy service whose `verify_service_active` consistently
    //    takes 40ms (mirroring production 50ms `run_service_cmd` polling) MUST
    //    converge and succeed for BOTH `Available` and `AlreadyServing`.
    for (label, initial_state, expect_enable_calls) in [
        ("Available", TailscaleServeState::Available, 1usize),
        (
            "AlreadyServing",
            TailscaleServeState::AlreadyServing {
                url: "https://delayed.ts.net".into(),
                host: "delayed.ts.net".into(),
            },
            0usize,
        ),
    ] {
        let mut env = FakeEnv::new();
        env.tailscale_id = Some(ts_id("node-delayed", "delayed.ts.net"));
        *env.tailscale_state.borrow_mut() = initial_state;
        env.service_active_delay = Some(std::time::Duration::from_millis(40));
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let outcome = run_setup(
            &SetupOptions {
                yes: true,
                tailscale: true,
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap_or_else(|e| {
            panic!(
                "R70-P1-1 ({label}): healthy 40ms verify_service_active must succeed, got: {e:#}"
            )
        });
        assert!(
            outcome.tailscale_enabled,
            "R70-P1-1 ({label}): expected tailscale_enabled == true"
        );
        assert_eq!(
            outcome.remote_url.as_deref(),
            Some("https://delayed.ts.net"),
            "R70-P1-1 ({label}): expected verified remote URL"
        );
        assert_eq!(
            env.tailscale_enable_calls.borrow().len(),
            expect_enable_calls,
            "R70-P1-1 ({label}): unexpected enable_tailscale_serve call count"
        );
    }

    // 2. R70-P2-1: Switching Tailscale profile DURING the refreshed pre-enable
    //    Serve inspection (triggered when the pre-enable PID probe takes >= 25ms)
    //    MUST abort BEFORE calling `enable_tailscale_serve`.
    {
        let mut env = FakeEnv::new();
        env.tailscale_id = Some(ts_id("node-orig", "orig.ts.net"));
        *env.tailscale_state.borrow_mut() = TailscaleServeState::Available;
        env.service_active_delay = Some(std::time::Duration::from_millis(35));
        // Call 1: pre-enable Serve inspection (`Available`),
        // Call 2: refreshed pre-enable Serve inspection inside `if pid_blocked` ->
        //         profile switches to `node-other` DURING that inspection!
        *env.tailscale_id_on_serve_inspect_call.borrow_mut() =
            Some((2, Some(ts_id("node-other", "other.ts.net"))));
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                tailscale: true,
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("Active Tailscale profile changed"),
            "R70-P2-1: expected profile change rejection after refreshed Serve inspection, got: {msg}"
        );
        assert_eq!(
            env.tailscale_enable_calls.borrow().len(),
            0,
            "R70-P2-1: MUST NOT invoke enable_tailscale_serve when profile switched during refreshed Serve inspection"
        );
    }

    // 2b. R71-P2-4 / R74-P2-7: Switching Tailscale profile DURING the pre-enable
    //     delayed PID probe (call #3, returning the original PID!) MUST abort
    //     BEFORE calling `enable_tailscale_serve`, and ZERO additional blocking
    //     `verify_service_active` calls occur after the final Tailscale check!
    {
        let mut env = FakeEnv::new();
        env.tailscale_id = Some(ts_id("node-orig", "orig.ts.net"));
        *env.tailscale_state.borrow_mut() = TailscaleServeState::Available;
        env.service_active_delay = Some(std::time::Duration::from_millis(35));
        *env.tailscale_id_on_service_active_call.borrow_mut() =
            Some((3, Some(ts_id("node-switched", "switched.ts.net"))));
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                tailscale: true,
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("Active Tailscale profile changed"),
            "R71-P2-4: expected profile change rejection after pre-enable PID probe, got: {msg}"
        );
        assert_eq!(
            env.tailscale_enable_calls.borrow().len(),
            0,
            "R71-P2-4: MUST NOT invoke enable_tailscale_serve when profile switched during pre-enable PID probe"
        );
    }

    // 2c. R72-P2-4 (fast probe, NO delay!): Switching Tailscale profile during
    //     fast pre-enable PID probe #3 MUST STILL abort BEFORE enabling Serve!
    {
        let mut env = FakeEnv::new();
        env.tailscale_id = Some(ts_id("node-orig", "orig.ts.net"));
        *env.tailscale_state.borrow_mut() = TailscaleServeState::Available;
        // Zero artificial delay (`service_active_delay: None`)!
        *env.tailscale_id_on_service_active_call.borrow_mut() =
            Some((3, Some(ts_id("node-fast-switch", "fast.ts.net"))));
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                tailscale: true,
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("Active Tailscale profile changed"),
            "R72-P2-4 (fast probe): expected profile change rejection, got: {msg}"
        );
        assert_eq!(
            env.tailscale_enable_calls.borrow().len(),
            0,
            "R72-P2-4 (fast probe): MUST NOT invoke enable_tailscale_serve on fast profile switch"
        );
    }

    // 2d. R72-P2-4 (delayed pre-enable probe, SAME profile!): Changing Serve
    //     state to `Conflict` during pre-enable PID probe #3 while keeping the
    //     original profile MUST abort BEFORE enabling Serve!
    {
        let mut env = FakeEnv::new();
        env.tailscale_id = Some(ts_id("node-orig", "orig.ts.net"));
        *env.tailscale_state.borrow_mut() = TailscaleServeState::Available;
        env.service_active_delay = Some(std::time::Duration::from_millis(35));
        *env.tailscale_state_on_service_active_call.borrow_mut() =
            Some((3, TailscaleServeState::Conflict("foreign :443".into())));
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                tailscale: true,
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("Tailscale Serve state changed"),
            "R72-P2-4 (same-profile route conflict): expected Serve state change rejection, got: {msg}"
        );
        assert_eq!(
            env.tailscale_enable_calls.borrow().len(),
            0,
            "R72-P2-4 (same-profile route conflict): MUST NOT invoke enable_tailscale_serve when route conflicted during call #3"
        );
    }

    // 2e. R73-P2-6 / R74-P2-7 (fast & delayed PID probes, ZERO elapsed-time
    //     heuristic!): Modifying `cryohub.toml` during the FINAL pre-enable
    //     Tailscale Serve inspection (ALWAYS call #6 regardless of PID probe
    //     duration!) MUST be detected before `enable_tailscale_serve`,
    //     preserving the concurrent config and making ZERO Serve activation calls!
    for (label, delay) in [
        ("fast PID probe", None),
        (
            "delayed PID probe",
            Some(std::time::Duration::from_millis(35)),
        ),
    ] {
        let mut env = FakeEnv::new();
        env.tailscale_id = Some(ts_id("node-orig", "orig.ts.net"));
        *env.tailscale_state.borrow_mut() = TailscaleServeState::Available;
        env.service_active_delay = delay;
        let external_cfg =
            b"host = \"127.0.0.1\"\nport = 4040\n# r73-p2-6 external edit\n".to_vec();
        *env.mutate_config_on_serve_inspect_call.borrow_mut() = Some((6, external_cfg.clone()));
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                tailscale: true,
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("cryohub.toml changed externally before enabling Tailscale Serve"),
            "R73-P2-6 ({label}): expected external config rejection after final Serve inspection, got: {msg}"
        );
        assert_eq!(
            *env.serve_inspect_calls.borrow(),
            6,
            "R73-P2-6 ({label}): mutation must fire on exact final pre-enable Serve inspection #6"
        );
        assert_eq!(
            env.tailscale_enable_calls.borrow().len(),
            0,
            "R73-P2-6 ({label}): MUST make ZERO enable_tailscale_serve calls when config changed during final inspection"
        );
        assert_eq!(
            env.config_raw_bytes.borrow().as_deref(),
            Some(external_cfg.as_slice()),
            "R73-P2-6 ({label}): concurrent external config edit MUST be preserved"
        );
    }

    // 2f. R73-P2-6 & R74-P2-7 (slow final Serve inspection): If the final
    //     pre-enable Serve inspection (call #6) blocks (>= 35ms) and the
    //     managed service changes PID during that inspection, setup MUST detect
    //     the PID change via non-blocking check (ZERO extra blocking
    //     `verify_service_active` calls after call #6!) and abort BEFORE
    //     calling `enable_tailscale_serve`!
    {
        let mut env = FakeEnv::new();
        env.tailscale_id = Some(ts_id("node-orig", "orig.ts.net"));
        *env.tailscale_state.borrow_mut() = TailscaleServeState::Available;
        *env.slow_serve_inspect_pid_change.borrow_mut() =
            Some((6, std::time::Duration::from_millis(35), 99_777));
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                tailscale: true,
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("changed PID during final Tailscale Serve inspection"),
            "R73-P2-6 / R74-P2-7: expected non-blocking PID change abort, got: {msg}"
        );
        assert_eq!(
            *env.serve_inspect_calls.borrow(),
            6,
            "R74-P2-7: must fire on final pre-enable Serve inspection #6"
        );
        assert_eq!(
            *env.service_active_calls.borrow(),
            3,
            "R74-P2-7: MUST NOT invoke any additional blocking verify_service_active call after final Serve inspection #6"
        );
        assert_eq!(
            env.tailscale_enable_calls.borrow().len(),
            0,
            "R74-P2-7: MUST make ZERO enable_tailscale_serve calls"
        );
    }

    // 2g. R74-P2-7 (credentials barrier with slow Serve inspection): Even when
    //     the final pre-enable Serve inspection blocks (>= 35ms), NO post-TS
    //     blocking PID probe reopens the pre-enable gap, AND a profile switch
    //     during the final pre-credentials PID probe (call #5) aborts without
    //     emitting stale remote credentials!
    {
        let mut env = FakeEnv::new();
        env.tailscale_id = Some(ts_id("node-orig", "orig.ts.net"));
        *env.tailscale_state.borrow_mut() = TailscaleServeState::Available;
        *env.slow_serve_inspect_pid_change.borrow_mut() =
            Some((6, std::time::Duration::from_millis(35), TEST_PID));
        *env.tailscale_id_on_service_active_call.borrow_mut() =
            Some((5, Some(ts_id("node-late-cred-switch", "late.ts.net"))));
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                tailscale: true,
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("Tailscale") || msg.contains("profile"),
            "R74-P2-7 (credentials barrier): late profile switch during final credentials PID probe must abort without emitting stale credentials, got: {msg}"
        );
        let out_str = String::from_utf8_lossy(&output);
        assert!(
            !out_str.contains("orig.ts.net") || !out_str.contains("Token:"),
            "R74-P2-7: must NOT print stale remote credentials after profile switch"
        );
    }

    // 2h. R75-P2-7: Replacing the owner token during the LAST Tailscale Serve
    //     inspection (call #6, AFTER the authenticated HTTP readiness check!)
    //     MUST fail the final non-blocking owner-token barrier and suppress
    //     all stale login links, QR codes, and owner tokens!
    {
        let mut env = FakeEnv::new();
        env.tailscale_id = Some(ts_id("node-orig", "orig.ts.net"));
        *env.tailscale_state.borrow_mut() = TailscaleServeState::Available;
        *env.replace_owner_token_on_serve_inspect_call.borrow_mut() = Some((
            6,
            Some("ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff".into()),
        ));
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let err = run_setup(
            &SetupOptions {
                yes: true,
                tailscale: true,
                print_token: true,
                ..Default::default()
            },
            &env,
            &mut input,
            &mut output,
            TTY,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("Owner token") && msg.contains("obsolete credentials"),
            "R75-P2-7: owner token rotation during final Serve inspection must abort, got: {msg}"
        );
        let out_str = String::from_utf8_lossy(&output);
        assert!(
            !out_str.contains(&env.token)
                && !out_str.contains("Admin link:")
                && !out_str.contains("App link:"),
            "R75-P2-7: stale credentials MUST be suppressed when owner token rotates:\n{out_str}"
        );
    }

    // 3. R70-P2-2: Owner provisioning preflight exercises create/mkdir/rename/
    //    unlink/rmdir cleanly without leaving probe artifacts behind, and fails
    //    closed when the token store directory forbids mutations even if the
    //    lock file already exists.
    {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("tok-preflight");
        std::fs::create_dir_all(&dir).unwrap();
        let tok_path = dir.join("tokens.json");
        std::fs::write(&tok_path, "{\"invites\":[]}\n").unwrap();
        crate::hub::auth::preflight_owner_provisioning_feasible_cancellable(
            &tok_path,
            std::time::Duration::from_secs(2),
            || false,
        )
        .unwrap();
        let leftover: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("preflight"))
            .collect();
        assert!(
            leftover.is_empty(),
            "R70-P2-2: preflight must leave zero probe files/dirs behind: {leftover:?}"
        );

        #[cfg(unix)]
        if unsafe { libc::geteuid() } != 0 {
            use std::os::unix::fs::PermissionsExt;
            // `.tokens.lock` already exists from the first preflight call above;
            // locking it succeeds even in a `0555` dir, so the directory probe
            // MUST catch that owner provisioning cannot mutate the directory.
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
            let err = crate::hub::auth::preflight_owner_provisioning_feasible_cancellable(
                &tok_path,
                std::time::Duration::from_secs(2),
                || false,
            )
            .unwrap_err();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            let msg = format!("{err:#}");
            assert!(
                msg.contains("not writable") || msg.contains("cannot"),
                "R70-P2-2: expected directory mutation preflight error, got: {msg}"
            );
        }
    }
}

#[test]
fn run_setup_resolves_and_preserves_configured_worker_profiles() {
    let worker_cfg: crate::hub::agents::WorkerAgentsConfig = toml::from_str(
        r#"
default_agent = "codex-fast"

[[agents]]
id = "codex-fast"
name = "Codex Fast"
command = "codex -m gpt-5.5"
"#,
    )
    .unwrap();

    // 1. Explicit `--default-agent codex-fast` resolves profile and saves canonical `profile:codex-fast`.
    let env = FakeEnv::new();
    *env.worker_agents_config.borrow_mut() = Some(worker_cfg.clone());
    let mut input = std::io::Cursor::new(Vec::<u8>::new());
    let mut output = Vec::new();
    let outcome = run_setup(
        &SetupOptions {
            default_agent: Some("codex-fast".into()),
            no_tailscale: true,
            yes: true,
            ..Default::default()
        },
        &env,
        &mut input,
        &mut output,
        TerminalCaps {
            stdin_tty: false,
            stdout_tty: false,
        },
    )
    .unwrap();
    assert_eq!(outcome.config.default_agent, "profile:codex-fast");

    // 2. Re-running `setup --yes` preserves saved `profile:codex-fast` instead of replacing with `agy`.
    let mut input2 = std::io::Cursor::new(Vec::<u8>::new());
    let mut output2 = Vec::new();
    let outcome2 = run_setup(
        &SetupOptions {
            no_tailscale: true,
            yes: true,
            ..Default::default()
        },
        &env,
        &mut input2,
        &mut output2,
        TerminalCaps {
            stdin_tty: false,
            stdout_tty: false,
        },
    )
    .unwrap();
    assert_eq!(outcome2.config.default_agent, "profile:codex-fast");
}
