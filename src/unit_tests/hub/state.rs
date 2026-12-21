use super::*;

fn chamber_entry(id: &str, path: std::path::PathBuf, archived: bool) -> ChamberEntry {
    ChamberEntry {
        id: id.to_string(),
        name: id.to_string(),
        path,
        path_hint: None,
        config_error: None,
        running: false,
        agent_running: false,
        session: None,
        next_wake: None,
        next_wake_display: None,
        wake_imminent: false,
        has_open_question: false,
        has_missed_call: false,
        latest_missed_call: None,
        open_feedback_count: 0,
        task: None,
        last_message_preview: None,
        completed: false,
        archived,
        dir_pin: None,
        workspace_pin: None,
        generation: None,
    }
}

#[test]
fn watcher_targets_skip_archived_chambers() {
    let active_path = std::path::PathBuf::from("/tmp/active");
    let archived_path = std::path::PathBuf::from("/tmp/archived");
    let mut idx = ChamberIndex::new();
    idx.insert(
        "active".to_string(),
        chamber_entry("active", active_path.clone(), false),
    );
    idx.insert(
        "archived".to_string(),
        chamber_entry("archived", archived_path, true),
    );

    let (paths, entries) = watcher_targets(&idx);

    assert_eq!(
        paths,
        std::collections::BTreeSet::from([active_path.clone()])
    );
    assert_eq!(
        entries,
        vec![("active".to_string(), "active".to_string(), active_path)]
    );
}

#[test]
fn registry_poll_once_picks_up_chambers_registered_elsewhere() {
    let state_home = tempfile::tempdir().unwrap();
    let _guard = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());
    let workspace = tempfile::tempdir().unwrap();
    let state = AppState::with_discovery_options(
        workspace.path().to_path_buf(),
        DiscoveryOptions::all_chambers(),
    );
    let mut events = state.tx.subscribe();
    let mut last = crate::registry::fingerprint();

    // Nothing changed since the seed: no refresh, no index event.
    state.registry_poll_once(&mut last);
    assert!(events.try_recv().is_err());
    assert!(state.chambers.read().unwrap().is_empty());

    // What a terminal `cryo start` does: scaffold a chamber and write its own
    // registry entry, with no hub in the loop.
    let alpha = workspace.path().join("alpha");
    std::fs::create_dir_all(&alpha).unwrap();
    crate::config::save_config(
        &alpha.join("cryo.toml"),
        &crate::config::CryoConfig::default(),
    )
    .unwrap();
    crate::registry::remember_chamber(&alpha).unwrap();

    state.registry_poll_once(&mut last);

    let idx = state.chambers.read().unwrap();
    assert_eq!(idx.len(), 1);
    assert_eq!(idx.values().next().unwrap().name, "alpha");
    drop(idx);
    assert!(
        matches!(events.try_recv(), Ok(SseEvent::IndexChanged)),
        "a registry change must broadcast IndexChanged so consoles reload"
    );

    // The refresh's own repair writes (`registry::list` rewrites entries) must
    // not read as a new change — the next pass stays quiet.
    state.registry_poll_once(&mut last);
    assert!(events.try_recv().is_err());
}

#[test]
fn resolve_finds_known_chamber() {
    let dir = tempfile::tempdir().unwrap();
    let alpha = dir.path().join("alpha");
    std::fs::create_dir_all(&alpha).unwrap();
    let cfg = crate::config::CryoConfig::default();
    crate::config::save_config(&alpha.join("cryo.toml"), &cfg).unwrap();

    let state = AppState::local_only(dir.path().to_path_buf());
    state.refresh();
    let id = crate::hub::discovery::encode_id(&alpha.canonicalize().unwrap());
    let resolved = state.resolve(&id);
    assert!(resolved.is_some());
    let (path, entry) = resolved.unwrap();
    assert_eq!(path, alpha.canonicalize().unwrap());
    assert_eq!(entry.name, "alpha");
}

#[test]
fn resolve_returns_none_for_unknown_id() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::local_only(dir.path().to_path_buf());
    assert!(state.resolve("nonexistent").is_none());
}

