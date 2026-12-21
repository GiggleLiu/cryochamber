//! Transactional rollback state machine for `cryohub setup`.
//!
//! Design invariant: `tailscale serve` has no compare-and-swap API, so
//! rollback NEVER automatically deletes a Tailscale Serve route (avoiding
//! concurrent-creation ownership races and shared-listener deletion). Whenever
//! any forwarding route survives — or exposure cannot be positively ruled out —
//! rollback preserves `public = true` in `cryohub.toml`, enforces `--public` on
//! the restored service, verifies live bearer authentication against the
//! effective restored binding, and prints shell-safe manual removal commands.

use crate::hub::config::HubConfig;
use crate::process::mutation_cancel;

use super::env::{ConfigFileState, SetupEnv};
use super::tailscale::{
    ForwardingRoute, TailscaleIdentity, TailscaleIdentityLookup, TailscaleServeInspection,
    TailscaleServeState,
};

/// Centralized recovery tracker for all mutations performed by `run_setup`.
pub(super) struct SetupRollback {
    pub(super) previous_config_state: Option<ConfigFileState>,
    pub(super) previous_config: HubConfig,
    /// Effective bind host/port of the pre-existing managed service after
    /// applying any unit/plist `--host` / `--port` overrides onto
    /// `previous_config`.
    pub(super) effective_prev_host: String,
    pub(super) effective_prev_port: u16,
    /// True when a pre-existing service snapshot could not have its effective
    /// bind host/port positively resolved (e.g. wrapper script, unknown flags,
    /// custom `XDG_CONFIG_HOME`, or unverified drop-ins).
    pub(super) effective_prev_uncertain: bool,
    pub(super) last_written_config_state: Option<ConfigFileState>,
    pub(super) external_config_observed: bool,
    pub(super) created_voice_state: Option<ConfigFileState>,
    /// Leftover hard-linked staging path + verified identity/bytes when voice
    /// config or host config publication succeeded but staging unlink failed
    /// (Round 37 P2-1).
    pub(super) leftover_voice_staging: Option<(std::path::PathBuf, ConfigFileState)>,
    pub(super) leftover_config_staging: Option<(std::path::PathBuf, ConfigFileState)>,
    pub(super) service_snapshot: Option<crate::service::ServiceSnapshot>,
    /// Verified `(path, FileIdentity)` of the unit/plist written by THIS
    /// transaction's `install_transactional`, so rollback never removes or
    /// disables a concurrently substituted unit file (P2-2).
    pub(super) created_service_receipt: Option<crate::service::ServiceInstallReceipt>,
    pub(super) service_touched: bool,
    /// Owner token obtained during setup so rollback can verify live bearer
    /// authentication on a restored active service before claiming it is live.
    pub(super) owner_token: Option<String>,
    /// Verified mutation receipt when setup newly created or populated an owner
    /// token in `cryohub-tokens.json`, allowing bounded checked rollback when
    /// service/exposure state proves rollback is safe (Round 54 P2-5).
    pub(super) owner_token_receipt: Option<crate::hub::auth::TokenMutationReceipt>,
    /// Descriptor-pinned ownership guard for empty chamber-root directories
    /// actually created by this setup run (Round 54 P2-5).
    pub(super) created_chamber_dirs: Option<crate::hub::config::OwnedDirGuard>,
    /// Every observed Tailscale Serve / Funnel / TCPForward / Service route
    /// that could forward traffic to the previous OR requested hub binding.
    pub(super) observed_forwarding_routes: Vec<ForwardingRoute>,
    /// Ports where a subsequent Tailscale inspection returned Conflict/Unknown
    /// without confirming an owned exclusive route, so historical routes on
    /// those ports never emit destructive `--https=<port> off` hints (P2-7).
    pub(super) unconfirmed_ports: std::collections::HashSet<String>,
    /// Verified (or partially proven via `/` PID+HMAC) external reverse-proxy origin.
    pub(super) verified_external_proxies: Vec<String>,
    /// True when Tailscale status or effective service binding could not be
    /// inspected reliably so continued forwarding exposure cannot be ruled out.
    pub(super) exposure_uncertain: bool,
    /// True once setup attempted `tailscale serve --bg`.
    pub(super) serve_attempted_by_us: bool,
    pub(super) no_tailscale: bool,
    pub(super) tailscale_identity: Option<TailscaleIdentity>,
    pub(super) target_host: String,
    pub(super) target_port: u16,
}

/// Merge an observed forwarding route by listener identity
/// `(scope, protocol, host, port, mount_path)`, OR-ing conservative safety
/// flags so a later shared-port or Funnel observation always upgrades an
/// earlier exclusive observation instead of producing conflicting instructions.
fn merge_forwarding_route(routes: &mut Vec<ForwardingRoute>, incoming: ForwardingRoute) {
    if let Some(existing) = routes.iter_mut().find(|r| {
        r.scope == incoming.scope
            && r.protocol == incoming.protocol
            && r.host == incoming.host
            && r.port == incoming.port
            && r.mount_path == incoming.mount_path
    }) {
        existing.shared_port |= incoming.shared_port;
        existing.shared_host_port |= incoming.shared_host_port;
        existing.foreign_host |= incoming.foreign_host;
        existing.funnel |= incoming.funnel;
        existing.exclusivity_unconfirmed |= incoming.exclusivity_unconfirmed;
    } else {
        routes.push(incoming);
    }
}

/// Cross-propagate shared-listener and unconfirmed-exclusivity flags across all
/// consolidated routes on the same `(scope, port)` when multiple distinct
/// hostnames or mount paths appear OR when any sibling already observed a
/// shared-host / shared-port / unconfirmed listener (P2-7).
fn consolidate_shared_listeners(routes: &mut [ForwardingRoute]) {
    let mut hosts_by_scope_port: std::collections::HashMap<
        (&super::tailscale::ForwardingScope, &str),
        std::collections::HashSet<&str>,
    > = std::collections::HashMap::new();
    let mut count_by_scope_port: std::collections::HashMap<
        (&super::tailscale::ForwardingScope, &str),
        usize,
    > = std::collections::HashMap::new();
    let mut flagged_shared_host: std::collections::HashSet<(
        super::tailscale::ForwardingScope,
        String,
    )> = std::collections::HashSet::new();
    let mut flagged_shared_port: std::collections::HashSet<(
        super::tailscale::ForwardingScope,
        String,
    )> = std::collections::HashSet::new();
    let mut flagged_unconfirmed: std::collections::HashSet<(
        super::tailscale::ForwardingScope,
        String,
    )> = std::collections::HashSet::new();
    for r in routes.iter() {
        hosts_by_scope_port
            .entry((&r.scope, r.port.as_str()))
            .or_default()
            .insert(r.host.as_str());
        *count_by_scope_port
            .entry((&r.scope, r.port.as_str()))
            .or_default() += 1;
        let key = (r.scope.clone(), r.port.clone());
        if r.shared_host_port {
            flagged_shared_host.insert(key.clone());
        }
        if r.shared_port {
            flagged_shared_port.insert(key.clone());
        }
        if r.exclusivity_unconfirmed {
            flagged_unconfirmed.insert(key);
        }
    }
    let multi_host: std::collections::HashSet<(super::tailscale::ForwardingScope, String)> =
        hosts_by_scope_port
            .into_iter()
            .filter(|(_, hs)| hs.len() > 1)
            .map(|((s, p), _)| (s.clone(), p.to_string()))
            .collect();
    let multi_mount: std::collections::HashSet<(super::tailscale::ForwardingScope, String)> =
        count_by_scope_port
            .into_iter()
            .filter(|(_, c)| *c > 1)
            .map(|((s, p), _)| (s.clone(), p.to_string()))
            .collect();
    for r in routes.iter_mut() {
        let key = (r.scope.clone(), r.port.clone());
        if multi_host.contains(&key) || flagged_shared_host.contains(&key) {
            r.shared_host_port = true;
            r.shared_port = true;
        } else if multi_mount.contains(&key) || flagged_shared_port.contains(&key) {
            r.shared_port = true;
        }
        if flagged_unconfirmed.contains(&key) {
            r.exclusivity_unconfirmed = true;
        }
    }
}