#[cfg(unix)]
#[test]
fn round80_p2_5_and_p2_6_registry_error_preserves_index_and_unarchive_recovers_legacy_claim() {
    use std::os::unix::fs::PermissionsExt;

    // 1. R80-P2-6: `hub_global_serve_lock_path` MUST resolve inside
    //    `registry_dir_path()` whether `XDG_STATE_HOME` is explicit or unset.
    {
        let state_home = tempfile::tempdir().unwrap();
        let _g = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());
        let reg_dir = crate::registry::registry_dir_path().unwrap();
        assert_eq!(
            crate::hub::paths::hub_global_serve_lock_path(),
            reg_dir.join("cryohub-serve.lock")
        );
    }
    {
        let fake_home = tempfile::tempdir().unwrap();
        let _g = crate::test_support::EnvVarGuard::set_paths(&[
            ("XDG_STATE_HOME", std::path::Path::new("")),
            ("HOME", fake_home.path()),
        ]);
        let reg_dir = crate::registry::registry_dir_path().unwrap();
        assert_eq!(
            crate::hub::paths::hub_global_serve_lock_path(),
            reg_dir.join("cryohub-serve.lock")
        );
    }

    // 2. R80-P2-5: Transient registry inspection failure preserves the last
    //    known good index, does not advance `last`, and retries automatically
    //    on the next poll without any registry modification.
    let state_home = tempfile::tempdir().unwrap();
    let _state = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());
    let ws = tempfile::tempdir().unwrap();
    let ext = tempfile::tempdir().unwrap();
    let alpha = ext.path().join("alpha");
    std::fs::create_dir_all(&alpha).unwrap();
    crate::config::save_config(
        &alpha.join("cryo.toml"),
        &crate::config::CryoConfig::default(),
    )
    .unwrap();
    crate::registry::remember_chamber(&alpha).unwrap();

    let app =
        AppState::with_discovery_options(ws.path().to_path_buf(), DiscoveryOptions::all_chambers());
    let mut last = 0u64;
    app.registry_poll_once(&mut last);
    assert_eq!(app.chambers.read().unwrap().len(), 1);
    let good_fp = last;

    // Make registry directory unreadable (skip permission test if running as root).
    let reg_dir = crate::registry::registry_dir_path().unwrap();
    let is_root = unsafe { libc::geteuid() == 0 };
    if !is_root {
        std::fs::set_permissions(&reg_dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        let had_err = app.refresh_checked();
        assert!(had_err, "unreadable registry dir must report had_error");
        assert_eq!(
            app.chambers.read().unwrap().len(),
            1,
            "incomplete discovery must preserve last known good healthy chamber"
        );
        // Poll during error: must NOT overwrite `last` with 0.
        app.registry_poll_once(&mut last);
        assert_eq!(last, good_fp);
        std::fs::set_permissions(&reg_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Next poll retries because `last_refresh_failed` was set, even though
        // the registry content fingerprint did not change!
        app.registry_poll_once(&mut last);
        assert!(!app
            .last_refresh_failed
            .load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(app.chambers.read().unwrap().len(), 1);
    }

    // 3. R80-P2-6: Unarchiving a chamber recovers a pre-boot legacy unleased
    //    `Claimed` orphan (strictly `< cutoff_sec`), while leaving a
    //    same-second (`claimed_at == cutoff_sec`) unleased claim untouched!
    let beta = ws.path().join("beta");
    std::fs::create_dir_all(&beta).unwrap();
    crate::config::save_config(
        &beta.join("cryo.toml"),
        &crate::config::CryoConfig::default(),
    )
    .unwrap();
    crate::registry::set_archived(&beta, true).unwrap();

    let cutoff = chrono::NaiveDate::from_ymd_opt(2026, 6, 1)
        .unwrap()
        .and_hms_milli_opt(12, 0, 10, 500)
        .unwrap();
    let pre_boot = chrono::NaiveDate::from_ymd_opt(2026, 6, 1)
        .unwrap()
        .and_hms_opt(12, 0, 5)
        .unwrap();
    let same_sec = chrono::NaiveDate::from_ymd_opt(2026, 6, 1)
        .unwrap()
        .and_hms_opt(12, 0, 10)
        .unwrap();
    let pre_req = crate::call_request::create_call_request(
        &beta,
        "Pre-boot legacy claim",
        "Must recover on unarchive",
        &[],
        crate::call_request::CallUrgency::Normal,
        pre_boot,
        &crate::hub::voice::config::OutboundCallConfig::default(),
    )
    .unwrap();
    let mut pre_legacy = pre_req.clone();
    pre_legacy.status = crate::call_request::CallRequestStatus::Claimed;
    pre_legacy.claim_leased = false;
    pre_legacy.claimed_at = Some(pre_boot.format("%Y-%m-%dT%H:%M:%S").to_string());
    pre_legacy.reservation_expires_at = None;
    pre_legacy.expires_at = (chrono::Local::now().naive_local() + chrono::TimeDelta::minutes(30))
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string();
    std::fs::write(
        crate::call_request::request_path(&beta, &pre_legacy.id),
        serde_json::to_string_pretty(&pre_legacy).unwrap(),
    )
    .unwrap();

    let mut same_sec_legacy = pre_legacy.clone();
    same_sec_legacy.id = "samesec1".into();
    same_sec_legacy.claimed_at = Some(same_sec.format("%Y-%m-%dT%H:%M:%S").to_string());
    std::fs::write(
        crate::call_request::request_path(&beta, &same_sec_legacy.id),
        serde_json::to_string_pretty(&same_sec_legacy).unwrap(),
    )
    .unwrap();

    app.enable_legacy_orphan_recovery_at(cutoff);
    app.refresh();
    // Archived initially: neither recovered yet.
    assert_eq!(
        crate::call_request::load_request_from_path(&crate::call_request::request_path(
            &beta,
            &pre_legacy.id
        ))
        .unwrap()
        .status,
        crate::call_request::CallRequestStatus::Claimed
    );

    // Unarchive beta and refresh: pre-boot legacy claim MUST recover to
    // `Ringing`, while same-second claim MUST stay `Claimed`!
    crate::registry::set_archived(&beta, false).unwrap();
    app.refresh();
    assert_eq!(
        crate::call_request::load_request_from_path(&crate::call_request::request_path(
            &beta,
            &pre_legacy.id
        ))
        .unwrap()
        .status,
        crate::call_request::CallRequestStatus::Ringing,
        "pre-boot legacy unleased claim must recover upon unarchive activation"
    );
    assert_eq!(
        crate::call_request::load_request_from_path(&crate::call_request::request_path(
            &beta,
            &same_sec_legacy.id
        ))
        .unwrap()
        .status,
        crate::call_request::CallRequestStatus::Claimed,
        "same-second claim must never be reclaimed when cutoff is truncated to whole seconds"
    );
}

#[cfg(unix)]
#[test]
fn round81_p2_5_p2_6_p2_7_p2_8_registry_prune_lock_fingerprint_removal_and_activation_retry() {
    let state_home = tempfile::tempdir().unwrap();
    let _state = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());
    let ws = tempfile::tempdir().unwrap();
    let ext = tempfile::tempdir().unwrap();

    // 1. R81-P2-5: Holding `.cryo/.config.lock` while `cryo.toml` is transiently
    //    absent MUST prevent registry pruning and report `had_error = true` +
    //    `uncertain_paths` containing the chamber.
    let locked_ch = ext.path().join("locked-config");
    std::fs::create_dir_all(locked_ch.join(".cryo")).unwrap();
    crate::config::save_config(
        &locked_ch.join("cryo.toml"),
        &crate::config::CryoConfig::default(),
    )
    .unwrap();
    crate::registry::remember_chamber(&locked_ch).unwrap();
    let locked_canon = locked_ch.canonicalize().unwrap();
    {
        let _cfg_lock = crate::persistence::FileLock::try_lock_exclusive_in_existing_dir(
            &locked_canon,
            &locked_canon.join(".cryo").join(".config.lock"),
        )
        .unwrap()
        .expect("must acquire .config.lock");
        std::fs::remove_file(locked_canon.join("cryo.toml")).unwrap();

        let listing = crate::registry::list_checked_detailed().unwrap();
        assert!(listing.had_error);
        assert!(
            listing.uncertain_paths.contains(&locked_canon),
            "held .config.lock must classify absent cryo.toml as uncertain"
        );
        // Restore cryo.toml before releasing lock — entry MUST NOT have been pruned!
        crate::config::save_config(
            &locked_canon.join("cryo.toml"),
            &crate::config::CryoConfig::default(),
        )
        .unwrap();
    }
    let after_unlock = crate::registry::list_checked_detailed().unwrap();
    assert!(!after_unlock.had_error);
    assert_eq!(after_unlock.entries.len(), 1);
    assert_eq!(
        std::path::Path::new(&after_unlock.entries[0].dir)
            .canonicalize()
            .unwrap(),
        locked_canon
    );

    // 2. R81-P2-6 & R81-P2-7: Explicitly forgetting/deleting `ext_deleted`
    //    while an unrelated external chamber (`locked_ch`) has an interrupted
    //    CAS isolation error MUST preserve `locked_ch` and NEVER resurrect
    //    `ext_deleted`! Also `last` advances cleanly to the lock-held snapshot.
    let ext_deleted = ext.path().join("ext-deleted");
    std::fs::create_dir_all(&ext_deleted).unwrap();
    crate::config::save_config(
        &ext_deleted.join("cryo.toml"),
        &crate::config::CryoConfig::default(),
    )
    .unwrap();
    crate::registry::remember_chamber(&ext_deleted).unwrap();
    let ext_deleted_canon = ext_deleted.canonicalize().unwrap();

    let app =
        AppState::with_discovery_options(ws.path().to_path_buf(), DiscoveryOptions::all_chambers());
    let mut last = 0u64;
    app.registry_poll_once(&mut last);
    assert_eq!(app.chambers.read().unwrap().len(), 2);
    assert_eq!(last, crate::registry::fingerprint());

    // Hold `.cryo/.config.lock` while `locked_ch/cryo.toml` is isolated (simulating
    // a live concurrent settings writer so discovery keeps `locked_ch` uncertain
    // instead of auto-recovering a crashed isolation) and explicitly forget
    // `ext_deleted` (leaving its external files on disk, just like `delete_chamber`).
    let iso_cfg = locked_canon.join(crate::lifecycle::cas_isolation_dir_name("cryo.toml"));
    {
        let _live_cfg_lock = crate::persistence::FileLock::lock_exclusive_in_existing_dir(
            &locked_canon,
            &locked_canon.join(".cryo").join(".config.lock"),
        )
        .unwrap();
        std::fs::create_dir_all(&iso_cfg).unwrap();
        std::fs::rename(locked_canon.join("cryo.toml"), iso_cfg.join("item")).unwrap();
        crate::registry::forget_chamber(&ext_deleted_canon).unwrap();
        app.forget_indexed_chamber(&ext_deleted_canon);

        let had_err = app.refresh_checked();
        assert!(had_err);
        let idx = app.chambers.read().unwrap();
        let indexed_paths: std::collections::HashSet<std::path::PathBuf> =
            idx.values().map(|e| e.path.clone()).collect();
        assert!(
            indexed_paths.contains(&locked_canon),
            "uncertain chamber must be preserved across partial-discovery error"
        );
        assert!(
            !indexed_paths.contains(&ext_deleted_canon),
            "explicitly forgotten external chamber must NEVER be resurrected by unrelated error"
        );
    }

    // Releasing `.config.lock` lets the next poll auto-recover `locked_ch/cryo.toml`,
    // clear the error, and register a brand-new chamber cleanly (R81-P2-6, R82-P2-2).
    app.registry_poll_once(&mut last);
    assert!(locked_canon.join("cryo.toml").is_file());
    assert!(!iso_cfg.exists());
    assert!(!app
        .last_refresh_failed
        .load(std::sync::atomic::Ordering::Acquire));
    assert_eq!(app.chambers.read().unwrap().len(), 1);

    let ext_new = ext.path().join("ext-new");
    std::fs::create_dir_all(&ext_new).unwrap();
    crate::config::save_config(
        &ext_new.join("cryo.toml"),
        &crate::config::CryoConfig::default(),
    )
    .unwrap();
    crate::registry::remember_chamber(&ext_new).unwrap();
    app.registry_poll_once(&mut last);
    assert_eq!(app.chambers.read().unwrap().len(), 2);

    // 3. R81-P2-8: Activation-time orphan recovery failure sets
    //    `last_refresh_failed` and retries on the next `registry_poll_once`
    //    even with zero registry changes!
    let gamma = ws.path().join("gamma");
    std::fs::create_dir_all(&gamma).unwrap();
    crate::config::save_config(
        &gamma.join("cryo.toml"),
        &crate::config::CryoConfig::default(),
    )
    .unwrap();
    crate::registry::set_archived(&gamma, true).unwrap();

    let cutoff = chrono::NaiveDate::from_ymd_opt(2026, 6, 1)
        .unwrap()
        .and_hms_opt(12, 0, 10)
        .unwrap();
    let pre_boot = chrono::NaiveDate::from_ymd_opt(2026, 6, 1)
        .unwrap()
        .and_hms_opt(12, 0, 5)
        .unwrap();
    let req = crate::call_request::create_call_request(
        &gamma,
        "Unarchive retry claim",
        "Must recover on poll retry",
        &[],
        crate::call_request::CallUrgency::Normal,
        pre_boot,
        &crate::hub::voice::config::OutboundCallConfig::default(),
    )
    .unwrap();
    let mut legacy = req.clone();
    legacy.status = crate::call_request::CallRequestStatus::Claimed;
    legacy.claim_leased = false;
    legacy.claimed_at = Some(pre_boot.format("%Y-%m-%dT%H:%M:%S").to_string());
    legacy.reservation_expires_at = None;
    legacy.expires_at = (chrono::Local::now().naive_local() + chrono::TimeDelta::minutes(30))
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string();
    std::fs::write(
        crate::call_request::request_path(&gamma, &legacy.id),
        serde_json::to_string_pretty(&legacy).unwrap(),
    )
    .unwrap();

    app.enable_legacy_orphan_recovery_at(cutoff);
    app.registry_poll_once(&mut last);
    crate::registry::set_archived(&gamma, false).unwrap();

    // Inject one-shot directory listing EIO during activation orphan recovery.
    crate::lifecycle::TEST_FORCE_LIST_DIR_EIO.with(|f| f.set(true));
    let activation_err = app.refresh_checked();
    crate::lifecycle::TEST_FORCE_LIST_DIR_EIO.with(|f| f.set(false));
    assert!(
        activation_err,
        "activation orphan recovery error must propagate to refresh_checked"
    );
    assert!(
        app.last_refresh_failed
            .load(std::sync::atomic::Ordering::Acquire),
        "failed activation recovery must arm last_refresh_failed for retry"
    );
    assert_eq!(
        crate::call_request::load_request_from_path(&crate::call_request::request_path(
            &gamma, &legacy.id
        ))
        .unwrap()
        .status,
        crate::call_request::CallRequestStatus::Claimed
    );

    // Next poll retries even though the registry fingerprint is unchanged!
    app.registry_poll_once(&mut last);
    assert!(!app
        .last_refresh_failed
        .load(std::sync::atomic::Ordering::Acquire));
    assert_eq!(
        crate::call_request::load_request_from_path(&crate::call_request::request_path(
            &gamma, &legacy.id
        ))
        .unwrap()
        .status,
        crate::call_request::CallRequestStatus::Ringing,
        "next poll must retry and recover the stranded legacy claim without registry changes"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn round82_p2_5_p2_6_p2_7_unified_cursor_removal_epoch_and_retired_deferred_recovery() {
    let state_home = tempfile::tempdir().unwrap();
    let _state = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());
    let ws = tempfile::tempdir().unwrap();
    let ext = tempfile::tempdir().unwrap();

    // 1. R82-P2-5: Poll sees active chamber at F0 -> local archive + manual
    //    `app.refresh()` consumes F1 -> another Hub unarchives restoring exact
    //    registry bytes F0 -> next `registry_poll_once(&mut last)` (even though
    //    private `last == F0`!) MUST detect `F0 != Consumed(F1)` and refresh!
    let alpha = ext.path().join("alpha-cursor");
    std::fs::create_dir_all(&alpha).unwrap();
    crate::config::save_config(
        &alpha.join("cryo.toml"),
        &crate::config::CryoConfig::default(),
    )
    .unwrap();
    crate::registry::remember_chamber(&alpha).unwrap();
    let alpha_canon = alpha.canonicalize().unwrap();

    let app = Arc::new(AppState::with_discovery_options(
        ws.path().to_path_buf(),
        DiscoveryOptions::all_chambers(),
    ));
    let mut last = 0u64;
    app.registry_poll_once(&mut last);
    let fp0 = last;
    assert!(
        !app.chambers
            .read()
            .unwrap()
            .values()
            .next()
            .unwrap()
            .archived
    );

    // Local archive + manual refresh consumes F1 (private `last` stays at F0!).
    crate::registry::set_archived(&alpha_canon, true).unwrap();
    app.refresh();
    assert!(
        app.chambers
            .read()
            .unwrap()
            .values()
            .next()
            .unwrap()
            .archived
    );
    assert_eq!(last, fp0);

    // Another Hub unarchives back to exact registry bytes F0!
    crate::registry::set_archived(&alpha_canon, false).unwrap();
    assert_eq!(crate::registry::fingerprint(), fp0);

    // Next poll MUST NOT skip just because private `last == F0`: authoritative
    // `last_consumed_registry_fp` is `Consumed(F1) != F0`!
    app.registry_poll_once(&mut last);
    assert!(
        !app.chambers
            .read()
            .unwrap()
            .values()
            .next()
            .unwrap()
            .archived,
        "poll must detect revert to F0 after manual refresh consumed F1"
    );

    // 2. R82-P2-7: Activation orphan recovery failure schedules a 1s deferred
    //    retry, then chamber is forgotten (directory still intact on disk)
    //    BEFORE the retry fires -> deferred retry MUST see chamber is no longer
    //    active and exit WITHOUT mutating its request files or emitting notices!
    crate::registry::forget_chamber(&alpha_canon).unwrap();
    let beta = ext.path().join("beta-retire");
    std::fs::create_dir_all(&beta).unwrap();
    crate::config::save_config(
        &beta.join("cryo.toml"),
        &crate::config::CryoConfig::default(),
    )
    .unwrap();
    crate::registry::remember_chamber(&beta).unwrap();
    let beta_canon = beta.canonicalize().unwrap();

    let app2 = Arc::new(AppState::with_discovery_options(
        ws.path().to_path_buf(),
        DiscoveryOptions::all_chambers(),
    ));
    let cutoff = chrono::NaiveDate::from_ymd_opt(2026, 6, 1)
        .unwrap()
        .and_hms_opt(12, 0, 10)
        .unwrap();
    let pre_boot = chrono::NaiveDate::from_ymd_opt(2026, 6, 1)
        .unwrap()
        .and_hms_opt(12, 0, 5)
        .unwrap();
    app2.enable_legacy_orphan_recovery_at(cutoff);
    // Index beta first, then plant the legacy unleased expired Claimed request
    // and clear `recovered_chambers` so `recover_orphaned_call_claims` hits the
    // injected EIO and schedules a deferred 1s retry task for beta!
    app2.refresh();
    let req = crate::call_request::create_call_request(
        &beta_canon,
        "Retire deferred retry",
        "Must NOT be mutated after chamber is forgotten",
        &[],
        crate::call_request::CallUrgency::Normal,
        pre_boot,
        &crate::hub::voice::config::OutboundCallConfig::default(),
    )
    .unwrap();
    let mut legacy = req.clone();
    legacy.status = crate::call_request::CallRequestStatus::Claimed;
    legacy.claim_leased = false;
    legacy.claimed_at = Some(pre_boot.format("%Y-%m-%dT%H:%M:%S").to_string());
    legacy.reservation_expires_at = None;
    legacy.expires_at = (chrono::Local::now().naive_local() - chrono::TimeDelta::minutes(5))
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string();
    std::fs::write(
        crate::call_request::request_path(&beta_canon, &legacy.id),
        serde_json::to_string_pretty(&legacy).unwrap(),
    )
    .unwrap();
    app2.recovered_chambers.lock().unwrap().clear();
    crate::lifecycle::TEST_FORCE_LIST_DIR_EIO.with(|f| f.set(true));
    app2.recover_orphaned_call_claims(true);
    crate::lifecycle::TEST_FORCE_LIST_DIR_EIO.with(|f| f.set(false));
    assert!(
        !app2.in_flight_recovery.lock().unwrap().is_empty(),
        "failed recovery must schedule an in-flight deferred retry task"
    );

    // Immediately forget `beta` from registry + index while its directory stays
    // intact on disk!
    crate::registry::forget_chamber(&beta_canon).unwrap();
    app2.forget_indexed_chamber(&beta_canon);

    // Wait past the 1s deferred retry backoff and verify the retry retired
    // cleanly without touching `beta`'s call request or inbox!
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < deadline
        && !app2.in_flight_recovery.lock().unwrap().is_empty()
    {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(
        app2.in_flight_recovery.lock().unwrap().is_empty(),
        "deferred retry task must exit cleanly once chamber is forgotten"
    );
    assert_eq!(
        crate::call_request::load_request_from_path(&crate::call_request::request_path(
            &beta_canon,
            &legacy.id
        ))
        .unwrap()
        .status,
        crate::call_request::CallRequestStatus::Claimed,
        "retired deferred recovery must NEVER mutate a forgotten external chamber"
    );
    assert!(crate::channel::MessageStore::new(beta_canon)
        .read_inbox_readonly_named()
        .unwrap_or_default()
        .is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn round83_p2_12_p2_13_p3_1_p3_3_forget_error_lock_held_recovery_journal_refresh_and_tombstones(
) {
    use std::os::unix::fs::PermissionsExt;

    let state_home = tempfile::tempdir().unwrap();
    let _state = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());
    let ws = tempfile::tempdir().unwrap();
    let ext = tempfile::tempdir().unwrap();

    // 1. R83-P2-12: `registry::forget_chamber` propagates non-`NotFound` unlink
    //    errors (e.g. `EACCES` on non-writable registry dir) instead of
    //    silently returning `Ok(())`!
    let ch = ext.path().join("ext-eacces");
    std::fs::create_dir_all(&ch).unwrap();
    crate::config::save_config(&ch.join("cryo.toml"), &crate::config::CryoConfig::default())
        .unwrap();
    crate::registry::remember_chamber(&ch).unwrap();
    let ch_canon = ch.canonicalize().unwrap();

    let reg_dir = crate::registry::registry_dir_path().unwrap();
    let is_root = unsafe { libc::geteuid() == 0 };
    if !is_root {
        // Ensure `.registry.lock` already exists before removing dir write bit.
        let _ = crate::registry::list().unwrap();
        std::fs::set_permissions(&reg_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let forget_res = crate::registry::forget_chamber(&ch_canon);
        std::fs::set_permissions(&reg_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            forget_res.is_err(),
            "forget_chamber must propagate EACCES instead of reporting success"
        );
        assert_eq!(crate::registry::list().unwrap().len(), 1);
    }

    // 2. R83-P3-1: Journal-only reconciliation (valid `Missed` call hidden
    //    behind a leftover `.cryo-displaced-<id>.json` marker, zero `Claimed`
    //    records) MUST refresh cached runtime fields (`has_missed_call`)!
    let now = chrono::Local::now().naive_local();
    let req = crate::call_request::create_call_request(
        &ch_canon,
        "Hidden missed call",
        "Covered by leftover marker",
        &[],
        crate::call_request::CallUrgency::Normal,
        now - chrono::TimeDelta::minutes(10),
        &crate::hub::voice::config::OutboundCallConfig::default(),
    )
    .unwrap();
    let mut missed = req.clone();
    missed.status = crate::call_request::CallRequestStatus::Missed;
    missed.ended_at = Some(
        (now - chrono::TimeDelta::minutes(8))
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string(),
    );
    let missed_json = serde_json::to_string_pretty(&missed).unwrap();
    std::fs::write(
        crate::call_request::request_path(&ch_canon, &req.id),
        &missed_json,
    )
    .unwrap();
    let marker_path = ch_canon
        .join("calls/requests")
        .join(format!(".cryo-displaced-{}.json", req.id));
    std::fs::write(
        &marker_path,
        serde_json::to_vec(&serde_json::json!({
            "request_id": req.id,
            "tmp_name": ".cryo-cas-already-gone.tmp",
            "published_id": null,
            "published_json": missed_json,
            "expected_prior_id": null,
            "expected_prior_json": missed_json,
            "reservation_id": null
        }))
        .unwrap(),
    )
    .unwrap();

    let app = Arc::new(AppState::with_discovery_options(
        ws.path().to_path_buf(),
        DiscoveryOptions::all_chambers(),
    ));
    app.refresh();
    assert!(
        !marker_path.exists(),
        "recovery must retire leftover marker"
    );
    let id = crate::hub::discovery::encode_id(&ch_canon);
    let (_, entry) = app.resolve(&id).unwrap();
    assert!(
        entry.has_missed_call && entry.latest_missed_call.is_some(),
        "journal-only recovery must refresh cached has_missed_call / latest_missed_call immediately"
    );

    // 3. R83-P2-13: Deferred orphan recovery blocked on `.reset.lock` AFTER
    //    passing its pre-lock eligibility check MUST revalidate eligibility
    //    AFTER acquiring `.reset.lock` -> `.call-requests.lock` and abort
    //    without mutating a chamber archived/forgotten while waiting!
    let ch2 = ext.path().join("ext-lock-retire");
    std::fs::create_dir_all(&ch2).unwrap();
    crate::config::save_config(
        &ch2.join("cryo.toml"),
        &crate::config::CryoConfig::default(),
    )
    .unwrap();
    crate::registry::remember_chamber(&ch2).unwrap();
    let ch2_canon = ch2.canonicalize().unwrap();
    crate::registry::forget_chamber(&ch_canon).unwrap();
    app.forget_indexed_chamber(&ch_canon);
    // Clean refresh clears tombstones (R83-P3-3)!
    assert!(!app.refresh_checked());
    assert!(
        app.removed_paths.lock().unwrap().is_empty(),
        "clean authoritative discovery pass must retire old removal tombstones"
    );

    let cutoff = chrono::NaiveDate::from_ymd_opt(2026, 6, 1)
        .unwrap()
        .and_hms_opt(12, 0, 10)
        .unwrap();
    let pre_boot = chrono::NaiveDate::from_ymd_opt(2026, 6, 1)
        .unwrap()
        .and_hms_opt(12, 0, 5)
        .unwrap();
    let req2 = crate::call_request::create_call_request(
        &ch2_canon,
        "Lock-held retire",
        "Must NOT mutate after archival while waiting on .reset.lock",
        &[],
        crate::call_request::CallUrgency::Normal,
        pre_boot,
        &crate::hub::voice::config::OutboundCallConfig::default(),
    )
    .unwrap();
    let mut legacy2 = req2.clone();
    legacy2.status = crate::call_request::CallRequestStatus::Claimed;
    legacy2.claim_leased = false;
    legacy2.claimed_at = Some(pre_boot.format("%Y-%m-%dT%H:%M:%S").to_string());
    legacy2.reservation_expires_at = None;
    legacy2.expires_at = (chrono::Local::now().naive_local() - chrono::TimeDelta::minutes(5))
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string();
    std::fs::write(
        crate::call_request::request_path(&ch2_canon, &legacy2.id),
        serde_json::to_string_pretty(&legacy2).unwrap(),
    )
    .unwrap();

    app.enable_legacy_orphan_recovery_at(cutoff);
    app.recovered_chambers.lock().unwrap().clear();
    crate::lifecycle::TEST_FORCE_LIST_DIR_EIO.with(|f| f.set(true));
    app.recover_orphaned_call_claims(true);
    crate::lifecycle::TEST_FORCE_LIST_DIR_EIO.with(|f| f.set(false));
    assert!(!app.in_flight_recovery.lock().unwrap().is_empty());

    // Hold `.reset.lock` across the 1s backoff so the retry worker passes its
    // pre-lock check and blocks waiting on `.reset.lock`!
    let reset_lock = crate::lifecycle::chamber_reset_lock(&ch2_canon).unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    // While the worker is queued on `.reset.lock`, archive the chamber and
    // refresh the index, then release `.reset.lock`!
    crate::registry::set_archived(&ch2_canon, true).unwrap();
    app.refresh();
    drop(reset_lock);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < deadline && !app.in_flight_recovery.lock().unwrap().is_empty()
    {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(app.in_flight_recovery.lock().unwrap().is_empty());
    assert_eq!(
        crate::call_request::load_request_from_path(&crate::call_request::request_path(
            &ch2_canon,
            &legacy2.id
        ))
        .unwrap()
        .status,
        crate::call_request::CallRequestStatus::Claimed,
        "deferred recovery queued on .reset.lock must abort after archival without mutating disk"
    );
    assert!(crate::channel::MessageStore::new(ch2_canon)
        .read_inbox_readonly_named()
        .unwrap_or_default()
        .is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn round84_p2_13_p2_14_p2_15_p3_2_p3_3_p3_4_alias_forget_recovery_eligibility_and_caches() {
    use std::os::unix::fs::PermissionsExt;

    let state_home = tempfile::tempdir().unwrap();
    let _state = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());
    let ws = tempfile::tempdir().unwrap();
    let ext = tempfile::tempdir().unwrap();
    let is_root = unsafe { libc::geteuid() == 0 };

    // 1. R84-P2-13: `forget_chamber` uses fallible alias canonicalization and
    //    fails BEFORE removing any registry entry when an alias cannot be
    //    canonicalized due to `EACCES`!
    if !is_root {
        let ch = ext.path().join("alias-target");
        std::fs::create_dir_all(&ch).unwrap();
        crate::config::save_config(&ch.join("cryo.toml"), &crate::config::CryoConfig::default())
            .unwrap();
        let ch_canon = ch.canonicalize().unwrap();
        crate::registry::remember_chamber(&ch_canon).unwrap();

        let alias_parent = ext.path().join("alias-parent");
        std::fs::create_dir_all(&alias_parent).unwrap();
        let alias_link = alias_parent.join("link-to-target");
        std::os::unix::fs::symlink(&ch_canon, &alias_link).unwrap();

        // Write a historical alias registry JSON pointing at `alias_link`.
        let reg_dir = crate::registry::registry_dir_path().unwrap();
        let alias_json = reg_dir.join("000000000000alias.json");
        std::fs::write(
            &alias_json,
            serde_json::to_vec(&serde_json::json!({
                "pid": null,
                "dir": alias_link.to_string_lossy(),
                "socket_path": null,
                "archived": false
            }))
            .unwrap(),
        )
        .unwrap();

        // Snapshot the primary registry entry path and exact bytes BEFORE
        // blocking alias traversal so we verify preservation directly on disk
        // without calling `registry::list()` (which could silently reconstruct
        // a lost primary from the surviving alias) (Round 85 P3-3).
        let primary_jsons: Vec<PathBuf> = std::fs::read_dir(&reg_dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "json") && p != &alias_json)
            .collect();
        assert_eq!(
            primary_jsons.len(),
            1,
            "expected exactly one primary registry file"
        );
        let primary_json = primary_jsons[0].clone();
        let primary_bytes = std::fs::read(&primary_json).unwrap();

        // Block traversal of `alias_parent` (`0o000` -> `EACCES` on canonicalize).
        std::fs::set_permissions(&alias_parent, std::fs::Permissions::from_mode(0o000)).unwrap();
        let forget_res = crate::registry::forget_chamber(&ch_canon);
        // Inspect the raw registry files IMMEDIATELY before restoring
        // permissions or invoking any repairing registry API!
        let primary_intact_immediately = primary_json.is_file()
            && std::fs::read(&primary_json).ok().as_deref() == Some(primary_bytes.as_slice());
        let alias_intact_immediately = alias_json.is_file();
        std::fs::set_permissions(&alias_parent, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            forget_res.is_err(),
            "forget_chamber must propagate EACCES on alias canonicalization"
        );
        assert!(
            primary_intact_immediately,
            "primary registry JSON must remain byte-for-byte intact BEFORE any registry repair runs"
        );
        assert!(
            alias_intact_immediately,
            "alias registry JSON must remain intact when Phase 1 fails"
        );

        // Once permissions are restored, `forget_chamber` removes BOTH primary and alias!
        crate::registry::forget_chamber(&ch_canon).unwrap();
        assert!(!primary_json.exists());
        assert!(!alias_json.exists());
        assert!(crate::registry::list().unwrap().is_empty());
    }

    // 2. R84-P2-14 & R84-P2-15: Immediate recovery enforces live eligibility
    //    serialized with `.lifecycle.lock`, propagates transient errors, and
    //    NEVER caches a skipped recovery pass in `recovered_chambers`!
    {
        let ch = ext.path().join("imm-rec-gated");
        std::fs::create_dir_all(&ch).unwrap();
        crate::config::save_config(&ch.join("cryo.toml"), &crate::config::CryoConfig::default())
            .unwrap();
        let canon = ch.canonicalize().unwrap();
        crate::registry::remember_chamber(&canon).unwrap();

        let cutoff = chrono::NaiveDate::from_ymd_opt(2026, 6, 1)
            .unwrap()
            .and_hms_opt(12, 0, 10)
            .unwrap();
        let pre_boot = chrono::NaiveDate::from_ymd_opt(2026, 6, 1)
            .unwrap()
            .and_hms_opt(12, 0, 5)
            .unwrap();
        let req = crate::call_request::create_call_request(
            &canon,
            "Pre-boot legacy claim",
            "Must respect lifecycle lock & fallible eligibility",
            &[],
            crate::call_request::CallUrgency::Normal,
            pre_boot,
            &crate::hub::voice::config::OutboundCallConfig::default(),
        )
        .unwrap();
        let mut legacy = req.clone();
        legacy.status = crate::call_request::CallRequestStatus::Claimed;
        legacy.claim_leased = false;
        legacy.claimed_at = Some(pre_boot.format("%Y-%m-%dT%H:%M:%S").to_string());
        legacy.reservation_expires_at = None;
        legacy.expires_at = (chrono::Local::now().naive_local() - chrono::TimeDelta::minutes(5))
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string();
        std::fs::write(
            crate::call_request::request_path(&canon, &legacy.id),
            serde_json::to_string_pretty(&legacy).unwrap(),
        )
        .unwrap();

        let pin = crate::lifecycle::ChamberDirPin::capture(&canon).unwrap();
        let gen0 = crate::lifecycle::chamber_generation_checked(&canon).unwrap();
        let now = chrono::Local::now().naive_local();

        // R84-P2-15 (a): Transient `Err` from `still_eligible` propagates as `Err`!
        let err_cb = || -> anyhow::Result<bool> {
            anyhow::bail!("injected transient registry read error");
        };
        assert!(
            crate::call_request::recover_orphaned_claims_checked(
                &canon,
                Some(&pin),
                Some(&gen0),
                Some(cutoff),
                true,
                now,
                Some(&err_cb),
            )
            .is_err(),
            "transient error from still_eligible must propagate for retry backoff"
        );

        // R84-P2-15 (b): `Ok(false)` from `still_eligible` returns `completed == false`!
        let false_cb = || -> anyhow::Result<bool> { Ok(false) };
        let skipped = crate::call_request::recover_orphaned_claims_checked(
            &canon,
            Some(&pin),
            Some(&gen0),
            Some(cutoff),
            true,
            now,
            Some(&false_cb),
        )
        .unwrap();
        assert!(!skipped.completed && skipped.recovered.is_empty());

        // R84-P2-14: While `.lifecycle.lock` is held (simulating concurrent
        // archive), immediate recovery inside `refresh_checked` defers with
        // `had_error == true` without mutating or caching `recovered_chambers`!
        let app = Arc::new(AppState::with_discovery_options(
            ws.path().to_path_buf(),
            DiscoveryOptions::all_chambers(),
        ));
        app.enable_legacy_orphan_recovery_at(cutoff);
        let lc_lock = crate::lifecycle::acquire_lifecycle_lock(&canon).unwrap();
        assert!(
            app.refresh_checked(),
            "immediate recovery must defer (had_error = true) when .lifecycle.lock is busy"
        );
        assert!(
            app.recovered_chambers.lock().unwrap().is_empty(),
            "deferred recovery must not cache chamber in recovered_chambers"
        );
        assert_eq!(
            crate::call_request::load_request_from_path(&crate::call_request::request_path(
                &canon, &legacy.id
            ))
            .unwrap()
            .status,
            crate::call_request::CallRequestStatus::Claimed
        );

        // Archive while still holding `.lifecycle.lock`, release lock, then
        // refresh -> archived chamber MUST NOT be mutated!
        crate::registry::set_archived(&canon, true).unwrap();
        drop(lc_lock);
        assert!(!app.refresh_checked());
        assert_eq!(
            crate::call_request::load_request_from_path(&crate::call_request::request_path(
                &canon, &legacy.id
            ))
            .unwrap()
            .status,
            crate::call_request::CallRequestStatus::Claimed,
            "archived chamber's claim must remain untouched"
        );

        // Unarchive -> clean refresh recovers the legacy claim and marks
        // `recovered_chambers`!
        crate::registry::set_archived(&canon, false).unwrap();
        assert!(!app.refresh_checked());
        assert_eq!(
            crate::call_request::load_request_from_path(&crate::call_request::request_path(
                &canon, &legacy.id
            ))
            .unwrap()
            .status,
            crate::call_request::CallRequestStatus::Missed
        );
        assert_eq!(app.recovered_chambers.lock().unwrap().len(), 1);

        // R84-P3-3 & R84-P3-4: Resetting chamber rotates to G1; stale
        // `refresh_entry_runtime(&canon, &pin, &gen0)` is ignored, and clean
        // refresh prunes the old `(dir_id, gen0)` key from `recovered_chambers`!
        crate::lifecycle::reset_chamber(&canon).unwrap();
        let gen1 = crate::lifecycle::chamber_generation_checked(&canon).unwrap();
        assert_ne!(gen0, gen1);
        assert!(!app.refresh_checked());
        {
            let done = app.recovered_chambers.lock().unwrap();
            assert!(
                !done.contains(&(pin.dir_id(), gen0.clone())),
                "clean discovery must prune obsolete (dir_id, gen0) from recovered_chambers"
            );
            assert!(
                done.contains(&(pin.dir_id(), gen1.clone())),
                "new generation G1 must be present after clean recovery"
            );
        }
        // Calling `refresh_entry_runtime` with stale `gen0` must be a no-op
        // (must not emit StatusChange or corrupt G1 entry)!
        let mut sse_rx = app.tx.subscribe();
        assert!(
            !app.refresh_entry_runtime(&canon, &pin, &gen0).unwrap(),
            "stale gen0 refresh_entry_runtime must return Ok(false)"
        );
        assert!(
            sse_rx.try_recv().is_err(),
            "stale gen0 refresh_entry_runtime must be ignored"
        );
        crate::registry::forget_chamber(&canon).unwrap();
        app.forget_indexed_chamber(&canon);
        assert!(!app.refresh_checked());
        assert!(
            app.recovered_chambers.lock().unwrap().is_empty(),
            "clean discovery after removal must prune recovered_chambers completely"
        );
    }

    // 3. R84-P3-2: Deferred recovery MUST NOT block a single-threaded Tokio
    //    worker thread when `.registry.lock` is held!
    {
        let ch = ext.path().join("single-thread-tokio");
        std::fs::create_dir_all(&ch).unwrap();
        crate::config::save_config(&ch.join("cryo.toml"), &crate::config::CryoConfig::default())
            .unwrap();
        let canon = ch.canonicalize().unwrap();
        crate::registry::remember_chamber(&canon).unwrap();
        let now = chrono::Local::now().naive_local();
        let _ = crate::call_request::create_call_request(
            &canon,
            "Async non-blocking check",
            "Must not stall current_thread runtime",
            &[],
            crate::call_request::CallUrgency::Normal,
            now,
            &crate::hub::voice::config::OutboundCallConfig::default(),
        )
        .unwrap();

        let ws_path = ws.path().to_path_buf();
        let reg_lock_path = crate::registry::registry_dir_path()
            .unwrap()
            .join(".registry.lock");
        let reg_lock_path_bg = reg_lock_path.clone();
        let rt_res = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let app = Arc::new(AppState::with_discovery_options(
                    ws_path,
                    DiscoveryOptions::all_chambers(),
                ));
                app.refresh();
                app.recovered_chambers.lock().unwrap().clear();
                // Trigger deferred recovery (1s backoff).
                crate::lifecycle::TEST_FORCE_LIST_DIR_EIO.with(|f| f.set(true));
                app.recover_orphaned_call_claims(false);
                crate::lifecycle::TEST_FORCE_LIST_DIR_EIO.with(|f| f.set(false));
                assert!(!app.in_flight_recovery.lock().unwrap().is_empty());

                // Hold `.registry.lock` on a separate OS thread across the 1s
                // backoff wake-up with a bounded watchdog timeout so any
                // regression fails fast instead of hanging indefinitely
                // (Round 85 P3-5).
                let (locked_tx, locked_rx) = std::sync::mpsc::channel();
                let (release_tx, release_rx) = std::sync::mpsc::channel();
                let lock_still_held = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let lock_still_held_bg = lock_still_held.clone();
                let holder = std::thread::spawn(move || {
                    let _lock =
                        crate::persistence::FileLock::lock_exclusive(&reg_lock_path_bg).unwrap();
                    lock_still_held_bg.store(true, std::sync::atomic::Ordering::SeqCst);
                    let _ = locked_tx.send(());
                    let _ = release_rx.recv_timeout(std::time::Duration::from_secs(3));
                    lock_still_held_bg.store(false, std::sync::atomic::Ordering::SeqCst);
                });
                locked_rx.recv().unwrap();

                // Sleep past the 1s backoff, then verify a sibling async task
                // on the SAME single-threaded Tokio runtime runs immediately
                // (< 200ms) while `.registry.lock` is STILL held!
                tokio::time::sleep(std::time::Duration::from_millis(1150)).await;
                let t0 = std::time::Instant::now();
                let sibling_ran = tokio::spawn(async {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    true
                })
                .await
                .unwrap();
                let elapsed = t0.elapsed();
                let held_during_sibling =
                    lock_still_held.load(std::sync::atomic::Ordering::SeqCst);
                let _ = release_tx.send(());
                holder.join().unwrap();
                assert!(sibling_ran);
                assert!(
                    held_during_sibling,
                    ".registry.lock holder must still have held the lock while the sibling task completed"
                );
                assert!(
                    elapsed < std::time::Duration::from_millis(200),
                    "deferred recovery must not block current_thread Tokio worker on .registry.lock (elapsed {elapsed:?})"
                );
            });
        })
        .join();
        rt_res.unwrap();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn round85_p2_18_p3_1_watcher_archive_quiescence_and_fallible_runtime_refresh() {
    let state_home = tempfile::tempdir().unwrap();
    let _state = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());

    // 1. R85-P2-18: Real watcher poll thread blocked on `.reset.lock` while a
    //    stopped registered chamber with a dead leased claim is archived and
    //    refreshed MUST NOT release/mutate the archived chamber's claim once
    //    `.reset.lock` drops!
    {
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("r85-p2-18-watcher-archive");
        std::fs::create_dir_all(&ch).unwrap();
        crate::config::save_config(&ch.join("cryo.toml"), &crate::config::CryoConfig::default())
            .unwrap();
        let canon = ch.canonicalize().unwrap();
        crate::registry::remember_chamber(&canon).unwrap();
        let now = chrono::Local::now().naive_local();
        let req = crate::call_request::create_call_request(
            &canon,
            "Dead leased claim in archived chamber",
            "Watcher must not mutate after archive",
            &[],
            crate::call_request::CallUrgency::Normal,
            now,
            &crate::hub::voice::config::OutboundCallConfig::default(),
        )
        .unwrap();
        let pin = crate::lifecycle::ChamberDirPin::capture(&canon).unwrap();
        let gen = crate::lifecycle::chamber_generation_checked(&canon).unwrap();
        let (crate::call_request::ClaimOutcome::Claimed(reserved), lease) =
            crate::call_request::reserve_call_request_leased_checked_with_pin(
                &canon,
                &pin,
                &req.id,
                Some(&gen),
                60,
                false,
            )
            .unwrap()
        else {
            panic!("expected Claimed");
        };
        let res_id = reserved.reservation_id.clone().unwrap();
        assert!(
            crate::call_request::commit_call_request_claim_checked_with_pin(
                &canon,
                Some(&pin),
                &req.id,
                &res_id,
                Some(&gen),
            )
            .unwrap()
        );
        // Refresh and install the real watcher while the lease is still live
        // (so initial orphan recovery sees a live claim and does not touch it),
        // THEN hold `.reset.lock` and drop `lease` so the watcher poll thread
        // enters `list_ringing_now_with_utc_checked_with_pin` and blocks on
        // `.reset.lock`!
        let app = Arc::new(AppState::with_discovery_options(
            ws.path().to_path_buf(),
            DiscoveryOptions::all_chambers(),
        ));
        app.refresh();
        app.wire_watchers_real_for_test();
        assert_eq!(app.watchers.active_count(), 1);

        let reset_lock = crate::lifecycle::chamber_reset_lock(&canon).unwrap();
        drop(lease);

        // Give the watcher poll loop enough time to wake from its 500ms sleep
        // and block waiting on `.reset.lock`.
        tokio::time::sleep(std::time::Duration::from_millis(650)).await;

        // Archive the chamber and refresh the index (signaling the watcher to
        // stop) while `.reset.lock` is still held!
        crate::hub::lifecycle::archive_chamber(&canon).unwrap();
        app.refresh();
        assert_eq!(app.watchers.active_count(), 0);

        // Release `.reset.lock`: the old watcher poll thread wakes up and MUST
        // abort before reconciling journals or releasing the dead leased claim!
        drop(reset_lock);
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        let loaded = crate::call_request::load_request_from_path(
            &crate::call_request::request_path(&canon, &req.id),
        )
        .unwrap();
        assert_eq!(
            loaded.status,
            crate::call_request::CallRequestStatus::Claimed,
            "R85-P2-18: trailing watcher poll thread must NOT mutate dead leased claim after archival"
        );
    }

    // 2. R85-P3-1: Transient pin verification EIO inside `refresh_entry_runtime`
    //    MUST return `Err` (not silently return `Ok`), and deferred orphan
    //    recovery MUST retry until the cached overview updates and `StatusChange`
    //    fires!
    {
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("r85-p3-1-refresh-retry");
        std::fs::create_dir_all(&ch).unwrap();
        crate::config::save_config(&ch.join("cryo.toml"), &crate::config::CryoConfig::default())
            .unwrap();
        let canon = ch.canonicalize().unwrap();
        crate::registry::remember_chamber(&canon).unwrap();
        let now = chrono::Local::now().naive_local();
        let req = crate::call_request::create_call_request(
            &canon,
            "Orphaned claim needing runtime refresh",
            "Must retry overview refresh on transient EIO",
            &[],
            crate::call_request::CallUrgency::Normal,
            now,
            &crate::hub::voice::config::OutboundCallConfig::default(),
        )
        .unwrap();
        let pin = crate::lifecycle::ChamberDirPin::capture(&canon).unwrap();
        let gen = crate::lifecycle::chamber_generation_checked(&canon).unwrap();
        let (crate::call_request::ClaimOutcome::Claimed(reserved), lease) =
            crate::call_request::reserve_call_request_leased_checked_with_pin(
                &canon,
                &pin,
                &req.id,
                Some(&gen),
                60,
                false,
            )
            .unwrap()
        else {
            panic!("expected Claimed");
        };
        let res_id = reserved.reservation_id.clone().unwrap();
        assert!(
            crate::call_request::commit_call_request_claim_checked_with_pin(
                &canon,
                Some(&pin),
                &req.id,
                &res_id,
                Some(&gen),
            )
            .unwrap()
        );
        // Age the committed claim's original ring deadline into the past so
        // releasing the dead lease transitions `Claimed -> Missed` and sets
        // `has_missed_call == true` in the overview.
        let req_path = crate::call_request::request_path(&canon, &req.id);
        let mut committed_req = crate::call_request::load_request_from_path(&req_path).unwrap();
        committed_req.expires_at = (now - chrono::TimeDelta::seconds(10))
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string();
        std::fs::write(
            &req_path,
            serde_json::to_string_pretty(&committed_req).unwrap(),
        )
        .unwrap();
        let app = Arc::new(AppState::with_discovery_options(
            ws.path().to_path_buf(),
            DiscoveryOptions::all_chambers(),
        ));
        app.refresh();
        let id = crate::hub::discovery::encode_id(&canon);

        // Direct fallible contract check on `refresh_entry_runtime`:
        crate::lifecycle::TEST_FORCE_PIN_VERIFY_EIO_FOR_PATH
            .lock()
            .unwrap()
            .insert(
                (
                    canon.clone(),
                    "before refreshing entry runtime after orphan recovery".into(),
                ),
                1,
            );
        let direct_err = app.refresh_entry_runtime(&canon, &pin, &gen);
        crate::lifecycle::TEST_FORCE_PIN_VERIFY_EIO_FOR_PATH
            .lock()
            .unwrap()
            .remove(&(
                canon.clone(),
                "before refreshing entry runtime after orphan recovery".into(),
            ));
        assert!(
            direct_err.is_err(),
            "R85-P3-1: refresh_entry_runtime must propagate transient pin verification EIO"
        );

        // Now exercise deferred recovery: drop the lease so recovery transitions
        // `Claimed -> Missed`, force initial recovery to defer (1s), and inject
        // a 1-shot EIO on `refresh_entry_runtime` so deferred attempt #1
        // transitions `Claimed -> Missed` on disk but fails runtime refresh,
        // and deferred attempt #2 (despite `outcome.changed() == false`!) STILL
        // refreshes the cached overview and emits `StatusChange`!
        drop(lease);
        app.recovered_chambers.lock().unwrap().clear();
        let mut sse_rx = app.tx.subscribe();
        crate::lifecycle::TEST_FORCE_PIN_VERIFY_EIO_FOR_PATH
            .lock()
            .unwrap()
            .insert(
                (
                    canon.clone(),
                    "before refreshing entry runtime after orphan recovery".into(),
                ),
                1,
            );
        crate::lifecycle::TEST_FORCE_LIST_DIR_EIO.with(|f| f.set(true));
        app.recover_orphaned_call_claims(false);
        crate::lifecycle::TEST_FORCE_LIST_DIR_EIO.with(|f| f.set(false));

        // Wait up to 6s for attempt #1 (1s, refresh EIO) + attempt #2 (2s,
        // refresh succeeds -> StatusChange + has_missed_call == true)!
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(6);
        let mut saw_status_change = false;
        while tokio::time::Instant::now() < deadline {
            if let Ok(Ok(crate::hub::SseEvent::StatusChange { chamber_id })) =
                tokio::time::timeout(std::time::Duration::from_millis(100), sse_rx.recv()).await
            {
                if chamber_id == id {
                    saw_status_change = true;
                }
            }
            let has_missed = app
                .resolve(&id)
                .map(|(_, e)| e.has_missed_call)
                .unwrap_or(false);
            if saw_status_change && has_missed {
                break;
            }
        }
        assert!(
            saw_status_change,
            "R85-P3-1: deferred recovery must retry runtime refresh and emit StatusChange"
        );
        assert!(
            app.resolve(&id).unwrap().1.has_missed_call,
            "R85-P3-1: cached overview must reflect recovered missed call after refresh retry"
        );
    }
}