impl SetupRollback {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        previous_config_state: Option<ConfigFileState>,
        previous_config: HubConfig,
        effective_prev_host: String,
        effective_prev_port: u16,
        effective_prev_uncertain: bool,
        service_snapshot: Option<crate::service::ServiceSnapshot>,
        observed_forwarding_routes: Vec<ForwardingRoute>,
        preflight_tailscale_identity: Option<TailscaleIdentity>,
        exposure_uncertain: bool,
        no_tailscale: bool,
        target_host: String,
        target_port: u16,
    ) -> Self {
        let has_unassociated_routes =
            !observed_forwarding_routes.is_empty() && preflight_tailscale_identity.is_none();
        Self {
            previous_config_state,
            previous_config,
            effective_prev_host,
            effective_prev_port,
            effective_prev_uncertain,
            last_written_config_state: None,
            external_config_observed: false,
            created_voice_state: None,
            leftover_voice_staging: None,
            leftover_config_staging: None,
            service_snapshot,
            created_service_receipt: None,
            service_touched: false,
            owner_token: None,
            owner_token_receipt: None,
            created_chamber_dirs: None,
            observed_forwarding_routes,
            unconfirmed_ports: std::collections::HashSet::new(),
            verified_external_proxies: Vec::new(),
            exposure_uncertain: exposure_uncertain
                || effective_prev_uncertain
                || has_unassociated_routes,
            serve_attempted_by_us: false,
            no_tailscale,
            tailscale_identity: preflight_tailscale_identity,
            target_host,
            target_port,
        }
    }

    pub(super) fn record_inspection(&mut self, inspection: &TailscaleServeInspection) {
        for route in &inspection.forwarding_routes {
            merge_forwarding_route(&mut self.observed_forwarding_routes, route.clone());
        }
        if inspection.exposure_uncertain {
            self.exposure_uncertain = true;
        }
        if matches!(
            inspection.state,
            TailscaleServeState::Conflict(_) | TailscaleServeState::Unknown(_)
        ) {
            // Any historical route NOT affirmatively reconfirmed by this
            // Conflict/Unknown inspection loses exclusivity confirmation (P2-7).
            for existing in &mut self.observed_forwarding_routes {
                let reconfirmed_exclusive = inspection.forwarding_routes.iter().any(|r| {
                    r.scope == existing.scope
                        && r.protocol == existing.protocol
                        && r.host == existing.host
                        && r.port == existing.port
                        && r.mount_path == existing.mount_path
                        && !r.shared_host_port
                        && !r.foreign_host
                        && !r.exclusivity_unconfirmed
                });
                if !reconfirmed_exclusive {
                    existing.exclusivity_unconfirmed = true;
                    self.unconfirmed_ports.insert(existing.port.clone());
                }
            }
            if inspection.forwarding_routes.is_empty() {
                self.unconfirmed_ports.insert("443".to_string());
            }
        }
    }

    pub(super) fn invalidate_historical_exclusivity(&mut self) {
        self.exposure_uncertain = true;
        for existing in &mut self.observed_forwarding_routes {
            existing.exclusivity_unconfirmed = true;
            self.unconfirmed_ports.insert(existing.port.clone());
        }
    }

    pub(super) fn record_external_proxy(&mut self, url: &str) {
        if !self.verified_external_proxies.iter().any(|u| u == url) {
            self.verified_external_proxies.push(url.to_string());
        }
    }

    /// Distinct `(host, port)` bindings that a restored pre-existing service or
    /// config could listen on (always includes effective snapshot binding plus
    /// `previous_config` binding if they differ).
    pub(super) fn previous_bindings(&self) -> Vec<(&str, u16)> {
        let mut bindings = vec![(self.effective_prev_host.as_str(), self.effective_prev_port)];
        let cfg_bind = (
            self.previous_config.host.as_str(),
            self.previous_config.port,
        );
        if !bindings.contains(&cfg_bind) {
            bindings.push(cfg_bind);
        }
        bindings
    }

    fn describe_exposure_and_removal(
        &self,
        extra_routes: &[ForwardingRoute],
        serve_443_attempted_unconfirmed: bool,
        force_all_unconfirmed: bool,
        extra_unconfirmed_ports: &std::collections::HashSet<String>,
    ) -> (String, String) {
        let mut all_routes: Vec<ForwardingRoute> = Vec::new();
        for r in &self.observed_forwarding_routes {
            merge_forwarding_route(&mut all_routes, r.clone());
        }
        for r in extra_routes {
            merge_forwarding_route(&mut all_routes, r.clone());
        }
        for r in &mut all_routes {
            if force_all_unconfirmed
                || self.unconfirmed_ports.contains(&r.port)
                || extra_unconfirmed_ports.contains(&r.port)
            {
                r.exclusivity_unconfirmed = true;
            }
        }
        consolidate_shared_listeners(&mut all_routes);
        all_routes.sort();

        let mut exposure_parts = Vec::new();
        let mut action_parts = Vec::new();

        if !all_routes.is_empty() {
            let labels: Vec<String> = all_routes.iter().map(|r| r.display_label()).collect();
            let cmds: Vec<String> = all_routes.iter().map(|r| r.removal_hint()).collect();
            exposure_parts.push(format!(
                "Tailscale forwarding route(s) ({}) were preserved",
                labels.join(", ")
            ));
            action_parts.push(format!(
                "inspect `tailscale serve status` and remove every forwarding route ({})",
                cmds.join(", ")
            ));
        }
        if serve_443_attempted_unconfirmed {
            exposure_parts.push("Tailscale Serve on :443 may still be active".to_string());
            if action_parts.is_empty() {
                action_parts.push(
                    "inspect `tailscale serve status` and remove any unintended Cryohub route manually (do not remove port 443 if it belongs to or is shared with another service)"
                        .to_string(),
                );
            }
        }
        if !self.verified_external_proxies.is_empty() {
            exposure_parts.push(format!(
                "external reverse proxy origin(s) ({}) forward to this hub",
                self.verified_external_proxies.join(", ")
            ));
            action_parts.push(format!(
                "disable reverse-proxy forwarding for {}",
                self.verified_external_proxies.join(", ")
            ));
        }
        if self.effective_prev_uncertain && exposure_parts.is_empty() {
            exposure_parts.push(
                "previous OS service bind address could not be verified from snapshot".to_string(),
            );
            action_parts.push(
                "inspect your service definition and `tailscale serve status` to confirm no route forwards to the hub"
                    .to_string(),
            );
        }
        if exposure_parts.is_empty() {
            exposure_parts.push("remote forwarding state could not be verified".to_string());
            action_parts.push(
                "inspect `tailscale serve status` first and remove any forwarding route"
                    .to_string(),
            );
        }

        (exposure_parts.join("; "), action_parts.join("; and "))
    }

    pub(super) fn apply(&mut self, env: &dyn SetupEnv) -> Vec<String> {
        let _suppress_cancel = mutation_cancel::RollbackCancelSuppressGuard::enter();
        let mut notes = Vec::new();

        // Inspect exact on-disk `cryohub.toml` FIRST (before making the final
        // exposure decision!) so concurrent edits that change host/port/public
        // are NEVER missed when deciding whether open-mode restoration is safe.
        let expected_disk_state = self
            .last_written_config_state
            .as_ref()
            .or(self.previous_config_state.as_ref());
        let current_disk_res = env.read_config_state();
        let mut config_modified_externally = self.external_config_observed
            || match &current_disk_res {
                Ok(cur) => cur.as_ref() != expected_disk_state,
                Err(_) => true,
            };
        let initial_disk_snapshot: Option<Option<ConfigFileState>> = match &current_disk_res {
            Ok(state) => Some(state.clone()),
            Err(_) => None,
        };

        let mut effective_restore_host = self.effective_prev_host.clone();
        let mut effective_restore_port = self.effective_prev_port;
        let mut effective_restore_uncertain = self.effective_prev_uncertain;
        let mut restore_bindings: Vec<(String, u16)> = self
            .previous_bindings()
            .into_iter()
            .map(|(h, p)| (h.to_string(), p))
            .collect();
        let mut restored_config_could_be_open = !self.previous_config.public;

        if config_modified_externally {
            match &current_disk_res {
                Ok(Some(state)) => {
                    match std::str::from_utf8(&state.bytes)
                        .ok()
                        .and_then(|t| toml::from_str::<HubConfig>(t).ok())
                    {
                        Some(disk_cfg) => {
                            if !disk_cfg.public {
                                restored_config_could_be_open = true;
                            }
                            let (eff_h, eff_p) = match self.service_snapshot.as_ref() {
                                None => (disk_cfg.host.clone(), disk_cfg.port),
                                Some(snap) => match snap.effective_bind_overrides() {
                                    Some((host_ov, port_ov)) => (
                                        host_ov.unwrap_or_else(|| disk_cfg.host.clone()),
                                        port_ov.unwrap_or(disk_cfg.port),
                                    ),
                                    None => {
                                        effective_restore_uncertain = true;
                                        (disk_cfg.host.clone(), disk_cfg.port)
                                    }
                                },
                            };
                            effective_restore_host = eff_h.clone();
                            effective_restore_port = eff_p;
                            if !restore_bindings.contains(&(eff_h.clone(), eff_p)) {
                                restore_bindings.push((eff_h, eff_p));
                            }
                            let raw_bind = (disk_cfg.host, disk_cfg.port);
                            if !restore_bindings.contains(&raw_bind) {
                                restore_bindings.push(raw_bind);
                            }
                        }
                        None => {
                            effective_restore_uncertain = true;
                            restored_config_could_be_open = true;
                            notes.push(
                                "concurrently modified cryohub.toml could not be parsed; refusing open-mode service restoration"
                                    .to_string(),
                            );
                        }
                    }
                }
                Ok(None) => {
                    // Concurrent external deletion: although HubConfig::default()
                    // sets `public = true`, the file was removed concurrently and
                    // could be replaced with an open config. Fail closed (`effective_restore_uncertain = true`)
                    // so rollback unconditionally forces `--public` on service restoration (P1-2).
                    let def = HubConfig::default();
                    effective_restore_uncertain = true;
                    restored_config_could_be_open = true;
                    let (eff_h, eff_p) = match self.service_snapshot.as_ref() {
                        None => (def.host.clone(), def.port),
                        Some(snap) => match snap.effective_bind_overrides() {
                            Some((host_ov, port_ov)) => (
                                host_ov.unwrap_or_else(|| def.host.clone()),
                                port_ov.unwrap_or(def.port),
                            ),
                            None => (def.host.clone(), def.port),
                        },
                    };
                    effective_restore_host = eff_h.clone();
                    effective_restore_port = eff_p;
                    if !restore_bindings.contains(&(eff_h.clone(), eff_p)) {
                        restore_bindings.push((eff_h, eff_p));
                    }
                }
                Err(_) => {
                    effective_restore_uncertain = true;
                    restored_config_could_be_open = true;
                    notes.push(
                        "could not read cryohub.toml during rollback; refusing open-mode service restoration"
                            .to_string(),
                    );
                }
            }
        }

        // Track continued remote exposure independently of route usability or
        // ownership: preserve all Serve routes (never issuing automatic `:443
        // off`, which has no compare-and-swap against concurrent operators or
        // shared listeners) while enforcing bearer auth on any restored service.
        let mut exposure_survives = !self.observed_forwarding_routes.is_empty()
            || !self.verified_external_proxies.is_empty()
            || self.exposure_uncertain
            || effective_restore_uncertain;
        let mut serve_443_unconfirmed = false;
        let mut serve_identity_uncertain = self.exposure_uncertain || effective_restore_uncertain;
        let mut active_ts_id = self.tailscale_identity.clone();
        let mut extra_routes: Vec<ForwardingRoute> = Vec::new();
        let mut extra_unconfirmed_ports: std::collections::HashSet<String> =
            std::collections::HashSet::new();

        fn merge_all_routes(dst: &mut Vec<ForwardingRoute>, routes: Vec<ForwardingRoute>) {
            for r in routes {
                merge_forwarding_route(dst, r);
            }
        }

        fn route_matches_identity(a: &ForwardingRoute, b: &ForwardingRoute) -> bool {
            a.scope == b.scope
                && a.protocol == b.protocol
                && a.host == b.host
                && a.port == b.port
                && a.mount_path == b.mount_path
        }

        fn process_rollback_inspection(
            insp: TailscaleServeInspection,
            historical_routes: &[ForwardingRoute],
            extra_routes: &mut Vec<ForwardingRoute>,
            extra_unconfirmed_ports: &mut std::collections::HashSet<String>,
            serve_identity_uncertain: &mut bool,
        ) -> bool {
            let has_route_or_uncertain = !matches!(insp.state, TailscaleServeState::Available)
                || !insp.forwarding_routes.is_empty()
                || insp.exposure_uncertain;
            if insp.exposure_uncertain || matches!(insp.state, TailscaleServeState::Unknown(_)) {
                *serve_identity_uncertain = true;
            }
            if matches!(
                insp.state,
                TailscaleServeState::Conflict(_) | TailscaleServeState::Unknown(_)
            ) {
                // Per-inspection invalidation (never allowing an earlier read's
                // exclusive confirmation to mask a later Conflict/Unknown read!).
                for existing in historical_routes.iter().chain(extra_routes.iter()) {
                    let reconfirmed_exclusive = insp.forwarding_routes.iter().any(|live| {
                        route_matches_identity(live, existing)
                            && !live.shared_host_port
                            && !live.foreign_host
                            && !live.exclusivity_unconfirmed
                    });
                    if !reconfirmed_exclusive {
                        extra_unconfirmed_ports.insert(existing.port.clone());
                    }
                }
                if insp.forwarding_routes.is_empty() {
                    extra_unconfirmed_ports.insert("443".to_string());
                }
            }
            merge_all_routes(extra_routes, insp.forwarding_routes);
            has_route_or_uncertain
        }

        fn collect_confirmed_exclusive_routes(
            insp: &TailscaleServeInspection,
            out: &mut Vec<ForwardingRoute>,
        ) {
            if insp.exposure_uncertain || matches!(insp.state, TailscaleServeState::Unknown(_)) {
                return;
            }
            for live in &insp.forwarding_routes {
                if !live.shared_host_port && !live.foreign_host && !live.exclusivity_unconfirmed {
                    out.push(live.clone());
                }
            }
        }

        if self.serve_attempted_by_us {
            // `tailscale serve --bg` was attempted: NEVER delete `:443`
            // automatically because another operator may have created or shared
            // it concurrently. Only conclude no route was created if Tailscale
            // positively confirms `Available` with zero forwarding routes across
            // the target AND all effective restored bindings.
            match (&self.tailscale_identity, env.tailscale_identity_checked()) {
                (Some(expected_id), TailscaleIdentityLookup::Available(current_id))
                    if current_id == *expected_id =>
                {
                    let mut freshly_confirmed: Vec<ForwardingRoute> = Vec::new();
                    let target_insp = env.tailscale_serve_inspection(
                        &expected_id.dns_name,
                        &self.target_host,
                        self.target_port,
                    );
                    collect_confirmed_exclusive_routes(&target_insp, &mut freshly_confirmed);
                    let mut route_or_uncertain = process_rollback_inspection(
                        target_insp,
                        &self.observed_forwarding_routes,
                        &mut extra_routes,
                        &mut extra_unconfirmed_ports,
                        &mut serve_identity_uncertain,
                    );

                    for (prev_h, prev_p) in &restore_bindings {
                        if *prev_h == self.target_host && *prev_p == self.target_port {
                            continue;
                        }
                        let prev_insp =
                            env.tailscale_serve_inspection(&expected_id.dns_name, prev_h, *prev_p);
                        collect_confirmed_exclusive_routes(&prev_insp, &mut freshly_confirmed);
                        if process_rollback_inspection(
                            prev_insp,
                            &self.observed_forwarding_routes,
                            &mut extra_routes,
                            &mut extra_unconfirmed_ports,
                            &mut serve_identity_uncertain,
                        ) {
                            route_or_uncertain = true;
                        }
                    }
                    for hist in &self.observed_forwarding_routes {
                        if !freshly_confirmed
                            .iter()
                            .any(|live| route_matches_identity(live, hist))
                        {
                            extra_unconfirmed_ports.insert(hist.port.clone());
                        }
                    }

                    // Recheck Tailscale profile identity AFTER all Serve
                    // inspections so a profile switch occurring during blocking
                    // `tailscale serve status --json` calls cannot mask the
                    // original profile's exposure state (Round 30 P2-8).
                    match env.tailscale_identity_checked() {
                        TailscaleIdentityLookup::Available(post_id) if post_id == *expected_id => {}
                        _ => {
                            exposure_survives = true;
                            serve_identity_uncertain = true;
                            notes.push(
                                "Tailscale profile changed or became unavailable during final Serve rollback inspection; cannot confirm original profile's exposure state, so retaining bearer authentication"
                                    .to_string(),
                            );
                        }
                    }

                    if route_or_uncertain {
                        exposure_survives = true;
                        if extra_routes.is_empty() && self.observed_forwarding_routes.is_empty() {
                            serve_443_unconfirmed = true;
                        }
                        notes.push(format!(
                            "preserved Tailscale Serve route after attempted activation on {} \
                             rather than deleting it automatically (inspect `tailscale serve status` \
                             and remove manually if unintended)",
                            expected_id.dns_name
                        ));
                    }
                }
                _ => {
                    exposure_survives = true;
                    serve_identity_uncertain = true;
                    notes.push(
                        "Tailscale profile changed or became unavailable after attempted Serve activation; could not verify clean state"
                            .to_string(),
                    );
                }
            }
        } else if !self.observed_forwarding_routes.is_empty() && !self.no_tailscale {
            // Historical routes were observed prior to abort: verify BOTH that
            // the active Tailscale profile STILL matches `tailscale_identity`
            // AND freshly re-inspect live listener state before allowing
            // whole-port removal guidance (P2-5). Any historical route not
            // affirmatively reconfirmed as exclusive right now is downgraded
            // to inspection-only guidance.
            if !serve_identity_uncertain {
                match (&self.tailscale_identity, env.tailscale_identity_checked()) {
                    (Some(expected_id), TailscaleIdentityLookup::Available(ref current_id))
                        if current_id == expected_id =>
                    {
                        let mut inspect_bindings = restore_bindings.clone();
                        let target_bind = (self.target_host.clone(), self.target_port);
                        if !inspect_bindings.contains(&target_bind) {
                            inspect_bindings.push(target_bind);
                        }
                        let mut freshly_confirmed: Vec<ForwardingRoute> = Vec::new();
                        for (bh, bp) in &inspect_bindings {
                            let insp =
                                env.tailscale_serve_inspection(&expected_id.dns_name, bh, *bp);
                            collect_confirmed_exclusive_routes(&insp, &mut freshly_confirmed);
                            let _ = process_rollback_inspection(
                                insp,
                                &self.observed_forwarding_routes,
                                &mut extra_routes,
                                &mut extra_unconfirmed_ports,
                                &mut serve_identity_uncertain,
                            );
                        }
                        for hist in &self.observed_forwarding_routes {
                            if !freshly_confirmed
                                .iter()
                                .any(|live| route_matches_identity(live, hist))
                            {
                                extra_unconfirmed_ports.insert(hist.port.clone());
                            }
                        }
                        if !matches!(
                            env.tailscale_identity_checked(),
                            TailscaleIdentityLookup::Available(ref post_id) if post_id == expected_id
                        ) {
                            serve_identity_uncertain = true;
                        }
                    }
                    _ => {
                        serve_identity_uncertain = true;
                    }
                }
            }
        } else if !exposure_survives && restored_config_could_be_open && !self.no_tailscale {
            // Before restoring open mode (`public = false`), re-verify fresh
            // Tailscale exposure against EVERY effective restored binding
            // (including any concurrent on-disk `cryohub.toml` edits!).
            match env.tailscale_identity_checked() {
                TailscaleIdentityLookup::Unavailable => {
                    if active_ts_id.is_some() {
                        exposure_survives = true;
                        serve_identity_uncertain = true;
                        notes.push(
                            "Tailscale became unavailable after an earlier Tailscale identity was observed; cannot confirm original exposure state before restoring open mode, so retaining bearer authentication"
                                .to_string(),
                        );
                    }
                }
                TailscaleIdentityLookup::Uncertain(reason) => {
                    exposure_survives = true;
                    serve_identity_uncertain = true;
                    notes.push(format!(
                        "could not verify Tailscale status before restoring open mode ({reason}); retaining bearer authentication"
                    ));
                }
                TailscaleIdentityLookup::Available(ts_id) => {
                    if active_ts_id.as_ref().is_some_and(|exp| exp != &ts_id) {
                        exposure_survives = true;
                        serve_identity_uncertain = true;
                        notes.push(
                            "active Tailscale profile changed before restoring open mode; cannot confirm original profile's exposure state, so retaining bearer authentication"
                                .to_string(),
                        );
                    } else {
                        active_ts_id = Some(ts_id.clone());
                    }
                    for (prev_h, prev_p) in &restore_bindings {
                        let prev_insp =
                            env.tailscale_serve_inspection(&ts_id.dns_name, prev_h, *prev_p);
                        if !prev_insp.forwarding_routes.is_empty() || prev_insp.exposure_uncertain {
                            exposure_survives = true;
                        }
                        let _ = process_rollback_inspection(
                            prev_insp,
                            &self.observed_forwarding_routes,
                            &mut extra_routes,
                            &mut extra_unconfirmed_ports,
                            &mut serve_identity_uncertain,
                        );
                    }
                    // ALWAYS recheck Tailscale profile identity AFTER the Serve
                    // inspections (even when forwarding was discovered!) so a
                    // profile switch mid-inspection neither permits open-mode
                    // restoration nor emits whole-port removal guidance for a
                    // different profile (Round 30 P2-8, Round 31 P2-6).
                    match env.tailscale_identity_checked() {
                        TailscaleIdentityLookup::Available(post_id) if post_id == ts_id => {}
                        _ => {
                            exposure_survives = true;
                            serve_identity_uncertain = true;
                            notes.push(
                                "Tailscale profile changed or became unavailable during final open-mode rollback inspection; cannot confirm original profile's exposure state, so retaining bearer authentication"
                                    .to_string(),
                            );
                        }
                    }
                }
            }
        }

        // Remove a voice config created by THIS transaction BEFORE the final
        // `cryohub.toml` revalidation so no voice-cleanup delay sits between
        // config revalidation and actual config write/activation (P1-3).
        if let Some(ref created_voice_state) = self.created_voice_state {
            match env.remove_voice_config_checked(created_voice_state) {
                Ok(true) => {}
                Ok(false) => notes.push(
                    "cryohub-voice.toml changed concurrently; left it untouched during rollback"
                        .to_string(),
                ),
                Err(e) if crate::persistence::is_file_identity_mismatch(&e) => notes.push(format!(
                    "cryohub-voice.toml changed concurrently; left it untouched during rollback ({e:#})"
                )),
                Err(e) => notes.push(format!(
                    "could not remove newly created voice config: {e:#}"
                )),
            }
        }
        if let Some((ref staging_path, ref expected_state)) = self.leftover_voice_staging {
            match env.remove_staging_file_checked(
                staging_path,
                "cryohub-voice.toml staging file",
                expected_state,
            ) {
                Ok(_) => {}
                Err(e) if crate::persistence::is_file_identity_mismatch(&e) => notes.push(format!(
                    "voice config staging file {} changed concurrently; left it untouched during rollback ({e:#})",
                    staging_path.display()
                )),
                Err(e) => notes.push(format!(
                    "could not remove voice config staging file {}: {e:#}",
                    staging_path.display()
                )),
            }
        }
        if let Some((ref staging_path, ref expected_state)) = self.leftover_config_staging {
            match env.remove_staging_file_checked(
                staging_path,
                "cryohub.toml staging file",
                expected_state,
            ) {
                Ok(_) => {}
                Err(e) if crate::persistence::is_file_identity_mismatch(&e) => notes.push(format!(
                    "cryohub.toml staging file {} changed concurrently; left it untouched during rollback ({e:#})",
                    staging_path.display()
                )),
                Err(e) => notes.push(format!(
                    "could not remove cryohub.toml staging file {}: {e:#}",
                    staging_path.display()
                )),
            }
        }

        // Revalidate on-disk `cryohub.toml` IMMEDIATELY before any config write
        // or service restoration so a concurrent edit arriving during Tailscale
        // probes or voice cleanup invalidates any open-mode decision, preserves
        // the latest file, probes any newly introduced binding, and forces
        // bearer auth (P1-3).
        let final_disk_res = env.read_config_state();
        let disk_changed_during_rollback = match (&initial_disk_snapshot, &final_disk_res) {
            (Some(before), Ok(after)) => before != after,
            _ => true,
        };
        if disk_changed_during_rollback {
            config_modified_externally = true;
            effective_restore_uncertain = true;
            exposure_survives = true;
            notes.push(
                "cryohub.toml changed while rollback was checking exposure; preserving latest file on disk and refusing open-mode service restoration"
                    .to_string(),
            );
            if let Ok(Some(ref new_state)) = final_disk_res {
                if let Some(new_cfg) = std::str::from_utf8(&new_state.bytes)
                    .ok()
                    .and_then(|t| toml::from_str::<HubConfig>(t).ok())
                {
                    let new_bind = match self.service_snapshot.as_ref() {
                        None => (new_cfg.host.clone(), new_cfg.port),
                        Some(snap) => match snap.effective_bind_overrides() {
                            Some((host_ov, port_ov)) => (
                                host_ov.unwrap_or_else(|| new_cfg.host.clone()),
                                port_ov.unwrap_or(new_cfg.port),
                            ),
                            None => (new_cfg.host.clone(), new_cfg.port),
                        },
                    };
                    effective_restore_host = new_bind.0.clone();
                    effective_restore_port = new_bind.1;
                    if !self.no_tailscale && !restore_bindings.contains(&new_bind) {
                        match env.tailscale_identity_checked() {
                            TailscaleIdentityLookup::Available(ts_id) => {
                                if active_ts_id.as_ref().is_some_and(|exp| exp != &ts_id) {
                                    serve_identity_uncertain = true;
                                }
                                let new_insp = env.tailscale_serve_inspection(
                                    &ts_id.dns_name,
                                    &new_bind.0,
                                    new_bind.1,
                                );
                                let _ = process_rollback_inspection(
                                    new_insp,
                                    &self.observed_forwarding_routes,
                                    &mut extra_routes,
                                    &mut extra_unconfirmed_ports,
                                    &mut serve_identity_uncertain,
                                );
                                // Recheck identity after inspecting newly discovered
                                // restoration binding (Round 31 P2-6).
                                if !matches!(
                                    env.tailscale_identity_checked(),
                                    TailscaleIdentityLookup::Available(ref post_id) if post_id == &ts_id
                                ) {
                                    serve_identity_uncertain = true;
                                }
                            }
                            TailscaleIdentityLookup::Uncertain(_) => {
                                serve_identity_uncertain = true;
                            }
                            TailscaleIdentityLookup::Unavailable => {
                                if active_ts_id.is_some() {
                                    serve_identity_uncertain = true;
                                }
                            }
                        }
                    }
                }
            }
        }

        // Open-mode restoration path: revalidate configuration bytes at BOTH
        // the write boundary (above) AND immediately before service activation.
        // Any write/remove failure or unexpected byte change escalates into the
        // authenticated (`exposure_survives = true`) restoration / containment
        // path below so `restore_service(..., false)` is NEVER invoked on an
        // unconfirmed or failed open-mode configuration (P1-3).
        let mut active_last_written = self.last_written_config_state.clone();
        if !exposure_survives {
            let mut expected_active_config_state: Option<ConfigFileState> =
                initial_disk_snapshot.clone().flatten();
            if let Some(ref last_written) = active_last_written.clone() {
                if config_modified_externally {
                    notes.push(
                        "cryohub.toml changed concurrently; skipped restoring earlier config snapshot"
                            .to_string(),
                    );
                } else if let Some(ref orig_state) = self.previous_config_state {
                    match env.write_config_bytes_checked(&orig_state.bytes, Some(last_written)) {
                        Ok(restored_state) => {
                            active_last_written = Some(restored_state.clone());
                            expected_active_config_state = Some(restored_state);
                        }
                        Err(e) => {
                            if let Some(pm) = crate::persistence::partial_publish_mismatch(&e) {
                                if pm.published_cleanly_before_finalization_failure {
                                    if let Some(ref bytes) = pm.staged_bytes {
                                        let st = ConfigFileState {
                                            bytes: bytes.clone(),
                                            file_id: pm.staged_still_at_dest,
                                            file_mode: None,
                                        };
                                        if let Some(ref staging_path) = pm.leftover_staging_path {
                                            if let Err(se) = env.remove_staging_file_checked(
                                                staging_path,
                                                "cryohub.toml staging file",
                                                &st,
                                            ) {
                                                notes.push(format!(
                                                    "could not remove cryohub.toml staging file {}: {se:#}",
                                                    staging_path.display()
                                                ));
                                            }
                                        }
                                        active_last_written = Some(st);
                                    } else {
                                        config_modified_externally = true;
                                    }
                                } else {
                                    config_modified_externally = true;
                                }
                            } else if crate::persistence::is_file_identity_mismatch(&e) {
                                config_modified_externally = true;
                            }
                            notes.push(format!(
                                "could not restore previous cryohub.toml ({e:#}); enforcing bearer authentication on restored service"
                            ));
                            effective_restore_uncertain = true;
                            exposure_survives = true;
                        }
                    }
                } else {
                    match env.remove_config_checked(last_written) {
                        Ok(_) => {
                            active_last_written = None;
                            expected_active_config_state = None;
                        }
                        Err(e) => {
                            if crate::persistence::is_post_removal_finalization_error(&e) {
                                active_last_written = None;
                                expected_active_config_state = None;
                            } else if crate::persistence::is_file_identity_mismatch(&e)
                                || crate::persistence::partial_publish_mismatch(&e).is_some()
                            {
                                config_modified_externally = true;
                            }
                            notes.push(format!(
                                "could not remove newly created cryohub.toml ({e:#}); enforcing bearer authentication on restored service"
                            ));
                            effective_restore_uncertain = true;
                            exposure_survives = true;
                        }
                    }
                }
            }

            if !exposure_survives && self.service_touched {
                let pre_activate_disk = env.read_config_state();
                let pre_activate_matches = matches!(
                    &pre_activate_disk,
                    Ok(cur) if cur.as_ref() == expected_active_config_state.as_ref()
                );
                if !pre_activate_matches {
                    config_modified_externally = true;
                    effective_restore_uncertain = true;
                    exposure_survives = true;
                    notes.push(
                        "cryohub.toml changed or could not be verified immediately before service activation; preserving latest file and forcing authenticated restoration"
                            .to_string(),
                    );
                } else {
                    let raw_cfg_path = env.config_path();
                    let cfg_path = if raw_cfg_path.is_absolute() {
                        raw_cfg_path
                    } else if let Ok(cwd) = std::env::current_dir() {
                        cwd.join(&raw_cfg_path)
                    } else {
                        raw_cfg_path
                    };
                    let open_cfg_expect = crate::service::OpenRestoreConfigExpectation {
                        path: &cfg_path,
                        expected_bytes: expected_active_config_state
                            .as_ref()
                            .map(|s| s.bytes.as_slice()),
                    };
                    // When restoring a pre-existing service snapshot, roll back
                    // any newly minted owner token BEFORE reactivating the
                    // prior service so an active public hub's startup auth
                    // initialization cannot be clobbered after restart (Round
                    // 52 P2-3, Round 54 P2-5).
                    if self.service_snapshot.is_some() {
                        if let Some(ref receipt) = self.owner_token_receipt {
                            if let Err(e) = env.rollback_owner_token(receipt) {
                                notes.push(format!(
                                    "could not roll back newly minted owner token before service restoration: {e:#}"
                                ));
                            }
                        }
                    }
                    match env.restore_service(
                        self.service_snapshot.as_ref(),
                        self.created_service_receipt.as_ref(),
                        false,
                        Some(&open_cfg_expect),
                    ) {
                        Ok(outcome) => {
                            if self.service_snapshot.is_none()
                                && outcome == crate::service::ServiceRestoreOutcome::Removed
                            {
                                if let Some(ref receipt) = self.owner_token_receipt {
                                    if let Err(e) = env.rollback_owner_token(receipt) {
                                        notes.push(format!(
                                            "could not roll back newly minted owner token: {e:#}"
                                        ));
                                    }
                                }
                            }
                            if matches!(
                                outcome,
                                crate::service::ServiceRestoreOutcome::Removed
                                    | crate::service::ServiceRestoreOutcome::RestoredInactive
                                    | crate::service::ServiceRestoreOutcome::RestoredUnloadedToPreserveInactivity
                            ) {
                                if let Some(ref mut dirs) = self.created_chamber_dirs {
                                    if let Err(e) = dirs.rollback() {
                                        notes.push(format!(
                                            "could not roll back newly created chamber directory cleanly: {e:#}"
                                        ));
                                    }
                                }
                            }
                            if outcome
                                == crate::service::ServiceRestoreOutcome::RestoredUnloadedToPreserveInactivity
                            {
                                notes.push(
                                    "degraded rollback: restored previous Cryohub plist on disk and left it \
                                     unloaded to preserve its prior stopped state (reloading an auto-starting plist would reactivate it)"
                                        .to_string(),
                                );
                            }
                        }
                        Err(e) => {
                            notes
                                .push(format!("could not restore previous Cryohub service: {e:#}"));
                        }
                    }
                    return notes;
                }
            } else if !exposure_survives {
                // Service was not touched and no forwarding exposure survives:
                // safely roll back any newly minted owner token and empty
                // chamber-root directories created by this setup run (Round 54 P2-5).
                if let Some(ref receipt) = self.owner_token_receipt {
                    if let Err(e) = env.rollback_owner_token(receipt) {
                        notes.push(format!(
                            "could not roll back newly minted owner token: {e:#}"
                        ));
                    }
                }
                if let Some(ref mut dirs) = self.created_chamber_dirs {
                    if let Err(e) = dirs.rollback() {
                        notes.push(format!(
                            "could not roll back newly created chamber directory cleanly: {e:#}"
                        ));
                    }
                }
                return notes;
            }
        }

        // Whenever remote forwarding exposure may survive (or open-mode config
        // restoration/revalidation failed), retain a safe `public = true`
        // config (never deleting cryohub.toml), enforce `force_public = true`
        // on any restored service, AND verify live authenticated readiness
        // against the EFFECTIVE restored binding!
        if exposure_survives {
            let mut safe_cfg = self.previous_config.clone();
            safe_cfg.public = true;
            let mut config_persisted_public = false;
            if let Some(ref last_written) = active_last_written {
                let mut cleanup_config_staging_on_err = |err: &anyhow::Error| {
                    if let Some(pm) = crate::persistence::partial_publish_mismatch(err) {
                        if pm.published_cleanly_before_finalization_failure {
                            if let (Some(ref staging_path), Some(ref bytes)) =
                                (&pm.leftover_staging_path, &pm.staged_bytes)
                            {
                                let st = ConfigFileState {
                                    bytes: bytes.clone(),
                                    file_id: pm.staged_still_at_dest,
                                    file_mode: None,
                                };
                                if let Err(se) = env.remove_staging_file_checked(
                                    staging_path,
                                    "cryohub.toml staging file",
                                    &st,
                                ) {
                                    notes.push(format!(
                                        "could not remove cryohub.toml staging file {}: {se:#}",
                                        staging_path.display()
                                    ));
                                }
                            }
                        }
                    }
                };
                if config_modified_externally {
                    notes.push(
                        "cryohub.toml changed concurrently; skipped overwriting it during rollback"
                            .to_string(),
                    );
                } else if self.previous_config.public {
                    if let Some(ref orig_state) = self.previous_config_state {
                        match env.write_config_bytes_checked(&orig_state.bytes, Some(last_written))
                        {
                            Ok(_) => config_persisted_public = true,
                            Err(e) => {
                                cleanup_config_staging_on_err(&e);
                                notes.push(format!(
                                    "could not restore previous public=true config: {e:#}"
                                ));
                            }
                        }
                    } else {
                        match env.save_config_checked(&safe_cfg, Some(last_written)) {
                            Ok(_) => config_persisted_public = true,
                            Err(e) => {
                                cleanup_config_staging_on_err(&e);
                                notes.push(format!(
                                    "could not persist safe public=true config: {e:#}"
                                ));
                            }
                        }
                    }
                } else {
                    match env.save_config_checked(&safe_cfg, Some(last_written)) {
                        Ok(_) => config_persisted_public = true,
                        Err(e) => {
                            cleanup_config_staging_on_err(&e);
                            notes.push(format!("could not persist safe public=true config: {e:#}"));
                        }
                    }
                }
            } else if !config_modified_externally && self.previous_config.public {
                config_persisted_public = true;
            }

            let mut restore_outcome: Option<crate::service::ServiceRestoreOutcome> = None;
            let mut live_auth_verified = false;
            let mut live_verify_err: Option<String> = None;
            let mut service_restore_failed = false;
            if self.service_touched {
                let restore_started = std::time::Instant::now();
                let restore_res = env.restore_service(
                    self.service_snapshot.as_ref(),
                    self.created_service_receipt.as_ref(),
                    true,
                    None,
                );
                match restore_res {
                    Ok(outcome) => {
                        restore_outcome = Some(outcome);
                        if outcome == crate::service::ServiceRestoreOutcome::RestoredActive {
                            if effective_restore_uncertain {
                                live_verify_err = Some(
                                    "restored service bind address could not be resolved from snapshot/config"
                                        .into(),
                                );
                            } else if let Some(ref tok) = self.owner_token {
                                match env.verify_service_active() {
                                    Ok(pid) => match env.verify_hub_ready(
                                        &effective_restore_host,
                                        effective_restore_port,
                                        tok,
                                        None,
                                        Some(pid),
                                    ) {
                                        Ok(_) => live_auth_verified = true,
                                        Err(e) => live_verify_err = Some(format!("{e:#}")),
                                    },
                                    Err(e) => live_verify_err = Some(format!("{e:#}")),
                                }
                            } else {
                                live_verify_err =
                                    Some("owner token unavailable for live auth check".into());
                            }
                        }
                    }
                    Err(e) => {
                        service_restore_failed = true;
                        notes.push(format!(
                            "could not restore Cryohub service safely with public=true: {e:#}"
                        ));
                    }
                }
                // Measure elapsed time across BOTH `restore_service` AND the
                // subsequent blocking `verify_service_active` /
                // `verify_hub_ready` checks so delayed readiness checks also
                // downgrade stale pre-restore whole-port exclusivity
                // (Round 68 P3-5, Round 69 P3-2).
                let restore_and_verify_blocked =
                    restore_started.elapsed() >= std::time::Duration::from_millis(25);
                // Re-verify persisted `public = true` config after lengthy
                // service restoration so concurrent config edits cannot leave
                // stale persisted-authentication claims (Round 68 P3-5).
                if config_persisted_public {
                    let still_public = env
                        .read_config_state()
                        .ok()
                        .flatten()
                        .and_then(|st| std::str::from_utf8(&st.bytes).ok().map(str::to_string))
                        .and_then(|s| toml::from_str::<HubConfig>(&s).ok())
                        .is_some_and(|c| c.public);
                    if !still_public {
                        config_persisted_public = false;
                    }
                }
                // If service restoration or readiness verification blocked
                // appreciably, downgrade pre-restore whole-port removal
                // commands to safe inspection-only guidance — and NEVER invoke
                // Tailscale when `--no-tailscale` was requested (Round 68 P3-5,
                // Round 69 P3-1, Round 69 P3-2).
                if restore_and_verify_blocked && !serve_identity_uncertain {
                    if self.no_tailscale {
                        for r in &extra_routes {
                            extra_unconfirmed_ports.insert(r.port.clone());
                        }
                        for r in &self.observed_forwarding_routes {
                            extra_unconfirmed_ports.insert(r.port.clone());
                        }
                    } else {
                        let profile_still_matches =
                            match (&self.tailscale_identity, env.tailscale_identity_checked()) {
                                (
                                    Some(expected_id),
                                    TailscaleIdentityLookup::Available(ref cur_id),
                                ) => cur_id == expected_id,
                                _ => false,
                            };
                        if !profile_still_matches {
                            serve_identity_uncertain = true;
                        } else {
                            // Even on the same profile, listener ownership may
                            // have changed during lengthy service restoration
                            // or readiness checks: mark pre-restore ports
                            // unconfirmed so guidance stays inspection-only
                            // instead of issuing a destructive whole-port `off`
                            // command.
                            for r in &extra_routes {
                                extra_unconfirmed_ports.insert(r.port.clone());
                            }
                            for r in &self.observed_forwarding_routes {
                                extra_unconfirmed_ports.insert(r.port.clone());
                            }
                        }
                    }
                }
            }

            let (exposure_desc, removal_cmd) = self.describe_exposure_and_removal(
                &extra_routes,
                serve_443_unconfirmed && !serve_identity_uncertain,
                serve_identity_uncertain,
                &extra_unconfirmed_ports,
            );

            match (config_persisted_public, restore_outcome, live_auth_verified) {
                (true, Some(crate::service::ServiceRestoreOutcome::RestoredActive), true) => {
                    notes.push(format!(
                        "Retained bearer authentication (`public = true`) in cryohub.toml and verified it live on the restored service \
                         because {exposure_desc}. Before switching back to open mode, {removal_cmd}."
                    ));
                }
                (true, Some(crate::service::ServiceRestoreOutcome::RestoredInactive), _) => {
                    notes.push(format!(
                        "Retained `public = true` in cryohub.toml and left the restored OS service stopped (not running) \
                         because {exposure_desc}. If another listener (such as a foreground `cryohub`) is serving on {}:{}, \
                         stop it or restart with `cryohub start --public`, and before switching back to open mode, {removal_cmd}.",
                        effective_restore_host, effective_restore_port
                    ));
                }
                (
                    true,
                    Some(
                        crate::service::ServiceRestoreOutcome::RestoredUnloadedToPreserveInactivity,
                    ),
                    _,
                ) => {
                    notes.push(format!(
                        "Retained `public = true` in cryohub.toml and restored the OS service plist on disk \
                         WITHOUT reloading it to avoid reactivating a previously stopped auto-starting job \
                         while {exposure_desc}. If another listener is serving on {}:{}, stop it or restart \
                         with `cryohub start --public`, and before switching back to open mode, {removal_cmd}.",
                        effective_restore_host, effective_restore_port
                    ));
                }
                (true, Some(crate::service::ServiceRestoreOutcome::RestoredDeactivating), _) => {
                    notes.push(format!(
                        "Retained `public = true` in cryohub.toml and restored the OS service definition and enablement without reactivating \
                         because an operator-initiated shutdown (`deactivating`) was in progress while {exposure_desc}. \
                         Verify `cryohub status` once shutdown finishes, and before switching back to open mode, {removal_cmd}."
                    ));
                }
                (true, Some(crate::service::ServiceRestoreOutcome::RestoredLoaded), _) => {
                    notes.push(format!(
                        "WARNING: retained `public = true` in cryohub.toml and reloaded the OS service definition, \
                         but could not confirm an active running Cryohub PID (live bearer authentication NOT verified) \
                         while {exposure_desc}. Verify `cryohub status` and {removal_cmd}."
                    ));
                }
                (true, Some(crate::service::ServiceRestoreOutcome::Removed), _) => {
                    notes.push(format!(
                        "WARNING: retained `public = true` in cryohub.toml and uninstalled the newly created OS service \
                         (no managed Cryohub service is running) while {exposure_desc}. If a pre-existing foreground listener \
                         is still serving open mode on {}:{}, stop it immediately and {removal_cmd}.",
                        effective_restore_host, effective_restore_port
                    ));
                }
                _ if !self.service_touched
                    && self.service_snapshot.is_some()
                    && !self.previous_config.public =>
                {
                    let cfg_note = if config_persisted_public {
                        "persisted `public = true` in cryohub.toml"
                    } else {
                        "could NOT confirm `public = true` in cryohub.toml"
                    };
                    notes.push(format!(
                        "WARNING: {cfg_note}, but the pre-existing Cryohub service was NOT restarted and may still \
                         be serving unauthenticated open mode in memory while {exposure_desc}. Immediately {removal_cmd}, \
                         or restart Cryohub explicitly with `cryohub start --public`."
                    ));
                }
                _ => {
                    let cfg_status = if config_persisted_public {
                        "cryohub.toml has public=true"
                    } else {
                        "cryohub.toml public=true NOT confirmed"
                    };
                    let svc_status = if live_auth_verified {
                        "restored service verified live with --public".to_string()
                    } else if service_restore_failed {
                        "service restoration/authentication verification failed".to_string()
                    } else if let Some(ref detail) = live_verify_err {
                        format!("restored service live auth check failed: {detail}")
                    } else if !self.service_touched {
                        "running service was not restarted/reverified".to_string()
                    } else {
                        "service authentication could not be verified live".to_string()
                    };
                    notes.push(format!(
                        "WARNING: live bearer authentication could NOT be fully verified ({cfg_status}; {svc_status}) \
                         while {exposure_desc}. Immediately {removal_cmd} and run `cryohub start --public` / `cryohub status`."
                    ));
                }
            }
            // Empty chamber-root directories created by this failed setup run
            // have no effect on bearer authentication or exposure protection:
            // roll them back cleanly via identity-checked removal whenever no
            // managed service was started OR the service is confirmed inactive
            // / removed (matching ordinary rollback) (Round 67 P3-4, Round 68
            // P3-4).
            let service_confirmed_not_running = !self.service_touched
                || matches!(
                    restore_outcome,
                    Some(
                        crate::service::ServiceRestoreOutcome::Removed
                            | crate::service::ServiceRestoreOutcome::RestoredInactive
                            | crate::service::ServiceRestoreOutcome::RestoredUnloadedToPreserveInactivity
                    )
                );
            if service_confirmed_not_running {
                if let Some(ref mut dirs) = self.created_chamber_dirs {
                    if let Err(e) = dirs.rollback() {
                        notes.push(format!(
                            "could not roll back newly created chamber directory cleanly: {e:#}"
                        ));
                    }
                }
            }
            return notes;
        }

        notes
    }
}
