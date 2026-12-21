use super::*;
use crate::lifecycle;

fn ringing(dir: &Path, now: NaiveDateTime) -> CallRequest {
    create_call_request(
        dir,
        "Call",
        "Details",
        &[],
        CallUrgency::Normal,
        now,
        &OutboundCallConfig::default(),
    )
    .unwrap()
}

fn reserved(dir: &Path, now: NaiveDateTime) -> CallRequest {
    let req = ringing(dir, now);
    let ClaimOutcome::Claimed(reserved) =
        reserve_call_request(dir, &req.id, now, 60, false).unwrap()
    else {
        panic!("expected a reservation");
    };
    *reserved
}

#[cfg(unix)]
#[test]
fn round76_displaced_claim_inspection_error_preserves_emergency_finalization() {
    for isolate in [false, true] {
        let chamber = tempfile::tempdir().unwrap();
        let dir = chamber.path();
        std::fs::write(dir.join("cryo.toml"), "agent = \"/bin/sh\"").unwrap();
        let pin = ChamberDirPin::capture(dir).unwrap();
        let now = chrono::Local::now().naive_local();
        let req = reserved(dir, now);
        let res_id = req.reservation_id.as_deref().unwrap();
        let generation = lifecycle::chamber_generation_checked(dir).unwrap();
        TEST_AFTER_PINNED_SAVE_BEFORE_VERIFY_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(|_| {
                lifecycle::TEST_FORCE_NEXT_PIN_VERIFY_EIO.with(|fault| fault.set(true));
                lifecycle::TEST_FORCE_DISPLACED_VERIFY_EIO.with(|fault| fault.set(true));
            }));
        });
        crate::persistence::TEST_FORCE_RENAMEAT_FLAGS_ENOSYS.with(|fault| fault.set(isolate));
        let result = commit_call_request_claim_checked_with_pin(
            dir,
            Some(&pin),
            &req.id,
            res_id,
            Some(&generation),
        );
        crate::persistence::TEST_FORCE_RENAMEAT_FLAGS_ENOSYS.with(|fault| fault.set(false));
        let err = result.unwrap_err();
        assert!(err.is::<CallClaimUnreconciledError>(), "{err:#}");
        assert!(
            format!("{err:#}").contains("inspect displaced file"),
            "{err:#}"
        );
        let live = load_request_from_path(&request_path(dir, &req.id)).unwrap();
        assert_eq!(live.status, CallRequestStatus::Claimed);
        assert_eq!(live.reservation_id.as_deref(), Some(res_id));
        assert!(live.reservation_expires_at.is_none());
        let outcome = finish_call_request_checked_with_pin_outcome(
            dir,
            Some(&pin),
            &req.id,
            Some(res_id),
            CallRequestStatus::Missed,
            Some(&generation),
            now,
        )
        .unwrap();
        assert!(matches!(outcome, FinishCallRequestOutcome::Finalized(_)));
        assert_eq!(
            load_request_from_path(&request_path(dir, &req.id))
                .unwrap()
                .status,
            CallRequestStatus::Missed
        );
    }
}

#[test]
fn round76_failed_archive_preflight_keeps_committed_claim_finalizable() {
    let chamber = tempfile::tempdir().unwrap();
    let dir = chamber.path();
    let now = chrono::Local::now().naive_local();
    let req = reserved(dir, now);
    let res_id = req.reservation_id.as_deref().unwrap();
    assert!(commit_call_request_claim_at(dir, &req.id, res_id, now).unwrap());
    let generation = lifecycle::chamber_generation_checked(dir).unwrap();
    std::fs::write(dir.join("history"), b"obstruction").unwrap();
    assert!(lifecycle::archive_runtime(dir).is_err());
    assert_eq!(
        lifecycle::chamber_generation_checked(dir).unwrap(),
        generation
    );
    let outcome = finish_call_request_checked_with_pin_outcome(
        dir,
        None,
        &req.id,
        Some(res_id),
        CallRequestStatus::Completed,
        Some(&generation),
        now,
    )
    .unwrap();
    assert!(matches!(outcome, FinishCallRequestOutcome::Finalized(None)));
}

#[test]
fn round76_sweep_serializes_cleanup_after_load_and_skips_changed_generation() {
    use std::sync::mpsc;
    use std::time::Duration;
    fn cleanup(dir: &Path, reset: bool) {
        if reset {
            lifecycle::archive_runtime(dir).unwrap();
        } else {
            let pin = ChamberDirPin::capture(dir).unwrap();
            let _locks = lifecycle::lock_call_runtime_for_reset(&pin).unwrap();
            lifecycle::remove_calls_and_rotate_generation(&pin).unwrap();
            let messages = dir.join("messages");
            if messages.exists() {
                std::fs::remove_dir_all(messages).unwrap();
            }
        }
    }
    for reset in [false, true] {
        for pause_after_load in [false, true] {
            let chamber = tempfile::tempdir().unwrap();
            let dir = chamber.path();
            let now = chrono::NaiveDate::from_ymd_opt(2026, 1, 1)
                .unwrap()
                .and_hms_opt(0, 0, 0)
                .unwrap();
            ringing(dir, now);
            let (paused_tx, paused_rx) = mpsc::channel();
            let (resume_tx, resume_rx) = mpsc::channel();
            std::thread::scope(|scope| {
                let sweep = scope.spawn(move || {
                    let hook: PathTestHook = Box::new(move |dir| {
                        let reset_lock = dir.join(".cryo/.reset.lock");
                        let first =
                            FileLock::try_lock_exclusive_in_existing_dir(dir, &reset_lock).unwrap();
                        let second =
                            FileLock::try_lock_exclusive_in_existing_dir(dir, &lock_path(dir))
                                .unwrap();
                        assert_eq!(first.is_none(), pause_after_load);
                        assert_eq!(second.is_none(), pause_after_load);
                        drop(second);
                        drop(first);
                        paused_tx.send(()).unwrap();
                        resume_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                    });
                    if pause_after_load {
                        TEST_AFTER_SWEEP_LOAD.with(|cell| *cell.borrow_mut() = Some(hook));
                    } else {
                        TEST_BEFORE_CALL_MUTATION_LOCK.with(|cell| *cell.borrow_mut() = Some(hook));
                    }
                    list_ringing(dir, now + TimeDelta::minutes(20)).unwrap()
                });
                paused_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                if pause_after_load {
                    let (cleaning_tx, cleaning_rx) = mpsc::channel();
                    let cleaning = scope.spawn(move || {
                        cleaning_tx.send(()).unwrap();
                        cleanup(dir, reset);
                    });
                    cleaning_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                    resume_tx.send(()).unwrap();
                    let (_, expired) = sweep.join().unwrap();
                    assert_eq!(expired.len(), 1);
                    cleaning.join().unwrap();
                } else {
                    cleanup(dir, reset);
                    resume_tx.send(()).unwrap();
                    let (ringing, expired) = sweep.join().unwrap();
                    assert!(ringing.is_empty() && expired.is_empty());
                }
            });
            assert!(!dir.join("calls").exists());
            assert!(!dir.join("messages").exists());
        }
    }
}

#[cfg(unix)]
#[test]
fn round77_p2_1_clean_and_reset_replacement_never_deletes_replacement_calls() {
    let now = chrono::Local::now().naive_local();

    // 1. Clean: swap chamber A for chamber B immediately before staging
    //    creation AND immediately before detachment -> chamber B's calls/ MUST
    //    remain completely untouched in both cases.
    for swap_before_detach in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let live = root.path().join("chamber");
        let moved_a = root.path().join("chamber-a-moved");
        let chamber_b = root.path().join("chamber-b");
        std::fs::create_dir_all(&live).unwrap();
        std::fs::create_dir_all(&chamber_b).unwrap();
        let _req_a = ringing(&live, now);
        let req_b = ringing(&chamber_b, now);

        let pin = ChamberDirPin::capture(&live).unwrap();
        let _locks = lifecycle::lock_call_runtime_for_reset(&pin).unwrap();

        let live_h = live.clone();
        let moved_h = moved_a.clone();
        let b_h = chamber_b.clone();
        let swap: Box<dyn FnOnce(&Path)> = Box::new(move |_| {
            std::fs::rename(&live_h, &moved_h).unwrap();
            std::fs::rename(&b_h, &live_h).unwrap();
        });
        if swap_before_detach {
            lifecycle::TEST_BEFORE_CLEAN_DETACH_HOOK.with(|c| *c.borrow_mut() = Some(swap));
        } else {
            lifecycle::TEST_BEFORE_CLEAN_STAGING_HOOK.with(|c| *c.borrow_mut() = Some(swap));
        }

        let err = lifecycle::remove_calls_and_rotate_generation(&pin).unwrap_err();
        assert!(
            format!("{err:#}").contains("changed identity")
                || format!("{err:#}").contains("replaced"),
            "expected identity-mismatch error, got: {err:#}"
        );
        // Chamber B (now at `live`) MUST still have its call request intact.
        let b_after = load_request_from_path(&request_path(&live, &req_b.id)).unwrap();
        assert_eq!(b_after.id, req_b.id);
        assert_eq!(b_after.status, CallRequestStatus::Ringing);
    }

    // 2. Reset (`archive_runtime`): swap chamber A for chamber B immediately
    //    before archiving `calls/` -> fails closed and leaves B's calls/ intact.
    {
        let root = tempfile::tempdir().unwrap();
        let live = root.path().join("chamber");
        let moved_a = root.path().join("chamber-a-moved");
        let chamber_b = root.path().join("chamber-b");
        std::fs::create_dir_all(&live).unwrap();
        std::fs::create_dir_all(&chamber_b).unwrap();
        let _req_a = ringing(&live, now);
        let req_b = ringing(&chamber_b, now);

        let live_h = live.clone();
        let moved_h = moved_a.clone();
        let b_h = chamber_b.clone();
        lifecycle::TEST_BEFORE_ARCHIVE_DETACH_HOOK.with(|c| {
            *c.borrow_mut() = Some(Box::new(move |_| {
                std::fs::rename(&live_h, &moved_h).unwrap();
                std::fs::rename(&b_h, &live_h).unwrap();
            }));
        });

        let err = lifecycle::archive_runtime(&live).unwrap_err();
        assert!(
            format!("{err:#}").contains("changed identity")
                || format!("{err:#}").contains("replaced"),
            "expected identity-mismatch error, got: {err:#}"
        );
        let b_after = load_request_from_path(&request_path(&live, &req_b.id)).unwrap();
        assert_eq!(b_after.id, req_b.id);
        assert!(!live.join("history").exists());
    }
}

#[cfg(unix)]
#[test]
fn round77_p2_2_transient_lock_root_metadata_eio_preserves_recovery_at_both_locks() {
    for lock_index in [0usize, 1usize] {
        let chamber = tempfile::tempdir().unwrap();
        let dir = chamber.path();
        std::fs::write(dir.join("cryo.toml"), "agent = \"/bin/sh\"").unwrap();
        let pin = ChamberDirPin::capture(dir).unwrap();
        let now = chrono::Local::now().naive_local();
        let req = reserved(dir, now);
        let res_id = req.reservation_id.as_deref().unwrap();
        assert!(commit_call_request_claim_at(dir, &req.id, res_id, now).unwrap());
        let generation = lifecycle::chamber_generation_checked(dir).unwrap();

        // Inject transient EIO on the 1st lock (`.reset.lock`) or 2nd lock
        // (`.call-requests.lock`) root metadata check.
        crate::persistence::TEST_FORCE_LOCK_ROOT_META_EIO.with(|c| c.set(Some(lock_index)));
        let err = finish_call_request_checked_with_pin_outcome(
            dir,
            Some(&pin),
            &req.id,
            Some(res_id),
            CallRequestStatus::Completed,
            Some(&generation),
            now,
        )
        .unwrap_err();
        assert!(
            err.chain().any(|c| {
                c.downcast_ref::<std::io::Error>()
                    .and_then(|io| io.raw_os_error())
                    == Some(libc::EIO)
            }),
            "lock_index={lock_index}: expected transient EIO error instead of Skipped, got: {err:#}"
        );
        // Committed claim is still intact and recoverable on the next attempt.
        let outcome = finish_call_request_checked_with_pin_outcome(
            dir,
            Some(&pin),
            &req.id,
            Some(res_id),
            CallRequestStatus::Completed,
            Some(&generation),
            now,
        )
        .unwrap();
        assert!(matches!(outcome, FinishCallRequestOutcome::Finalized(None)));
        assert_eq!(
            load_request_from_path(&request_path(dir, &req.id))
                .unwrap()
                .status,
            CallRequestStatus::Completed
        );
    }
}

#[cfg(unix)]
#[test]
fn round77_p2_3_sweep_and_pinned_save_never_overwrite_external_replacement() {
    let now = chrono::NaiveDate::from_ymd_opt(2026, 1, 1)
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap();

    // 1. Sweep: external replacement of an overdue ringing request after
    //    decision-making load must NOT be overwritten with Missed or emit an
    //    unanswered-call notice.
    {
        let chamber = tempfile::tempdir().unwrap();
        let dir = chamber.path();
        let req = ringing(dir, now);
        let req_id = req.id.clone();
        let mut replacement = req.clone();
        replacement.status = CallRequestStatus::Completed;
        replacement.ended_at = Some(now.format(CALL_TIMESTAMP_FMT).to_string());
        let replacement_json = serde_json::to_string_pretty(&replacement).unwrap();
        TEST_AFTER_SWEEP_LOAD.with(|cell| {
            *cell.borrow_mut() = Some(Box::new(move |chamber_dir| {
                let path = request_path(chamber_dir, &req_id);
                let tmp = chamber_dir.join("calls/requests/.ext-replace.tmp");
                std::fs::write(&tmp, &replacement_json).unwrap();
                std::fs::rename(&tmp, &path).unwrap();
            }));
        });
        let (active, expired) = list_ringing(dir, now + TimeDelta::minutes(20)).unwrap();
        assert!(active.is_empty());
        assert!(expired.is_empty());
        let on_disk = load_request_from_path(&request_path(dir, &req.id)).unwrap();
        assert_eq!(on_disk.status, CallRequestStatus::Completed);
        assert!(!dir.join("messages/inbox").exists());
    }

    // 2. Pinned finalization: external replacement right before CAS save must
    //    return Skipped instead of overwriting the replacement.
    {
        let chamber = tempfile::tempdir().unwrap();
        let dir = chamber.path();
        std::fs::write(dir.join("cryo.toml"), "agent = \"/bin/sh\"").unwrap();
        let pin = ChamberDirPin::capture(dir).unwrap();
        let req = reserved(dir, now);
        let res_id = req.reservation_id.as_deref().unwrap().to_string();
        assert!(commit_call_request_claim_at(dir, &req.id, &res_id, now).unwrap());
        let generation = lifecycle::chamber_generation_checked(dir).unwrap();
        let req_id = req.id.clone();
        let mut replacement = load_request_from_path(&request_path(dir, &req.id)).unwrap();
        replacement.status = CallRequestStatus::Completed;
        replacement.reservation_id = None;
        replacement.ended_at = Some(now.format(CALL_TIMESTAMP_FMT).to_string());
        let replacement_json = serde_json::to_string_pretty(&replacement).unwrap();
        TEST_BEFORE_PINNED_SAVE_HOOK.with(|cell| {
            *cell.borrow_mut() = Some(Box::new(move |chamber_dir| {
                let path = request_path(chamber_dir, &req_id);
                let tmp = chamber_dir.join("calls/requests/.ext-replace.tmp");
                std::fs::write(&tmp, &replacement_json).unwrap();
                std::fs::rename(&tmp, &path).unwrap();
            }));
        });
        let outcome = finish_call_request_checked_with_pin_outcome(
            dir,
            Some(&pin),
            &req.id,
            Some(&res_id),
            CallRequestStatus::Missed,
            Some(&generation),
            now,
        )
        .unwrap();
        assert!(matches!(outcome, FinishCallRequestOutcome::Skipped));
        let on_disk = load_request_from_path(&request_path(dir, &req.id)).unwrap();
        assert_eq!(on_disk.status, CallRequestStatus::Completed);
    }

    // 3. Stale `Creating` cleanup: replacing a stale `Creating` record with a
    //    `Ringing` request after sweep load must NOT unlink the replacement.
    {
        let chamber = tempfile::tempdir().unwrap();
        let dir = chamber.path();
        let staged = stage_call_request(
            dir,
            "Staged",
            "Details",
            &[],
            CallUrgency::Normal,
            now,
            &OutboundCallConfig::default(),
        )
        .unwrap();
        let req_id = staged.id.clone();
        let mut replacement = staged.clone();
        replacement.status = CallRequestStatus::Ringing;
        replacement.expires_at = (now + TimeDelta::minutes(30))
            .format(CALL_TIMESTAMP_FMT)
            .to_string();
        let replacement_json = serde_json::to_string_pretty(&replacement).unwrap();
        TEST_AFTER_SWEEP_LOAD.with(|cell| {
            *cell.borrow_mut() = Some(Box::new(move |chamber_dir| {
                let path = request_path(chamber_dir, &req_id);
                let tmp = chamber_dir.join("calls/requests/.ext-replace.tmp");
                std::fs::write(&tmp, &replacement_json).unwrap();
                std::fs::rename(&tmp, &path).unwrap();
            }));
        });
        let _ = list_ringing(dir, now + TimeDelta::seconds(120)).unwrap();
        let on_disk = load_request_from_path(&request_path(dir, &staged.id)).unwrap();
        assert_eq!(on_disk.status, CallRequestStatus::Ringing);
    }
}

#[test]
fn round77_p2_4_list_ringing_absence_fast_path_never_creates_cryo_dir() {
    let chamber = tempfile::tempdir().unwrap();
    let dir = chamber.path();
    let now = chrono::Local::now().naive_local();
    let (ringing, expired) = list_ringing(dir, now).unwrap();
    assert!(ringing.is_empty());
    assert!(expired.is_empty());
    assert!(
        !dir.join(".cryo").exists(),
        "list_ringing on chamber without calls/requests must not create .cryo/"
    );
    assert!(!dir.join("calls").exists());
}

#[cfg(unix)]
#[test]
fn round77_p3_2_exchange_enoent_from_missing_staging_file_preserves_unreconciled_error() {
    let chamber = tempfile::tempdir().unwrap();
    let dir = chamber.path();
    std::fs::write(dir.join("cryo.toml"), "agent = \"/bin/sh\"").unwrap();
    let pin = ChamberDirPin::capture(dir).unwrap();
    let now = chrono::Local::now().naive_local();
    let req = reserved(dir, now);
    let res_id = req.reservation_id.as_deref().unwrap();
    let generation = lifecycle::chamber_generation_checked(dir).unwrap();

    TEST_AFTER_PINNED_SAVE_BEFORE_VERIFY_HOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(|_| {
            lifecycle::TEST_FORCE_NEXT_PIN_VERIFY_EIO.with(|fault| fault.set(true));
            lifecycle::TEST_REMOVE_CAS_TMP_BEFORE_EXCHANGE.with(|fault| fault.set(true));
        }));
    });
    let err = commit_call_request_claim_checked_with_pin(
        dir,
        Some(&pin),
        &req.id,
        res_id,
        Some(&generation),
    )
    .unwrap_err();
    assert!(
        err.is::<CallClaimUnreconciledError>(),
        "missing staging file during exchange must surface CallClaimUnreconciledError, got: {err:#}"
    );
    assert!(
        format!("{err:#}").contains("staging entry missing"),
        "{err:#}"
    );
    let live = load_request_from_path(&request_path(dir, &req.id)).unwrap();
    assert_eq!(live.status, CallRequestStatus::Claimed);
    assert!(live.reservation_expires_at.is_none());
}

#[cfg(unix)]
#[test]
fn round77_p3_3_aliased_runtime_lock_files_fail_fast_without_deadlock() {
    let chamber = tempfile::tempdir().unwrap();
    let dir = chamber.path();
    let now = chrono::Local::now().naive_local();
    let _req = ringing(dir, now);

    // Replace `.call-requests.lock` with a hard link to `.reset.lock`.
    let reset_lock_path = dir.join(".cryo/.reset.lock");
    let call_lock_path = lock_path(dir);
    std::fs::remove_file(&call_lock_path).unwrap();
    std::fs::hard_link(&reset_lock_path, &call_lock_path).unwrap();

    let pin = ChamberDirPin::capture(dir).unwrap();
    let reset_err = match lifecycle::lock_call_runtime_for_reset(&pin) {
        Ok(_) => panic!("aliased runtime locks must fail fast instead of self-deadlocking"),
        Err(err) => err,
    };
    assert!(
        format!("{reset_err:#}").contains("aliases an already-held runtime lock"),
        "{reset_err:#}"
    );

    let sweep_err = list_ringing(dir, now).unwrap_err();
    assert!(
        format!("{sweep_err:#}").contains("aliases an already-held runtime lock"),
        "{sweep_err:#}"
    );
}

#[cfg(unix)]
#[test]
fn round78_p2_2_ambiguous_rename_enoent_does_not_rotate_generation() {
    // 1. Clean path: remove staging dir right before `renameat` of `calls/` ->
    //    `remove_calls_and_rotate_generation` returns `Err`, generation is
    //    unchanged, and the committed call remains live and finalizable.
    {
        let chamber = tempfile::tempdir().unwrap();
        let dir = chamber.path();
        std::fs::write(dir.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let pin = ChamberDirPin::capture(dir).unwrap();
        let now = chrono::Local::now().naive_local();
        let req = reserved(dir, now);
        let res_id = req.reservation_id.as_deref().unwrap().to_string();
        assert!(commit_call_request_claim_at(dir, &req.id, &res_id, now).unwrap());
        let gen_before = lifecycle::chamber_generation_checked(dir).unwrap();

        lifecycle::TEST_BEFORE_RENAME_CHILD_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(|dst_dir| {
                let _ = std::fs::remove_dir(dst_dir);
            }));
        });
        let err = lifecycle::remove_calls_and_rotate_generation(&pin).unwrap_err();
        assert!(
            format!("{err:#}").contains("destination directory")
                || format!("{err:#}").contains("changed or disappeared"),
            "unexpected error: {err:#}"
        );
        assert_eq!(
            lifecycle::chamber_generation_checked(dir).unwrap(),
            gen_before,
            "generation must not rotate when `calls/` detachment fails with ambiguous ENOENT"
        );
        let outcome = finish_call_request_checked_with_pin_outcome(
            dir,
            Some(&pin),
            &req.id,
            Some(&res_id),
            CallRequestStatus::Completed,
            Some(&gen_before),
            now,
        )
        .unwrap();
        assert!(matches!(outcome, FinishCallRequestOutcome::Finalized(_)));
    }

    // 2. Archive path: remove archive dir right before `renameat` of `calls/` ->
    //    `archive_runtime` returns `Err` and generation stays unchanged.
    {
        let chamber = tempfile::tempdir().unwrap();
        let dir = chamber.path();
        std::fs::write(dir.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let now = chrono::Local::now().naive_local();
        let _req = ringing(dir, now);
        let gen_before = lifecycle::chamber_generation_checked(dir).unwrap();

        lifecycle::TEST_BEFORE_RENAME_CHILD_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(|dst_dir| {
                let _ = std::fs::remove_dir(dst_dir);
            }));
        });
        let err = lifecycle::archive_runtime(dir).unwrap_err();
        assert!(
            format!("{err:#}").contains("destination directory")
                || format!("{err:#}").contains("changed or disappeared"),
            "unexpected error: {err:#}"
        );
        assert_eq!(
            lifecycle::chamber_generation_checked(dir).unwrap(),
            gen_before
        );
        assert!(dir.join("calls/requests").is_dir());
    }
}

#[cfg(unix)]
#[test]
fn round78_p2_5_initial_claim_and_terminal_exchange_undo_eio_reconcile_safely() {
    let now = chrono::Local::now().naive_local();

    // 1. Initial claim with BOTH `TEST_FORCE_DISPLACED_VERIFY_EIO` and
    //    `TEST_FORCE_EXCHANGE_UNDO_EIO` when no concurrent edit occurred:
    //    verifies displaced recovery file matches original snapshot, safely
    //    reconciles back to `Ringing`, and cleans up the recovery temp file.
    {
        let chamber = tempfile::tempdir().unwrap();
        let dir = chamber.path();
        std::fs::write(dir.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let pin = ChamberDirPin::capture(dir).unwrap();
        let req = reserved(dir, now);
        let res_id = req.reservation_id.as_deref().unwrap().to_string();
        let generation = lifecycle::chamber_generation_checked(dir).unwrap();

        lifecycle::TEST_FORCE_DISPLACED_VERIFY_EIO.with(|f| f.set(true));
        lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(true));
        let committed = commit_call_request_claim_checked_with_pin(
            dir,
            Some(&pin),
            &req.id,
            &res_id,
            Some(&generation),
        )
        .unwrap();
        assert!(
            !committed,
            "initial claim encountering exchange verify+undo EIO must reconcile to Ok(false)"
        );
        let live = load_request_from_path(&request_path(dir, &req.id)).unwrap();
        assert_eq!(live.status, CallRequestStatus::Ringing);
        assert!(live.reservation_id.is_none());
    }

    // 2. Initial claim with a CONCURRENT modification before exchange AND
    //    `TEST_FORCE_EXCHANGE_UNDO_EIO`: must NOT overwrite with stale
    //    `Ringing`, preserves displaced recovery file, and returns
    //    `CallClaimUnreconciledError` so the voice session keeps its emergency
    //    finalization guard.
    {
        let chamber = tempfile::tempdir().unwrap();
        let dir = chamber.path();
        std::fs::write(dir.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let pin = ChamberDirPin::capture(dir).unwrap();
        let req = reserved(dir, now);
        let res_id = req.reservation_id.as_deref().unwrap().to_string();
        let generation = lifecycle::chamber_generation_checked(dir).unwrap();

        let mut concurrent = load_request_from_path(&request_path(dir, &req.id)).unwrap();
        concurrent.status = CallRequestStatus::Completed;
        concurrent.reservation_id = None;
        concurrent.ended_at = Some(now.format(CALL_TIMESTAMP_FMT).to_string());
        let concurrent_json = serde_json::to_string_pretty(&concurrent).unwrap();
        let req_id_hook = req.id.clone();
        lifecycle::TEST_BEFORE_PINNED_RENAME_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |req_dir, _fname| {
                // In-place overwrite keeps the inode identical through the
                // pre-exchange fstatat check, so the mismatch is caught by
                // post-exchange `verify_displaced` and enters the undo path.
                let path = req_dir.join(format!("{req_id_hook}.json"));
                std::fs::write(&path, &concurrent_json).unwrap();
                lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(true));
            }));
        });
        let err = commit_call_request_claim_checked_with_pin(
            dir,
            Some(&pin),
            &req.id,
            &res_id,
            Some(&generation),
        )
        .unwrap_err();
        assert!(
            err.is::<CallClaimUnreconciledError>(),
            "failed undo with live staged claim must return CallClaimUnreconciledError, got: {err:#}"
        );
        let live = load_request_from_path(&request_path(dir, &req.id)).unwrap();
        assert_eq!(live.status, CallRequestStatus::Claimed);
        assert!(live.reservation_expires_at.is_none());
        // Displaced concurrent edit is preserved on disk under `calls/requests/`.
        let preserved = std::fs::read_dir(requests_dir(dir))
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| {
                e.file_name().to_string_lossy().contains("cryo-cas")
                    && std::fs::read_to_string(e.path())
                        .map(|s| s.contains("\"completed\""))
                        .unwrap_or(false)
            });
        assert!(
            preserved,
            "displaced concurrent edit must remain preserved on disk"
        );
    }

    // 3. Terminal finalization with `TEST_FORCE_DISPLACED_VERIFY_EIO` +
    //    `TEST_FORCE_EXCHANGE_UNDO_EIO`: reconciles to `Finalized` so the
    //    completion SSE event is never lost.
    {
        let chamber = tempfile::tempdir().unwrap();
        let dir = chamber.path();
        std::fs::write(dir.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let pin = ChamberDirPin::capture(dir).unwrap();
        let req = reserved(dir, now);
        let res_id = req.reservation_id.as_deref().unwrap().to_string();
        assert!(commit_call_request_claim_at(dir, &req.id, &res_id, now).unwrap());
        let generation = lifecycle::chamber_generation_checked(dir).unwrap();

        lifecycle::TEST_FORCE_DISPLACED_VERIFY_EIO.with(|f| f.set(true));
        lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(true));
        let outcome = finish_call_request_checked_with_pin_outcome(
            dir,
            Some(&pin),
            &req.id,
            Some(&res_id),
            CallRequestStatus::Completed,
            Some(&generation),
            now,
        )
        .unwrap();
        assert!(
            matches!(outcome, FinishCallRequestOutcome::Finalized(_)),
            "terminal finalization after verify+undo EIO must reconcile to Finalized, got: {outcome:?}"
        );
        let live = load_request_from_path(&request_path(dir, &req.id)).unwrap();
        assert_eq!(live.status, CallRequestStatus::Completed);
    }
}

#[test]
fn round78_p2_6_pending_unanswered_notice_skips_externally_replaced_request() {
    let chamber = tempfile::tempdir().unwrap();
    let dir = chamber.path();
    let now = chrono::Local::now().naive_local();
    let req = ringing(dir, now);

    // Put a terminal `Missed` record with `unanswered_notified = false` on disk.
    let mut pending = load_request_from_path(&request_path(dir, &req.id)).unwrap();
    pending.status = CallRequestStatus::Missed;
    pending.ended_at = Some(pending.expires_at.clone());
    pending.unanswered_reason = Some(UnansweredReason::Missed);
    pending.unanswered_notified = false;
    std::fs::write(
        request_path(dir, &req.id),
        serde_json::to_string_pretty(&pending).unwrap(),
    )
    .unwrap();

    // Replace it with `Completed` right after sweep load, before delivery.
    let mut completed = pending.clone();
    completed.status = CallRequestStatus::Completed;
    completed.unanswered_reason = None;
    let completed_json = serde_json::to_string_pretty(&completed).unwrap();
    let req_id = req.id.clone();
    TEST_AFTER_SWEEP_LOAD.with(|cell| {
        *cell.borrow_mut() = Some(Box::new(move |chamber_dir| {
            let path = request_path(chamber_dir, &req_id);
            let tmp = chamber_dir.join("calls/requests/.ext-complete.tmp");
            std::fs::write(&tmp, &completed_json).unwrap();
            std::fs::rename(&tmp, &path).unwrap();
        }));
    });

    let _ = list_ringing(dir, now + TimeDelta::minutes(1)).unwrap();
    let on_disk = load_request_from_path(&request_path(dir, &req.id)).unwrap();
    assert_eq!(on_disk.status, CallRequestStatus::Completed);
    assert!(
        !dir.join("messages/inbox").exists()
            || std::fs::read_dir(dir.join("messages/inbox"))
                .unwrap()
                .count()
                == 0,
        "externally replaced Missed -> Completed request must NOT emit an obsolete inbox notice"
    );
}

#[cfg(unix)]
#[test]
fn round78_p2_7_directory_enumeration_eio_fails_closed() {
    let chamber = tempfile::tempdir().unwrap();
    let dir = chamber.path();
    let now = chrono::Local::now().naive_local();
    let _existing = ringing(dir, now);

    // 1. Staging a second call while `calls/requests/` enumeration hits EIO
    //    must fail closed instead of bypassing the one-active-ring guard.
    lifecycle::TEST_FORCE_LIST_DIR_EIO.with(|f| f.set(true));
    let err = stage_call_request(
        dir,
        "Second",
        "Details",
        &[],
        CallUrgency::Normal,
        now,
        &OutboundCallConfig::default(),
    )
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("failed to read directory")
            || format!("{err:#}").contains("Input/output error"),
        "expected directory enumeration error, got: {err:#}"
    );

    // 2. Receipt inspection during unanswered notification delivery must fail
    //    closed on enumeration EIO instead of emitting a duplicate inbox notice.
    let dir_pin = ChamberDirPin::capture(dir).unwrap();
    crate::message::ensure_dirs_in_pin(&dir_pin).unwrap();
    lifecycle::TEST_FORCE_LIST_DIR_EIO.with(|f| f.set(true));
    let err = unanswered_notification_already_written_pinned(&dir_pin, &_existing.id).unwrap_err();
    assert!(
        format!("{err:#}").contains("failed to read directory")
            || format!("{err:#}").contains("Input/output error"),
        "expected directory enumeration error, got: {err:#}"
    );
}

#[test]
fn round78_p2_8_orphan_recovery_propagates_errors_and_respects_cutoff() {
    let now = chrono::Local::now().naive_local();

    // 1. Persistence error during recovery propagates `Err` instead of being
    //    silently swallowed into `Ok(vec![])`.
    {
        let chamber = tempfile::tempdir().unwrap();
        let dir = chamber.path();
        let req = reserved(dir, now);
        let res_id = req.reservation_id.as_deref().unwrap();
        assert!(commit_call_request_claim_at(dir, &req.id, res_id, now).unwrap());

        TEST_BEFORE_PINNED_SAVE_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(|_| {
                lifecycle::TEST_FORCE_NEXT_PIN_VERIFY_EIO.with(|f| f.set(true));
            }));
        });
        let err = recover_orphaned_claims(dir, now).unwrap_err();
        assert!(
            format!("{err:#}").contains("I/O") || format!("{err:#}").contains("verify"),
            "expected propagated persistence error, got: {err:#}"
        );
    }

    // 2. Cutoff-scoped recovery recovers pre-cutoff orphaned claims while
    //    leaving post-cutoff live claims untouched.
    {
        let chamber = tempfile::tempdir().unwrap();
        let dir = chamber.path();
        let cutoff = now;
        let old_time = cutoff - TimeDelta::seconds(30);
        let new_time = cutoff + TimeDelta::seconds(30);

        let old_req = reserved(dir, old_time);
        let old_res = old_req.reservation_id.as_deref().unwrap();
        assert!(commit_call_request_claim_at(dir, &old_req.id, old_res, old_time).unwrap());

        // Write a second `Claimed` record representing a live post-boot session.
        let mut new_req = old_req.clone();
        new_req.id = "postboot1".to_string();
        new_req.claimed_at = Some(new_time.format(CALL_TIMESTAMP_FMT).to_string());
        new_req.expires_at = (new_time + TimeDelta::minutes(10))
            .format(CALL_TIMESTAMP_FMT)
            .to_string();
        std::fs::write(
            request_path(dir, &new_req.id),
            serde_json::to_string_pretty(&new_req).unwrap(),
        )
        .unwrap();

        let pin = ChamberDirPin::capture(dir).unwrap();
        let generation = lifecycle::chamber_generation_checked(dir).unwrap();
        let recovered = recover_orphaned_claims_with_cutoff(
            dir,
            Some(&pin),
            Some(&generation),
            Some(cutoff),
            new_time,
        )
        .unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].id, old_req.id);
        assert_eq!(
            load_request_from_path(&request_path(dir, &old_req.id))
                .unwrap()
                .status,
            CallRequestStatus::Ringing
        );
        assert_eq!(
            load_request_from_path(&request_path(dir, &new_req.id))
                .unwrap()
                .status,
            CallRequestStatus::Claimed,
            "post-cutoff live session claim must remain untouched by deferred startup retry"
        );
    }
}

#[test]
fn round78_p2_10_paired_utc_deadline_does_not_extend_on_later_clock_advance() {
    use chrono::Timelike;
    let chamber = tempfile::tempdir().unwrap();
    let dir = chamber.path();
    let poll_local = chrono::Local::now()
        .naive_local()
        .with_nanosecond(0)
        .unwrap();
    let poll_utc_ms: i64 = 1_700_000_000_000;
    let mut req = ringing(dir, poll_local);
    // Exactly 2 seconds remaining at poll time.
    req.expires_at = (poll_local + TimeDelta::seconds(2))
        .format(CALL_TIMESTAMP_FMT)
        .to_string();

    let deadline_ms = req.expires_at_utc_ms_at(poll_local, poll_utc_ms);
    assert_eq!(deadline_ms, poll_utc_ms + 2_000);

    // If a later chamber stalled polling for 10 seconds, the emit-time check
    // against `emit_utc_ms = poll_utc_ms + 10_000` filters out the expired ring
    // instead of advertising `emit_utc_ms + 2_000`.
    let emit_utc_ms = poll_utc_ms + 10_000;
    assert!(
        deadline_ms <= emit_utc_ms,
        "paired deadline must already be expired at emit time"
    );
}

#[test]
fn round78_p2_11_dismiss_and_decline_handle_expired_ring_consistently() {
    let now = chrono::Local::now().naive_local();
    let after_expiry = now + TimeDelta::minutes(20);

    // 1. Dismissing an overdue `Ringing` request (and an older overdue
    //    `Ringing` request via bulk dismiss) transitions BOTH to `Missed`, sets
    //    `unanswered_reason = Some(Missed)`, and delivers inbox notices.
    {
        let chamber = tempfile::tempdir().unwrap();
        let dir = chamber.path();
        let newer = ringing(dir, now);
        // Write an older expired `Ringing` request alongside it.
        let mut older = newer.clone();
        older.id = "older0001".to_string();
        older.created_at = (now - TimeDelta::minutes(5))
            .format(CALL_TIMESTAMP_FMT)
            .to_string();
        older.expires_at = (now - TimeDelta::minutes(1))
            .format(CALL_TIMESTAMP_FMT)
            .to_string();
        std::fs::write(
            request_path(dir, &older.id),
            serde_json::to_string_pretty(&older).unwrap(),
        )
        .unwrap();

        assert!(dismiss_call_request(dir, &newer.id, after_expiry).unwrap());
        for id in [&newer.id, &older.id] {
            let saved = load_request_from_path(&request_path(dir, id)).unwrap();
            assert_eq!(saved.status, CallRequestStatus::Missed);
            assert!(saved.dismissed);
            assert_eq!(saved.unanswered_reason, Some(UnansweredReason::Missed));
            assert!(
                saved.unanswered_notified,
                "dismissing expired ring {id} must still deliver unanswered inbox notice"
            );
        }
        let inbox_count = std::fs::read_dir(dir.join("messages/inbox"))
            .unwrap()
            .count();
        assert_eq!(inbox_count, 2);
    }

    // 2. Declining an overdue `Ringing` request expires it to `Missed`, delivers
    //    the missed-call inbox notice, and returns `DeclineOutcome::NotRinging`.
    {
        let chamber = tempfile::tempdir().unwrap();
        let dir = chamber.path();
        let req = ringing(dir, now);

        let outcome = decline_call_request(dir, &req.id, after_expiry).unwrap();
        assert!(
            matches!(outcome, DeclineOutcome::NotRinging),
            "declining an already-expired ring must return NotRinging, got: {outcome:?}"
        );
        let saved = load_request_from_path(&request_path(dir, &req.id)).unwrap();
        assert_eq!(saved.status, CallRequestStatus::Missed);
        assert_eq!(saved.unanswered_reason, Some(UnansweredReason::Missed));
        assert!(saved.unanswered_notified);
    }
}

#[cfg(unix)]
#[test]
fn round78_p3_1_hardlinked_daemon_and_reset_locks_fail_fast() {
    let chamber = tempfile::tempdir().unwrap();
    let dir = chamber.path();
    std::fs::create_dir_all(dir.join(".cryo")).unwrap();
    let daemon_lock = lifecycle::daemon_lock_path(dir);
    let reset_lock = dir.join(".cryo/.reset.lock");
    std::fs::write(&daemon_lock, b"").unwrap();
    std::fs::hard_link(&daemon_lock, &reset_lock).unwrap();

    let err = match lifecycle::chamber_reset_lock(dir) {
        Ok(_) => panic!("hard-linked runtime lock must fail fast instead of self-deadlocking"),
        Err(err) => err,
    };
    assert!(
        format!("{err:#}").contains("aliases an already-held runtime lock"),
        "{err:#}"
    );
}

#[test]
fn round78_p3_3_rapid_resets_create_distinct_archive_dirs() {
    let chamber = tempfile::tempdir().unwrap();
    let dir = chamber.path();
    std::fs::write(dir.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();

    std::fs::write(dir.join("cryo.log"), "first run log\n").unwrap();
    let arch1 = lifecycle::archive_runtime(dir).unwrap();
    std::fs::write(dir.join("cryo.log"), "second run log\n").unwrap();
    let arch2 = lifecycle::archive_runtime(dir).unwrap();

    assert_ne!(
        arch1, arch2,
        "two rapid resets in the same second must create distinct archive directories"
    );
    assert_eq!(
        std::fs::read_to_string(arch1.join("cryo.log")).unwrap(),
        "first run log\n"
    );
    assert_eq!(
        std::fs::read_to_string(arch2.join("cryo.log")).unwrap(),
        "second run log\n"
    );
}

#[test]
fn round78_p3_4_claim_call_request_checks_commit_result() {
    let chamber = tempfile::tempdir().unwrap();
    let dir = chamber.path();
    let now = chrono::Local::now().naive_local();
    let req = ringing(dir, now);

    // After reservation succeeds, externally complete the request right before
    // `commit_call_request_claim_at` saves so commit returns `Ok(false)`.
    let req_id = req.id.clone();
    let mut completed = req.clone();
    completed.status = CallRequestStatus::Completed;
    completed.ended_at = Some(now.format(CALL_TIMESTAMP_FMT).to_string());
    let completed_json = serde_json::to_string_pretty(&completed).unwrap();
    TEST_BEFORE_PINNED_SAVE_HOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |chamber_dir| {
            // Only replace once reservation is already written (second save is commit).
            let path = request_path(chamber_dir, &req_id);
            if let Ok(cur) = load_request_from_path(&path) {
                if cur.status == CallRequestStatus::Claimed {
                    let tmp = chamber_dir.join("calls/requests/.ext-done.tmp");
                    std::fs::write(&tmp, &completed_json).unwrap();
                    std::fs::rename(&tmp, &path).unwrap();
                } else {
                    // Re-arm for the commit save right after reservation save.
                    let req_id2 = req_id.clone();
                    let completed_json2 = completed_json.clone();
                    TEST_BEFORE_PINNED_SAVE_HOOK.with(|hook2| {
                        *hook2.borrow_mut() = Some(Box::new(move |chamber_dir2| {
                            let path2 = request_path(chamber_dir2, &req_id2);
                            let tmp2 = chamber_dir2.join("calls/requests/.ext-done.tmp");
                            std::fs::write(&tmp2, &completed_json2).unwrap();
                            std::fs::rename(&tmp2, &path2).unwrap();
                        }));
                    });
                }
            }
        }));
    });

    let outcome = claim_call_request(dir, &req.id, now, false).unwrap();
    assert!(
        matches!(outcome, ClaimOutcome::AlreadyClaimed),
        "claim_call_request must return AlreadyClaimed when commit returns Ok(false), got: {outcome:?}"
    );
}

#[cfg(unix)]
#[test]
fn round79_p2_1_p2_2_p2_3_claim_lease_protects_live_same_second_and_recovers_on_owner_exit() {
    let chamber = tempfile::tempdir().unwrap();
    let dir = chamber.path();
    std::fs::write(dir.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
    let pin = ChamberDirPin::capture(dir).unwrap();
    let now = chrono::Local::now().naive_local();
    let req = ringing(dir, now);
    let generation = lifecycle::chamber_generation_checked(dir).unwrap();

    // Hub 1 reserves WITH a kernel-enforced `CallClaimLease` and commits it.
    let (ClaimOutcome::Claimed(reserved), lease) = reserve_call_request_leased_checked_with_pin(
        dir,
        &pin,
        &req.id,
        Some(&generation),
        60,
        false,
    )
    .unwrap() else {
        panic!("expected leased reservation");
    };
    let lease = lease.expect("expected live CallClaimLease");
    let res_id = reserved.reservation_id.as_deref().unwrap();
    assert!(commit_call_request_claim_checked_with_pin(
        dir,
        Some(&pin),
        &req.id,
        res_id,
        Some(&generation)
    )
    .unwrap());

    // Hub 2 (or a same-second deferred recovery pass) runs `recover_orphaned_claims`
    // AND `list_ringing` while Hub 1 STILL holds `lease`: the live claim MUST NOT
    // be reclaimed even at the exact same second `now`!
    let recovered_live = recover_orphaned_claims(dir, now).unwrap();
    assert!(
        recovered_live.is_empty(),
        "live leased claim must never be recovered while owner holds lease"
    );
    let _ = list_ringing(dir, now).unwrap();
    let still_claimed = load_request_from_path(&request_path(dir, &req.id)).unwrap();
    assert_eq!(still_claimed.status, CallRequestStatus::Claimed);
    assert_eq!(still_claimed.reservation_id.as_deref(), Some(res_id));
    assert!(still_claimed.claim_leased);

    // Hub 1 exits (drops `lease`): dead-lease recovery (used on newly discovered
    // or unarchived chambers, or sweep) immediately reclaims the orphaned claim
    // back to `Ringing` and cleans up its lease file!
    drop(lease);
    let recovered_dead =
        recover_dead_leased_claims(dir, Some(&pin), Some(&generation), now).unwrap();
    assert_eq!(recovered_dead.len(), 1);
    assert_eq!(recovered_dead[0].id, req.id);
    let after = load_request_from_path(&request_path(dir, &req.id)).unwrap();
    assert_eq!(after.status, CallRequestStatus::Ringing);
    assert!(after.reservation_id.is_none());
    assert!(!after.claim_leased);
    assert!(
        !dir.join(format!(".cryo/claims/{res_id}.lock")).exists(),
        "retired claim lease lock file must be cleaned up after recovery"
    );
}

#[test]
fn round79_p2_8_completed_callback_clears_stale_unanswered_reason_without_notice() {
    let chamber = tempfile::tempdir().unwrap();
    let dir = chamber.path();
    std::fs::write(dir.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
    let pin = ChamberDirPin::capture(dir).unwrap();
    let now = chrono::Local::now().naive_local();
    let req = ringing(dir, now);

    // Put a `Missed` record whose earlier unanswered notice failed to deliver.
    let mut missed = load_request_from_path(&request_path(dir, &req.id)).unwrap();
    missed.status = CallRequestStatus::Missed;
    missed.ended_at = Some(missed.expires_at.clone());
    missed.unanswered_reason = Some(UnansweredReason::Missed);
    missed.unanswered_notified = false;
    std::fs::write(
        request_path(dir, &req.id),
        serde_json::to_string_pretty(&missed).unwrap(),
    )
    .unwrap();

    // Operator calls back (`allow_callback = true`), commits, and completes.
    let generation = lifecycle::chamber_generation_checked(dir).unwrap();
    let ClaimOutcome::Claimed(cb) =
        reserve_call_request_checked_with_pin(dir, &pin, &req.id, Some(&generation), 60, true)
            .unwrap()
    else {
        panic!("expected callback reservation");
    };
    let cb_res_id = cb.reservation_id.as_deref().unwrap();
    assert!(commit_call_request_claim_checked_with_pin(
        dir,
        Some(&pin),
        &req.id,
        cb_res_id,
        Some(&generation)
    )
    .unwrap());
    let outcome = finish_call_request_checked_with_pin_outcome(
        dir,
        Some(&pin),
        &req.id,
        Some(cb_res_id),
        CallRequestStatus::Completed,
        Some(&generation),
        now + TimeDelta::seconds(15),
    )
    .unwrap();
    assert!(
        matches!(outcome, FinishCallRequestOutcome::Finalized(None)),
        "completed callback must not emit an obsolete unanswered inbox notice: {outcome:?}"
    );
    let saved = load_request_from_path(&request_path(dir, &req.id)).unwrap();
    assert_eq!(saved.status, CallRequestStatus::Completed);
    assert!(saved.unanswered_reason.is_none());
    assert!(
        !dir.join("messages/inbox").exists()
            || std::fs::read_dir(dir.join("messages/inbox"))
                .unwrap()
                .count()
                == 0
    );
}

#[test]
fn round79_p2_9_conflict_reload_eio_during_staging_propagates_error() {
    let chamber = tempfile::tempdir().unwrap();
    let dir = chamber.path();
    let now = chrono::Local::now().naive_local();
    let req = ringing(dir, now);

    // When `stage_call_request` runs `expire_stale_unlocked` past `req`'s expiry,
    // replace `req` with a fresh ringing request right before CAS save (forcing
    // CAS mismatch -> conflict reload) AND arm `TEST_FORCE_NEXT_PINNED_LOAD_EIO`
    // so the conflict reload hits EIO. Staging MUST return `Err` instead of
    // dropping `req` and bypassing the single-ringing-call rule!
    let req_id = req.id.clone();
    let mut fresh = req.clone();
    fresh.expires_at = (now + TimeDelta::minutes(60))
        .format(CALL_TIMESTAMP_FMT)
        .to_string();
    let fresh_json = serde_json::to_string_pretty(&fresh).unwrap();
    TEST_BEFORE_PINNED_SAVE_HOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |chamber_dir| {
            let path = request_path(chamber_dir, &req_id);
            let tmp = chamber_dir.join("calls/requests/.conflict-ring.tmp");
            std::fs::write(&tmp, &fresh_json).unwrap();
            std::fs::rename(&tmp, &path).unwrap();
            TEST_FORCE_NEXT_PINNED_LOAD_EIO.with(|f| f.set(true));
        }));
    });
    let err = stage_call_request(
        dir,
        "Second call",
        "Must fail closed on conflict reload EIO",
        &[],
        CallUrgency::Normal,
        now + TimeDelta::minutes(20),
        &OutboundCallConfig::default(),
    )
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("I/O") || format!("{err:#}").contains("reloading"),
        "conflict reload EIO must propagate instead of admitting a duplicate call: {err:#}"
    );
}

#[cfg(unix)]
#[test]
fn round79_p2_12_and_p3_2_pinned_todo_rejects_dir_swap_and_empty_timer_resets_cleanly() {
    // 1. R79-P2-12: Directory swap between reading and saving inside
    //    `TodoFile::add_in_pin` must fail and leave replacement chamber B's
    //    `todo.json` completely untouched!
    {
        let ws = tempfile::tempdir().unwrap();
        let ch_a = ws.path().join("a");
        let ch_b = ws.path().join("b");
        let displaced_a = ws.path().join("a-displaced");
        std::fs::create_dir_all(&ch_a).unwrap();
        std::fs::create_dir_all(&ch_b).unwrap();
        let b_todo_content = r#"[{"id":1,"text":"keep B todo","done":false,"claimed":false,"at":"2099-01-01T00:00","created":"unknown"}]"#;
        std::fs::write(ch_b.join("todo.json"), b_todo_content).unwrap();

        let pin_a = ChamberDirPin::capture(&ch_a).unwrap();
        let ch_a_move = ch_a.clone();
        let ch_b_move = ch_b.clone();
        crate::todo::TEST_BEFORE_PINNED_TODO_SAVE_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |_| {
                std::fs::rename(&ch_a_move, &displaced_a).unwrap();
                std::fs::rename(&ch_b_move, &ch_a_move).unwrap();
            }));
        });
        let err = crate::todo::TodoFile::add_in_pin(
            &pin_a,
            "A todo".into(),
            "2099-02-01T00:00".into(),
            Some("op-1".into()),
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("changed identity") || format!("{err:#}").contains("moved"),
            "unexpected error on directory swap during pinned todo add: {err:#}"
        );
        assert_eq!(
            std::fs::read_to_string(ch_a.join("todo.json")).unwrap(),
            b_todo_content,
            "replacement chamber B's todo.json must remain untouched"
        );
    }

    // 2. R79-P3-2: Empty / whitespace-only `timer.json` must not cause
    //    `reset_chamber` to fail after service uninstallation.
    {
        let ws = tempfile::tempdir().unwrap();
        let chamber = ws.path().join("empty-timer");
        std::fs::create_dir_all(&chamber).unwrap();
        std::fs::write(chamber.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        std::fs::write(chamber.join("timer.json"), "   \n").unwrap();
        let archive = lifecycle::reset_chamber(&chamber).unwrap();
        assert!(archive.is_dir());
    }
}

#[cfg(unix)]
#[test]
fn round80_p1_2_interrupted_reset_marker_completes_before_writes_and_start() {
    use crate::channel::store::MessageStore;

    let ws = tempfile::tempdir().unwrap();
    let chamber = ws.path().join("alpha");
    std::fs::create_dir_all(&chamber).unwrap();
    std::fs::write(chamber.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
    std::fs::write(chamber.join("plan.md"), "# Plan\n").unwrap();
    MessageStore::new(chamber.clone()).ensure_dirs().unwrap();
    let old_msg = crate::message::Message {
        from: "human".into(),
        subject: "pre-reset".into(),
        body: "old message".into(),
        timestamp: chrono::Local::now().naive_local(),
        metadata: std::collections::BTreeMap::new(),
        is_question: false,
    };
    MessageStore::new(chamber.clone())
        .send_in(&old_msg)
        .unwrap();
    crate::todo::TodoFile::new(chamber.join("todo.json"))
        .add("old todo".into(), "2099-01-01T00:00".into())
        .unwrap();
    let old_gen = lifecycle::chamber_generation_checked(&chamber).unwrap();
    let pin = ChamberDirPin::capture(&chamber).unwrap();

    // 1. Interrupt reset right after persisting `reset-in-progress.json`
    //    (generation rotated, but `messages/` and `todo.json` NOT yet moved!).
    lifecycle::TEST_FAIL_RESET_AFTER_MARKER_WRITE.with(|f| f.set(true));
    assert!(lifecycle::archive_runtime(&chamber).is_err());
    assert!(chamber.join(".cryo/reset-in-progress.json").is_file());
    assert!(
        !MessageStore::new(chamber.clone())
            .read_inbox_readonly_named()
            .unwrap()
            .is_empty(),
        "pre-reset inbox must still be present right after early interruption"
    );

    // A stale pre-reset writer MUST complete the interrupted reset and fail
    // with Conflict instead of writing into the new generation.
    let stale_err = lifecycle::PinnedChamberWriteGuard::acquire_from_pin(&pin, &old_gen)
        .err()
        .expect("stale pre-reset writer must conflict");
    assert!(
        matches!(stale_err, lifecycle::PinnedChamberWriteError::Conflict(_)),
        "expected Conflict, got {stale_err:?}"
    );
    assert!(
        !chamber.join(".cryo/reset-in-progress.json").exists(),
        "interrupted reset marker must be cleared by recovery barrier"
    );
    assert!(
        MessageStore::new(chamber.clone())
            .read_inbox_readonly_named()
            .unwrap()
            .is_empty(),
        "pre-reset inbox must have been archived"
    );
    assert!(crate::todo::TodoFile::new(chamber.join("todo.json"))
        .items()
        .unwrap()
        .is_empty());

    // 2. Interrupt a SECOND reset right after marker write, then run a fresh
    //    CLI-style write (`complete_interrupted_reset_if_any` + pinned guard +
    //    inbox write) followed by startup `prepare_start`: the newly
    //    acknowledged post-reset message MUST survive (never archived away!).
    MessageStore::new(chamber.clone())
        .send_in(&old_msg)
        .unwrap();
    lifecycle::TEST_FAIL_RESET_AFTER_MARKER_WRITE.with(|f| f.set(true));
    assert!(lifecycle::archive_runtime(&chamber).is_err());
    assert!(chamber.join(".cryo/reset-in-progress.json").is_file());

    assert!(lifecycle::complete_interrupted_reset_if_any(&chamber).unwrap());
    let post_gen = lifecycle::chamber_generation_checked(&chamber).unwrap();
    let guard = lifecycle::PinnedChamberWriteGuard::acquire_from_pin(&pin, &post_gen).unwrap();
    let new_msg = crate::message::Message {
        from: "human".into(),
        subject: "post-reset".into(),
        body: "must survive startup".into(),
        timestamp: chrono::Local::now().naive_local(),
        metadata: std::collections::BTreeMap::new(),
        is_question: false,
    };
    MessageStore::write_inbox_in_pin(&guard.dir_pin, &new_msg).unwrap();
    drop(guard);

    let _prepared = lifecycle::prepare_start(&chamber, lifecycle::StartOptions::default()).unwrap();
    let surviving = MessageStore::new(chamber.clone())
        .read_inbox_readonly_named()
        .unwrap();
    assert_eq!(surviving.len(), 1);
    assert_eq!(surviving[0].1.subject, "post-reset");
}

#[test]
fn round80_p1_3_large_todo_history_above_1mb_works_across_add_claim_complete_retry() {
    let ws = tempfile::tempdir().unwrap();
    let chamber = ws.path().join("large-todos");
    std::fs::create_dir_all(&chamber).unwrap();
    let todo_path = chamber.join("todo.json");

    // Seed a completed TODO history exceeding 1.2 MiB (above 1 MiB host-config limit).
    let filler = "x".repeat(4_000);
    let mut seed_items = Vec::new();
    for id in 1..=320u32 {
        seed_items.push(crate::todo::TodoItem {
            id,
            text: format!("historical completed task #{id}: {filler}"),
            done: true,
            claimed: false,
            claim_owner: None,
            at: "2026-01-01T00:00".into(),
            created: "2026-01-01T00:00:00".into(),
            op_id: None,
        });
    }
    let seeded_json = serde_json::to_string(&seed_items).unwrap();
    assert!(
        seeded_json.len() as u64 > crate::persistence::MAX_CONFIG_FILE_BYTES,
        "test seed must exceed 1 MiB host-config limit (got {} bytes)",
        seeded_json.len()
    );
    std::fs::write(&todo_path, seeded_json).unwrap();

    let todo_file = crate::todo::TodoFile::new(todo_path);
    let pin = ChamberDirPin::capture(&chamber).unwrap();

    assert_eq!(todo_file.items().unwrap().len(), 320);

    // Pinned add + op_id lookup above 1 MiB must succeed.
    let pinned_id = crate::todo::TodoFile::add_in_pin(
        &pin,
        "Pinned due task".into(),
        "2026-06-01T10:00".into(),
        Some("op-large-1".into()),
    )
    .unwrap();
    assert_eq!(pinned_id, 321);
    let found = crate::todo::TodoFile::find_by_op_id_in_pin(&pin, "op-large-1")
        .unwrap()
        .expect("op_id receipt must be readable above 1 MiB");
    assert_eq!(found.id, 321);

    // Ordinary add + claim + complete + crash-retry above 1 MiB must all work.
    let retry_id = todo_file
        .add("Crash retry task".into(), "2026-06-01T10:00".into())
        .unwrap();
    assert_eq!(retry_id, 322);
    let now = chrono::NaiveDate::from_ymd_opt(2026, 6, 1)
        .unwrap()
        .and_hms_opt(10, 5, 0)
        .unwrap();
    let claimed = todo_file.claim_due_for(&now, "wake-1").unwrap();
    assert_eq!(claimed.len(), 2);

    // Complete first claimed wake, then add another and test crash reschedule.
    let completed = todo_file.complete_claimed_for("wake-1").unwrap();
    assert_eq!(completed.len(), 2);

    let crash_id = todo_file
        .add("Will crash".into(), "2026-06-01T10:00".into())
        .unwrap();
    assert_eq!(crash_id, 323);
    assert_eq!(todo_file.claim_due_for(&now, "wake-2").unwrap().len(), 1);
    let rescheduled = todo_file
        .reschedule_claimed_for_after_crash(now, Some("wake-2"))
        .unwrap();
    assert_eq!(rescheduled.len(), 1);
    assert_eq!(todo_file.items().unwrap().len(), 324);
}

#[cfg(unix)]
#[test]
fn round80_p2_4_interrupted_cas_isolation_fails_closed_and_recovers() {
    let state_home = tempfile::tempdir().unwrap();
    let _state = crate::test_support::EnvVarGuard::set_path("XDG_STATE_HOME", state_home.path());
    let ws = tempfile::tempdir().unwrap();
    let chamber = ws.path().join("cas-crash");
    std::fs::create_dir_all(&chamber).unwrap();
    std::fs::write(chamber.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
    crate::registry::remember_chamber(&chamber).unwrap();

    // Simulate a crash between isolation and publication for `todo.json`:
    // `todo.json` is absent while `.cryo-cas-iso-todo.json/item` holds original.
    let orig_todo = r#"[{"id":1,"text":"preserved todo","done":false,"claimed":false,"at":"2099-01-01T00:00","created":"unknown"}]"#;
    let todo_iso = chamber.join(lifecycle::cas_isolation_dir_name("todo.json"));
    std::fs::create_dir_all(&todo_iso).unwrap();
    std::fs::write(todo_iso.join("item"), orig_todo).unwrap();

    let todo_file = crate::todo::TodoFile::new(chamber.join("todo.json"));
    assert!(
        todo_file.items().is_err(),
        "interrupted CAS isolation for todo.json MUST fail closed instead of returning empty list"
    );
    let pin = ChamberDirPin::capture(&chamber).unwrap();
    assert!(
        pin.read_child_file_with_id_and_mode_bounded(
            "todo.json",
            crate::persistence::MAX_TODO_ADMIT_BYTES
        )
        .is_err(),
        "pinned reader must also fail closed on interrupted CAS isolation"
    );

    // Locked recovery restores `todo.json` cleanly and removes the isolation dir.
    assert!(pin.recover_interrupted_cas_in_pin("todo.json").unwrap());
    assert!(!todo_iso.exists());
    let restored = todo_file.items().unwrap();
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].text, "preserved todo");

    // Simulate interrupted CAS isolation for `cryo.toml`: `registry::list_checked`
    // MUST NOT prune the chamber entry and MUST report `had_error = true`.
    let cfg_iso = chamber.join(lifecycle::cas_isolation_dir_name("cryo.toml"));
    std::fs::create_dir_all(&cfg_iso).unwrap();
    std::fs::rename(chamber.join("cryo.toml"), cfg_iso.join("item")).unwrap();
    let (entries, had_error) = crate::registry::list_checked().unwrap();
    assert!(
        had_error,
        "interrupted CAS for cryo.toml must set had_error"
    );
    assert!(entries.is_empty());

    // After restoring `cryo.toml`, the unpruned registry entry reappears!
    assert!(pin.recover_interrupted_cas_in_pin("cryo.toml").unwrap());
    let (entries_after, had_error_after) = crate::registry::list_checked().unwrap();
    assert!(!had_error_after);
    assert_eq!(entries_after.len(), 1);
}

#[cfg(unix)]
#[test]
fn round80_p2_9_sweep_propagates_uncertain_cas_publication_error() {
    // 1. Pre-publication journal sync failure during sweep CAS inside
    //    `stage_call_request` MUST propagate the sync/I/O error and refuse to
    //    admit a duplicate call request.
    {
        let ws = tempfile::tempdir().unwrap();
        let dir = ws.path();
        std::fs::write(dir.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let now = chrono::Local::now().naive_local();
        let _req = reserved(dir, now);

        lifecycle::TEST_FORCE_JOURNAL_SYNC_EIO.with(|f| f.set(true));
        let err = stage_call_request(
            dir,
            "Duplicate Call",
            "Must not be admitted when sweep CAS journal sync failed",
            &[],
            CallUrgency::Normal,
            now + TimeDelta::minutes(2),
            &OutboundCallConfig {
                min_interval_secs: 0,
                ..Default::default()
            },
        )
        .unwrap_err();
        lifecycle::TEST_FORCE_JOURNAL_SYNC_EIO.with(|f| f.set(false));
        assert!(
            format!("{err:#}").contains("sync")
                || format!("{err:#}").contains("I/O")
                || format!("{err:#}").contains("journal"),
            "expected sweep CAS journal sync error to propagate, got: {err:#}"
        );
        let all = load_all_unlocked(dir);
        assert_eq!(
            all.len(),
            1,
            "failed sweep CAS must never admit a duplicate call request"
        );
    }

    // 2. Transient `PostRenameSyncError` on an unexpired reservation expiry
    //    (restoring `Claimed` -> `Ringing` at `now + 70s`): `commit_cas`
    //    completes `sync_dir()`, updates the snapshot to `Ringing`, and
    //    `stage_call_request` refuses the duplicate because a call is ringing!
    {
        let ws = tempfile::tempdir().unwrap();
        let dir = ws.path();
        std::fs::write(dir.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let now = chrono::Local::now().naive_local();
        let req = reserved(dir, now);

        lifecycle::TEST_FORCE_POST_RENAME_SYNC_EIO.with(|f| f.set(true));
        let err = stage_call_request(
            dir,
            "Duplicate Call",
            "Must not be admitted when sweep restored active Ringing",
            &[],
            CallUrgency::Normal,
            now + TimeDelta::seconds(70),
            &OutboundCallConfig {
                min_interval_secs: 0,
                ..Default::default()
            },
        )
        .unwrap_err();
        lifecycle::TEST_FORCE_POST_RENAME_SYNC_EIO.with(|f| f.set(false));
        assert!(
            format!("{err:#}").to_lowercase().contains("ringing"),
            "expected duplicate rejection because reconciled sweep restored Ringing, got: {err:#}"
        );
        let all = load_all_unlocked(dir);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].id, req.id);
        assert_eq!(all[0].status, CallRequestStatus::Ringing);
    }
}

#[cfg(unix)]
#[test]
fn round81_p1_2_reset_and_clean_reconcile_pre_and_post_publish_isolated_todos() {
    // 1. Pre-publish isolation: `.cryo-cas-iso-todo.json/item` holds old list,
    //    canonical `todo.json` absent -> `archive_runtime` reconciles, archives
    //    it into history, and removes `.cryo-cas-iso-todo.json` so it can NEVER
    //    resurrect into the new generation.
    {
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("pre-pub");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let iso = ch.join(lifecycle::cas_isolation_dir_name("todo.json"));
        std::fs::create_dir_all(&iso).unwrap();
        std::fs::write(
            iso.join("item"),
            r#"[{"id":1,"text":"old gen todo","done":false,"claimed":false,"at":"2099-01-01T00:00","created":"unknown"}]"#,
        )
        .unwrap();

        let archive = lifecycle::archive_runtime(&ch).unwrap();
        assert!(
            !iso.exists(),
            "reset must remove pre-publish TODO isolation dir"
        );
        assert!(archive.join("todo.json").is_file());
        let pin = ChamberDirPin::capture(&ch).unwrap();
        assert!(!pin.recover_interrupted_cas_in_pin("todo.json").unwrap());
        assert!(crate::todo::TodoFile::new(ch.join("todo.json"))
            .items()
            .unwrap()
            .is_empty());
    }

    // 2. Post-publish-before-cleanup isolation: canonical `todo.json` holds
    //    newer list AND `.cryo-cas-iso-todo.json/item` still holds older
    //    predecessor -> `archive_runtime` removes `.cryo-cas-iso-todo.json`
    //    BEFORE archiving canonical `todo.json`, preventing predecessor
    //    resurrection!
    {
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("post-pub");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        std::fs::write(
            ch.join("todo.json"),
            r#"[{"id":1,"text":"newer canonical","done":false,"claimed":false,"at":"2099-01-01T00:00","created":"unknown"}]"#,
        )
        .unwrap();
        let iso = ch.join(lifecycle::cas_isolation_dir_name("todo.json"));
        std::fs::create_dir_all(&iso).unwrap();
        std::fs::write(
            iso.join("item"),
            r#"[{"id":1,"text":"older predecessor","done":false,"claimed":false,"at":"2099-01-01T00:00","created":"unknown"}]"#,
        )
        .unwrap();

        let archive = lifecycle::archive_runtime(&ch).unwrap();
        assert!(
            !iso.exists(),
            "reset must remove post-publish TODO isolation dir"
        );
        assert!(std::fs::read_to_string(archive.join("todo.json"))
            .unwrap()
            .contains("newer canonical"));
        assert!(crate::todo::TodoFile::new(ch.join("todo.json"))
            .items()
            .unwrap()
            .is_empty());
    }
}

#[test]
fn round81_p1_3_todo_at_exact_admission_boundary_claims_retries_and_restarts_cleanly() {
    struct ResetLimitGuard;
    impl Drop for ResetLimitGuard {
        fn drop(&mut self) {
            crate::todo::TEST_MAX_TODO_ADMIT_BYTES.with(|c| c.set(None));
        }
    }
    let _reset = ResetLimitGuard;

    let ws = tempfile::tempdir().unwrap();
    let ch = ws.path().join("boundary");
    std::fs::create_dir_all(&ch).unwrap();
    let todo_path = ch.join("todo.json");
    let todo = crate::todo::TodoFile::new(todo_path.clone());
    let pin = ChamberDirPin::capture(&ch).unwrap();

    // Seed one due TODO and set the admission limit to its EXACT serialized size.
    let id = todo
        .add("Exact boundary task".into(), "2026-06-01T10:00".into())
        .unwrap();
    assert_eq!(id, 1);
    let exact_len = std::fs::metadata(&todo_path).unwrap().len();
    crate::todo::TEST_MAX_TODO_ADMIT_BYTES.with(|c| c.set(Some(exact_len)));

    // 1. Brand-new user TODO additions beyond the admission cap MUST fail closed
    //    while preserving the existing file.
    assert!(todo
        .add("Over cap ordinary".into(), "2026-06-01T11:00".into())
        .is_err());
    assert!(crate::todo::TodoFile::add_in_pin(
        &pin,
        "Over cap pinned".into(),
        "2026-06-01T11:00".into(),
        Some("op-over".into())
    )
    .is_err());

    // 2. Mandatory daemon transitions MUST succeed even though they push
    //    `todo.json` strictly ABOVE the admission limit!
    let now = chrono::NaiveDate::from_ymd_opt(2026, 6, 1)
        .unwrap()
        .and_hms_opt(10, 5, 0)
        .unwrap();
    let claimed = todo.claim_due_for(&now, "wake-owner-uuid-12345").unwrap();
    assert_eq!(claimed.len(), 1);
    assert!(
        std::fs::metadata(&todo_path).unwrap().len() > exact_len,
        "claiming with claim_owner must exceed the exact admission boundary"
    );

    // Crash rescheduling appends a brand-new retry item while retaining original!
    let retry_ids = todo
        .reschedule_claimed_for_after_crash(now, Some("wake-owner-uuid-12345"))
        .unwrap();
    assert_eq!(retry_ids, vec![2]);

    // Simulated restart reload (`items()`) + claiming and completing the retry
    // item above the admission boundary MUST all succeed!
    let reloaded = crate::todo::TodoFile::new(todo_path.clone())
        .items()
        .unwrap();
    assert_eq!(reloaded.len(), 2);
    let later = now + TimeDelta::minutes(10);
    let claimed_retry = todo.claim_due_for(&later, "wake-owner-retry").unwrap();
    assert_eq!(claimed_retry.len(), 1);
    assert_eq!(claimed_retry[0].id, 2);
    let completed = todo.complete_claimed_for("wake-owner-retry").unwrap();
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].id, 2);
}

#[cfg(unix)]
#[test]
fn round81_p2_4_isolated_ringing_request_recovered_before_sweep_and_admission() {
    let ws = tempfile::tempdir().unwrap();
    let dir = ws.path();
    std::fs::write(dir.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
    let now = chrono::Local::now().naive_local();
    let req = ringing(dir, now);

    // Simulate a crash between isolation and publish for `<id>.json`:
    // canonical file absent, isolated original inside `.cryo-cas-iso-<id>.json/item`.
    let req_dir = requests_dir(dir);
    let file_name = format!("{}.json", req.id);
    let iso_dir = req_dir.join(lifecycle::cas_isolation_dir_name(&file_name));
    std::fs::create_dir_all(&iso_dir).unwrap();
    std::fs::rename(req_dir.join(&file_name), iso_dir.join("item")).unwrap();
    assert!(!req_dir.join(&file_name).exists());

    // Attempting to stage a new call MUST recover the isolated ringing request
    // first and REFUSE to admit a duplicate ringing call!
    let err = stage_call_request(
        dir,
        "Duplicate Call",
        "Must see isolated ringing call",
        &[],
        CallUrgency::Normal,
        now + TimeDelta::seconds(5),
        &OutboundCallConfig {
            min_interval_secs: 0,
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("already ringing"),
        "stage_call_request must recover isolated ringing request before admission: {err:#}"
    );
    assert!(req_dir.join(&file_name).is_file());
    assert!(!iso_dir.exists());
    let (active, _) = list_ringing(dir, now + TimeDelta::seconds(5)).unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].id, req.id);
}

#[cfg(unix)]
#[test]
fn round82_p2_1_public_reset_and_stop_recover_pre_publish_isolated_timer() {
    let ws = tempfile::tempdir().unwrap();
    let ch = ws.path().join("isolated-timer");
    std::fs::create_dir_all(&ch).unwrap();
    std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
    let iso = ch.join(lifecycle::cas_isolation_dir_name("timer.json"));
    std::fs::create_dir_all(&iso).unwrap();
    std::fs::write(iso.join("item"), r#"{"session_number":4,"pid":null}"#).unwrap();
    assert!(!ch.join("timer.json").exists());

    // Public `reset_chamber` goes through `stop_chamber_locked_with_pin_and_preflight`
    // BEFORE `archive_runtime`: it MUST recover the isolated timer cleanly and
    // archive it without failing!
    let archive = lifecycle::reset_chamber(&ch).unwrap();
    assert!(!iso.exists(), "reset must remove isolated timer dir");
    assert!(archive.join("timer.json").is_file());
    assert!(!ch.join("timer.json").exists());
}

#[cfg(unix)]
#[test]
fn round82_p2_3_isolated_config_under_contention_never_discards_finalization() {
    let ws = tempfile::tempdir().unwrap();
    let ch = ws.path().join("cfg-contended");
    std::fs::create_dir_all(ch.join(".cryo")).unwrap();
    std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
    let pin = ChamberDirPin::capture(&ch).unwrap();
    let now = chrono::Local::now().naive_local();
    let req = ringing(&ch, now);
    let generation = lifecycle::chamber_generation_checked(&ch).unwrap();
    let ClaimOutcome::Claimed(reserved) =
        reserve_call_request(&ch, &req.id, now, 60, false).unwrap()
    else {
        panic!("expected Claimed");
    };
    let res_id = reserved.reservation_id.clone().unwrap();
    assert!(commit_call_request_claim_checked_with_pin(
        &ch,
        Some(&pin),
        &req.id,
        &res_id,
        Some(&generation),
    )
    .unwrap());

    // Isolate `cryo.toml` AND hold `.cryo/.config.lock` (simulating live
    // fallback settings update): finalizer MUST return retryable `Err`, NEVER
    // `Ok(Skipped)`!
    let cfg_lock = crate::persistence::FileLock::lock_exclusive_in_existing_dir(
        &ch,
        &ch.join(".cryo").join(".config.lock"),
    )
    .unwrap();
    let iso = ch.join(lifecycle::cas_isolation_dir_name("cryo.toml"));
    std::fs::create_dir_all(&iso).unwrap();
    std::fs::rename(ch.join("cryo.toml"), iso.join("item")).unwrap();

    let mut progress = FinalizationProgress::default();
    let err = finish_call_request_with_progress(
        &ch,
        Some(&pin),
        &req.id,
        Some(&res_id),
        CallRequestStatus::Completed,
        Some(&generation),
        now,
        &mut progress,
    )
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("config update"),
        "expected retryable config-lock contention error, got: {err:#}"
    );
    assert_eq!(
        load_request_from_path(&request_path(&ch, &req.id))
            .unwrap()
            .status,
        CallRequestStatus::Claimed
    );

    // Release `.config.lock` (leaving crashed isolation on disk): retry MUST
    // recover `cryo.toml` under `.reset.lock -> .config.lock` and finalize
    // `Completed` cleanly!
    drop(cfg_lock);
    let outcome = finish_call_request_with_progress(
        &ch,
        Some(&pin),
        &req.id,
        Some(&res_id),
        CallRequestStatus::Completed,
        Some(&generation),
        now,
        &mut progress,
    )
    .unwrap();
    assert!(matches!(outcome, FinishCallRequestOutcome::Finalized(None)));
    assert!(ch.join("cryo.toml").is_file());
    assert_eq!(
        load_request_from_path(&request_path(&ch, &req.id))
            .unwrap()
            .status,
        CallRequestStatus::Completed
    );
}

#[cfg(unix)]
#[test]
fn round82_p2_8_pending_reset_marker_blocks_locked_call_reserve_commit_release_finish() {
    let ws = tempfile::tempdir().unwrap();
    let ch = ws.path().join("pending-reset-calls");
    std::fs::create_dir_all(ch.join(".cryo")).unwrap();
    std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
    let pin = ChamberDirPin::capture(&ch).unwrap();
    let generation = lifecycle::chamber_generation_checked(&ch).unwrap();
    let now = chrono::Local::now().naive_local();

    // Create the reserved request first so it moves out of `Ringing` before
    // staging a second ringing request.
    let res_req = reserved(&ch, now);
    let res_id = res_req.reservation_id.clone().unwrap();
    let ch_ring = ws.path().join("pending-reset-ring");
    std::fs::create_dir_all(ch_ring.join(".cryo")).unwrap();
    std::fs::write(ch_ring.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
    let pin_ring = ChamberDirPin::capture(&ch_ring).unwrap();
    let gen_ring = lifecycle::chamber_generation_checked(&ch_ring).unwrap();
    let ring_req = ringing(&ch_ring, now);

    // Plant an interrupted reset marker BEFORE generation rotation in both!
    for dir in [&ch, &ch_ring] {
        std::fs::write(
            dir.join(".cryo").join("reset-in-progress.json"),
            r#"{"archive_name":"2026-06-01_12-00-00","generation_rotated":false}"#,
        )
        .unwrap();
    }

    // 1. Reserve rejects with CallRequestChamberChangedError.
    let res_err = reserve_call_request_leased_checked_with_pin(
        &ch_ring,
        &pin_ring,
        &ring_req.id,
        Some(gen_ring.as_str()),
        60,
        false,
    )
    .unwrap_err();
    assert!(res_err
        .downcast_ref::<CallRequestChamberChangedError>()
        .is_some());

    // 2. Commit returns Ok(false).
    assert!(!commit_call_request_claim_checked_with_pin(
        &ch,
        Some(&pin),
        &res_req.id,
        &res_id,
        Some(generation.as_str()),
    )
    .unwrap());

    // 3. Release returns NotMatching.
    assert!(matches!(
        release_call_request_reservation_checked_with_pin(
            &ch,
            Some(&pin),
            &res_req.id,
            &res_id,
            Some(generation.as_str()),
            Some(now),
        )
        .unwrap(),
        ReleaseOutcome::NotMatching
    ));

    // 4. Finalize returns Skipped.
    let mut progress = FinalizationProgress::default();
    assert!(matches!(
        finish_call_request_with_progress(
            &ch,
            Some(&pin),
            &res_req.id,
            Some(&res_id),
            CallRequestStatus::Completed,
            Some(&generation),
            now,
            &mut progress,
        )
        .unwrap(),
        FinishCallRequestOutcome::Skipped
    ));
}

#[cfg(unix)]
#[test]
fn round82_p2_9_p2_10_p2_11_p2_12_displacement_journal_large_utf8_readonly_and_cleanup() {
    let ws = tempfile::tempdir().unwrap();
    let ch = ws.path().join("disp-journal");
    std::fs::create_dir_all(&ch).unwrap();
    std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
    let pin = ChamberDirPin::capture(&ch).unwrap();
    let now = chrono::Local::now().naive_local();

    // 1. R82-P2-11: Large valid Unicode brief (4,000 4-byte chars) + 12 distinct
    //    512-char file paths (~40 KiB JSON -> previously >324 KiB as Vec<u8>
    //    exceeding 256 KiB reader cap!).
    let big_brief = "🧪".repeat(4_000);
    let big_files: Vec<String> = (0..12)
        .map(|i| format!("dir_{i:02}/{}.rs", "a".repeat(500)))
        .collect();
    let req = create_call_request(
        &ch,
        "Large UTF-8 payload",
        &big_brief,
        &big_files,
        CallUrgency::Normal,
        now,
        &OutboundCallConfig {
            min_interval_secs: 0,
            ring_timeout_secs: 120,
            ..Default::default()
        },
    )
    .unwrap();
    let generation = lifecycle::chamber_generation_checked(&ch).unwrap();
    let ClaimOutcome::Claimed(reserved) =
        reserve_call_request(&ch, &req.id, now, 60, false).unwrap()
    else {
        panic!("expected Claimed");
    };
    let res_id = reserved.reservation_id.clone().unwrap();
    assert!(commit_call_request_claim_checked_with_pin(
        &ch,
        Some(&pin),
        &req.id,
        &res_id,
        Some(&generation),
    )
    .unwrap());

    let mut competing = load_request_from_path(&request_path(&ch, &req.id)).unwrap();
    competing.status = CallRequestStatus::Completed;
    competing.reservation_id = None;
    competing.claim_leased = false;
    competing.ended_at = Some(now.format("%Y-%m-%dT%H:%M:%S").to_string());
    let competing_json = serde_json::to_string_pretty(&competing).unwrap();
    let req_path = request_path(&ch, &req.id);
    let target_name = format!("{}.json", req.id);
    lifecycle::TEST_BEFORE_PINNED_RENAME_HOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |_, fname| {
            if fname == target_name {
                std::fs::write(&req_path, &competing_json).unwrap();
                lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(true));
                TEST_FORCE_NEXT_DISPLACED_READ_EIO.with(|f| f.set(true));
            }
        }));
    });

    let mut progress = FinalizationProgress::default();
    let first_err = finish_call_request_with_progress(
        &ch,
        Some(&pin),
        &req.id,
        Some(&res_id),
        CallRequestStatus::Missed,
        Some(&generation),
        now,
        &mut progress,
    )
    .unwrap_err();
    lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(false));
    TEST_FORCE_NEXT_DISPLACED_READ_EIO.with(|f| f.set(false));
    assert!(format!("{first_err:#}").contains("displaced recovery"));

    let marker_path = requests_dir(&ch).join(format!(".cryo-displaced-{}.json", req.id));
    assert!(marker_path.is_file());

    // 2. R82-P2-12: While the displacement marker is pending with a stranded
    //    staged `Missed` at `<id>.json`, ALL read-only APIs MUST exclude `<id>`
    //    (never exposing a false missed-call badge!).
    assert!(
        peek_call_request(&ch, &req.id, now).is_none(),
        "peek_call_request must exclude record with unsettled displacement marker"
    );
    assert!(
        list_ringing_readonly(&ch, now).is_empty(),
        "list_ringing_readonly must exclude unsettled displacement record"
    );
    assert!(
        latest_unhandled_missed_call(&ch, None, now).is_none(),
        "latest_unhandled_missed_call must NEVER expose stranded staged Missed"
    );

    // Once transient EIO clears, sweep reads the large UTF-8 displacement
    // journal cleanly, restores `Completed`, and removes marker + tmp!
    let _ = sweep_call_requests(&ch, now).unwrap();
    assert!(!marker_path.exists());
    assert_eq!(
        load_request_from_path(&request_path(&ch, &req.id))
            .unwrap()
            .status,
        CallRequestStatus::Completed
    );

    // 3. R82-P2-10: Leftover marker pointing to an already-deleted `tmp_name`
    //    (simulated crash between temp unlink and marker unlink) MUST validate
    //    canonical `<id>.json`, retire the leftover marker, and allow new call
    //    admission instead of wedging forever!
    let canonical_json = std::fs::read_to_string(request_path(&ch, &req.id)).unwrap();
    let orphan_marker = serde_json::json!({
        "request_id": req.id,
        "tmp_name": ".cryo-cas-already-gone.tmp",
        "published_id": null,
        "published_json": canonical_json,
        "expected_prior_id": null,
        "expected_prior_json": canonical_json,
        "reservation_id": null
    });
    std::fs::write(&marker_path, serde_json::to_vec(&orphan_marker).unwrap()).unwrap();
    let next_req = stage_call_request(
        &ch,
        "Follow-up after leftover marker",
        "Must succeed without wedging",
        &[],
        CallUrgency::Normal,
        now + TimeDelta::minutes(5),
        &OutboundCallConfig {
            min_interval_secs: 0,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!marker_path.exists(), "leftover marker must be retired");
    assert_ne!(next_req.id, req.id);
}

#[test]
fn round82_p3_1_and_p2_14_idempotent_todo_replay_bypasses_cap_and_empty_receipt_uncertain() {
    struct ResetLimitGuard;
    impl Drop for ResetLimitGuard {
        fn drop(&mut self) {
            crate::todo::TEST_MAX_TODO_ADMIT_BYTES.with(|c| c.set(None));
        }
    }
    let _reset = ResetLimitGuard;

    let ws = tempfile::tempdir().unwrap();
    let ch = ws.path().join("todo-replay");
    std::fs::create_dir_all(&ch).unwrap();
    let todo_path = ch.join("todo.json");
    let todo = crate::todo::TodoFile::new(todo_path.clone());
    let pin = ChamberDirPin::capture(&ch).unwrap();

    let id = todo
        .add_with_op_id(
            "Boundary replay task".into(),
            "2026-06-01T10:00".into(),
            Some("op-replay-1".into()),
        )
        .unwrap();
    assert_eq!(id, 1);
    let exact_len = std::fs::metadata(&todo_path).unwrap().len();
    crate::todo::TEST_MAX_TODO_ADMIT_BYTES.with(|c| c.set(Some(exact_len)));

    // Claim so serialized `todo.json` grows strictly ABOVE admission cap.
    let now = chrono::NaiveDate::from_ymd_opt(2026, 6, 1)
        .unwrap()
        .and_hms_opt(10, 5, 0)
        .unwrap();
    assert_eq!(
        todo.claim_due_for(&now, "wake-owner-long-id")
            .unwrap()
            .len(),
        1
    );
    assert!(std::fs::metadata(&todo_path).unwrap().len() > exact_len);

    // 1. R82-P3-1: Idempotent replay of existing `op_id` MUST succeed via BOTH
    //    `add_with_op_id` and `add_in_pin` without hitting admission cap!
    assert_eq!(
        todo.add_with_op_id(
            "Boundary replay task".into(),
            "2026-06-01T10:00".into(),
            Some("op-replay-1".into()),
        )
        .unwrap(),
        1
    );
    assert_eq!(
        crate::todo::TodoFile::add_in_pin(
            &pin,
            "Boundary replay task".into(),
            "2026-06-01T10:00".into(),
            Some("op-replay-1".into()),
        )
        .unwrap(),
        1
    );

    // Brand-new TODO over cap still fails and does NOT suggest nonexistent `cryo reset`.
    let cap_err = todo
        .add_with_op_id("Brand new".into(), "2026-06-01T11:00".into(), None)
        .unwrap_err();
    assert!(
        !format!("{cap_err:#}").contains("cryo reset"),
        "admission limit error must not recommend nonexistent `cryo reset`: {cap_err:#}"
    );

    // 2. R82-P2-14: Empty persisted `todo.json` MUST be reported as uncertain
    //    error during receipt lookup instead of confirmed absence (`Ok(None)`).
    std::fs::write(&todo_path, "   \n").unwrap();
    let empty_err = crate::todo::TodoFile::find_by_op_id_in_pin(&pin, "op-replay-1").unwrap_err();
    assert!(
        format!("{empty_err:#}").contains("empty"),
        "empty todo.json must fail receipt inspection as uncertain: {empty_err:#}"
    );
}

#[cfg(unix)]
#[test]
fn round83_p2_1_p2_2_p2_3_p2_4_p2_6_journal_phases_emergency_aba_and_pending_reset_readonly() {
    // 1. R83-P2-1: Failing the write-ahead displacement journal's directory
    //    sync BEFORE canonical exchange MUST return a retryable error WITHOUT
    //    recording `progress.published` or returning `Skipped`, and the retry
    //    finalizes `Completed` cleanly!
    {
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("journal-sync");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let pin = ChamberDirPin::capture(&ch).unwrap();
        let now = chrono::Local::now().naive_local();
        let req = ringing(&ch, now);
        let generation = lifecycle::chamber_generation_checked(&ch).unwrap();
        let ClaimOutcome::Claimed(reserved) =
            reserve_call_request(&ch, &req.id, now, 60, false).unwrap()
        else {
            panic!("expected Claimed");
        };
        let res_id = reserved.reservation_id.clone().unwrap();
        assert!(commit_call_request_claim_checked_with_pin(
            &ch,
            Some(&pin),
            &req.id,
            &res_id,
            Some(&generation),
        )
        .unwrap());

        let mut progress = FinalizationProgress::default();
        lifecycle::TEST_FORCE_JOURNAL_SYNC_EIO.with(|f| f.set(true));
        let err = finish_call_request_with_progress(
            &ch,
            Some(&pin),
            &req.id,
            Some(&res_id),
            CallRequestStatus::Completed,
            Some(&generation),
            now,
            &mut progress,
        )
        .unwrap_err();
        lifecycle::TEST_FORCE_JOURNAL_SYNC_EIO.with(|f| f.set(false));
        assert!(
            format!("{err:#}").contains("displacement journal"),
            "journal sync EIO must surface as JournalPrepareError, got: {err:#}"
        );
        assert!(
            progress.published.is_none(),
            "pre-exchange journal sync EIO must NOT record a canonical publication receipt"
        );
        assert_eq!(
            load_request_from_path(&request_path(&ch, &req.id))
                .unwrap()
                .status,
            CallRequestStatus::Claimed
        );

        // Retry completes cleanly.
        let outcome = finish_call_request_with_progress(
            &ch,
            Some(&pin),
            &req.id,
            Some(&res_id),
            CallRequestStatus::Completed,
            Some(&generation),
            now,
            &mut progress,
        )
        .unwrap();
        assert!(matches!(outcome, FinishCallRequestOutcome::Finalized(None)));
        assert_eq!(
            load_request_from_path(&request_path(&ch, &req.id))
                .unwrap()
                .status,
            CallRequestStatus::Completed
        );
    }

    // 2. R83-P2-2: Post-publish marker retirement sync failure MUST preserve
    //    `progress.published` via `PostPublishVerifyError` so the retry returns
    //    `Finalized` (not `Skipped`) instead of bypassing SSE / lease cleanup!
    {
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("retire-sync");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let pin = ChamberDirPin::capture(&ch).unwrap();
        let now = chrono::Local::now().naive_local();
        let req = ringing(&ch, now);
        let generation = lifecycle::chamber_generation_checked(&ch).unwrap();
        let ClaimOutcome::Claimed(reserved) =
            reserve_call_request(&ch, &req.id, now, 60, false).unwrap()
        else {
            panic!("expected Claimed");
        };
        let res_id = reserved.reservation_id.clone().unwrap();
        assert!(commit_call_request_claim_checked_with_pin(
            &ch,
            Some(&pin),
            &req.id,
            &res_id,
            Some(&generation),
        )
        .unwrap());

        let mut progress = FinalizationProgress::default();
        TEST_FORCE_NEXT_RETIRE_SYNC_EIO.with(|f| f.set(true));
        let outcome = finish_call_request_with_progress(
            &ch,
            Some(&pin),
            &req.id,
            Some(&res_id),
            CallRequestStatus::Completed,
            Some(&generation),
            now,
            &mut progress,
        )
        .unwrap();
        TEST_FORCE_NEXT_RETIRE_SYNC_EIO.with(|f| f.set(false));
        assert!(
            progress.published.is_some(),
            "post-publish marker retirement EIO must preserve publication receipt"
        );
        assert!(matches!(outcome, FinishCallRequestOutcome::Finalized(None)));
        assert_eq!(
            load_request_from_path(&request_path(&ch, &req.id))
                .unwrap()
                .status,
            CallRequestStatus::Completed
        );
    }

    // 3. R83-P2-3: Emergency claim recovery restores the displaced `Completed`
    //    record directly WITHOUT writing a nested journal over the original
    //    `.cryo-displaced-<id>.json`, then retires marker before temp file!
    {
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("emergency-restore");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let pin = ChamberDirPin::capture(&ch).unwrap();
        let now = chrono::Local::now().naive_local();
        let req = ringing(&ch, now);
        let generation = lifecycle::chamber_generation_checked(&ch).unwrap();
        let ClaimOutcome::Claimed(reserved) =
            reserve_call_request(&ch, &req.id, now, 60, false).unwrap()
        else {
            panic!("expected Claimed");
        };
        let res_id = reserved.reservation_id.clone().unwrap();

        let mut competing = load_request_from_path(&request_path(&ch, &req.id)).unwrap();
        competing.status = CallRequestStatus::Completed;
        competing.reservation_id = None;
        competing.claim_leased = false;
        competing.ended_at = Some(now.format("%Y-%m-%dT%H:%M:%S").to_string());
        let competing_json = serde_json::to_string_pretty(&competing).unwrap();
        let req_path = request_path(&ch, &req.id);
        let target_name = format!("{}.json", req.id);
        lifecycle::TEST_BEFORE_PINNED_RENAME_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |_, fname| {
                if fname == target_name {
                    std::fs::write(&req_path, &competing_json).unwrap();
                    lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(true));
                }
            }));
        });

        let err = commit_call_request_claim_checked_with_pin(
            &ch,
            Some(&pin),
            &req.id,
            &res_id,
            Some(&generation),
        )
        .unwrap_err();
        lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(false));
        let unreconciled = err
            .chain()
            .find_map(|c| c.downcast_ref::<CallClaimUnreconciledError>())
            .expect("expected CallClaimUnreconciledError");
        let disp_path = unreconciled
            .displaced_recovery_path
            .clone()
            .expect("must retain displaced_recovery_path");
        let marker_path = requests_dir(&ch).join(format!(".cryo-displaced-{}.json", req.id));
        let orig_marker_bytes = std::fs::read(&marker_path).unwrap();

        // Fail the direct restoration CAS BEFORE exchange to prove the
        // original `.cryo-displaced-<id>.json` is NEVER overwritten!
        let mut progress = FinalizationProgress {
            displaced_recovery_path: Some(disp_path),
            ..Default::default()
        };
        lifecycle::TEST_REMOVE_CAS_TMP_BEFORE_EXCHANGE.with(|f| f.set(true));
        assert!(finish_call_request_with_progress(
            &ch,
            Some(&pin),
            &req.id,
            Some(&res_id),
            CallRequestStatus::Missed,
            Some(&generation),
            now,
            &mut progress,
        )
        .is_err());
        lifecycle::TEST_REMOVE_CAS_TMP_BEFORE_EXCHANGE.with(|f| f.set(false));
        assert_eq!(
            std::fs::read(&marker_path).unwrap(),
            orig_marker_bytes,
            "emergency restore MUST NOT overwrite the original displacement journal"
        );

        // Retry emergency finalization: restores `Completed` and cleans up!
        let outcome = finish_call_request_with_progress(
            &ch,
            Some(&pin),
            &req.id,
            Some(&res_id),
            CallRequestStatus::Missed,
            Some(&generation),
            now,
            &mut progress,
        )
        .unwrap();
        assert!(matches!(outcome, FinishCallRequestOutcome::Skipped));
        assert!(!marker_path.exists());
        assert_eq!(
            load_request_from_path(&request_path(&ch, &req.id))
                .unwrap()
                .status,
            CallRequestStatus::Completed
        );
    }

    // 4. R83-P2-4 & R83-P2-6: Read-only snapshot rejects publish-and-undo ABA
    //    using opened inode verification AND suppresses ringing/missed reads
    //    whenever `.cryo/reset-in-progress.json` is pending!
    {
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("readonly-aba-reset");
        std::fs::create_dir_all(ch.join(".cryo")).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let now = chrono::Local::now().naive_local();
        let req = ringing(&ch, now);

        // Write a temporary staged `Missed` record (new inode X), then during
        // `peek_call_request` AFTER open and BEFORE final check, atomically
        // replace `<id>.json` with a brand-new inode Y containing `Completed`
        // (simulating the full publish-and-undo ABA with no marker left!).
        let mut staged_missed = load_request_from_path(&request_path(&ch, &req.id)).unwrap();
        staged_missed.status = CallRequestStatus::Missed;
        staged_missed.ended_at = Some(now.format("%Y-%m-%dT%H:%M:%S").to_string());
        std::fs::write(
            request_path(&ch, &req.id),
            serde_json::to_string_pretty(&staged_missed).unwrap(),
        )
        .unwrap();

        let mut settled_completed = staged_missed.clone();
        settled_completed.status = CallRequestStatus::Completed;
        let completed_bytes = serde_json::to_vec_pretty(&settled_completed).unwrap();
        TEST_AFTER_READONLY_OPEN_BEFORE_VERIFY_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |dir, id| {
                let tmp = requests_dir(dir).join(".aba-settled.tmp");
                std::fs::write(&tmp, &completed_bytes).unwrap();
                std::fs::rename(&tmp, request_path(dir, id)).unwrap();
            }));
        });

        let peeked = peek_call_request(&ch, &req.id, now).unwrap();
        assert_eq!(
            peeked.status,
            CallRequestStatus::Completed,
            "ABA inode verification must reject uncommitted staged Missed and read settled Completed"
        );

        // R83-P2-6: Pending `.cryo/reset-in-progress.json` suppresses ALL
        // read-only ringing & missed queries!
        let mut active_ring = settled_completed;
        active_ring.status = CallRequestStatus::Ringing;
        active_ring.ended_at = None;
        std::fs::write(
            request_path(&ch, &req.id),
            serde_json::to_string_pretty(&active_ring).unwrap(),
        )
        .unwrap();
        assert_eq!(list_ringing_readonly(&ch, now).len(), 1);

        std::fs::write(
            ch.join(".cryo").join("reset-in-progress.json"),
            r#"{"archive_name":"2026-06-01_12-00-00","generation_rotated":false}"#,
        )
        .unwrap();
        assert!(peek_call_request(&ch, &req.id, now).is_none());
        assert!(list_ringing_readonly(&ch, now).is_empty());
        assert!(latest_unhandled_missed_call(&ch, None, now).is_none());
    }
}

#[cfg(unix)]
#[test]
fn round84_p2_1_p2_2_p2_3_p2_4_displacement_journal_commit_cas_and_aba_fd() {
    // 1. R84-P2-1: Emergency claim recovery MUST restore EVERY competing
    //    transition — including (a) a release back to unexpired `Ringing` AND
    //    (b) a competing edit carrying the SAME reservation ID — instead of
    //    discarding them and publishing `Missed`!
    for restore_same_reservation in [false, true] {
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join(if restore_same_reservation {
            "emergency-same-res"
        } else {
            "emergency-ringing"
        });
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let pin = ChamberDirPin::capture(&ch).unwrap();
        let now = chrono::Local::now().naive_local();
        let req = ringing(&ch, now);
        let generation = lifecycle::chamber_generation_checked(&ch).unwrap();
        let ClaimOutcome::Claimed(reserved) =
            reserve_call_request(&ch, &req.id, now, 60, false).unwrap()
        else {
            panic!("expected Claimed");
        };
        let res_id = reserved.reservation_id.clone().unwrap();

        let mut competing = load_request_from_path(&request_path(&ch, &req.id)).unwrap();
        if restore_same_reservation {
            competing.reservation_expires_at = Some(
                (now + TimeDelta::seconds(180))
                    .format(CALL_TIMESTAMP_FMT)
                    .to_string(),
            );
        } else {
            competing.status = CallRequestStatus::Ringing;
            competing.reservation_id = None;
            competing.reservation_expires_at = None;
            competing.claimed_at = None;
            competing.prior_status = None;
            competing.claim_leased = false;
        }
        let competing_json = serde_json::to_string_pretty(&competing).unwrap();
        let req_path = request_path(&ch, &req.id);
        let target_name = format!("{}.json", req.id);
        lifecycle::TEST_BEFORE_PINNED_RENAME_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |_, fname| {
                if fname == target_name {
                    std::fs::write(&req_path, &competing_json).unwrap();
                    lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(true));
                }
            }));
        });

        let err = commit_call_request_claim_checked_with_pin(
            &ch,
            Some(&pin),
            &req.id,
            &res_id,
            Some(&generation),
        )
        .unwrap_err();
        lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(false));
        let unreconciled = err
            .chain()
            .find_map(|c| c.downcast_ref::<CallClaimUnreconciledError>())
            .expect("expected CallClaimUnreconciledError");
        let disp_path = unreconciled
            .displaced_recovery_path
            .clone()
            .expect("must retain displaced_recovery_path");

        let mut progress = FinalizationProgress::with_displaced_recovery(Some(disp_path));
        let outcome = finish_call_request_with_progress(
            &ch,
            Some(&pin),
            &req.id,
            Some(&res_id),
            CallRequestStatus::Missed,
            Some(&generation),
            now,
            &mut progress,
        )
        .unwrap();
        assert!(
            matches!(outcome, FinishCallRequestOutcome::Skipped),
            "emergency recovery must return Skipped after restoring competing transition"
        );
        let restored = load_request_from_path(&request_path(&ch, &req.id)).unwrap();
        assert_eq!(
            restored, competing,
            "emergency recovery must restore exact competing record regardless of status/reservation_id"
        );
        assert!(
            crate::message::read_inbox_readonly(&ch)
                .unwrap_or_default()
                .is_empty(),
            "restoring competing transition must emit ZERO unanswered-call notices"
        );
        let marker_path = requests_dir(&ch).join(format!(".cryo-displaced-{}.json", req.id));
        assert!(!marker_path.exists());
    }

    // 2. R84-P2-2: Stale finalizer A retaining `pending_terminal_displacement`
    //    must NEVER remove a newer callback transaction B's marker when A's
    //    own temp file is already gone — it must reconcile B independently!
    {
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("stale-finalizer-b-marker");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let pin = ChamberDirPin::capture(&ch).unwrap();
        let now = chrono::Local::now().naive_local();
        let req = ringing(&ch, now);
        let generation = lifecycle::chamber_generation_checked(&ch).unwrap();
        let ClaimOutcome::Claimed(reserved) =
            reserve_call_request(&ch, &req.id, now, 60, false).unwrap()
        else {
            panic!("expected Claimed");
        };
        let res_a = reserved.reservation_id.clone().unwrap();
        assert!(commit_call_request_claim_checked_with_pin(
            &ch,
            Some(&pin),
            &req.id,
            &res_a,
            Some(&generation),
        )
        .unwrap());

        // Transaction A hits exchange undo EIO + transient read EIO so it
        // retains `pending_terminal_displacement`.
        let mut comp_a = load_request_from_path(&request_path(&ch, &req.id)).unwrap();
        comp_a.status = CallRequestStatus::Missed;
        comp_a.reservation_id = None;
        comp_a.ended_at = Some(now.format(CALL_TIMESTAMP_FMT).to_string());
        let comp_a_json = serde_json::to_string_pretty(&comp_a).unwrap();
        let req_path_a = request_path(&ch, &req.id);
        let target_a = format!("{}.json", req.id);
        lifecycle::TEST_BEFORE_PINNED_RENAME_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |_, fname| {
                if fname == target_a {
                    std::fs::write(&req_path_a, &comp_a_json).unwrap();
                    lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(true));
                }
            }));
        });
        TEST_FORCE_NEXT_DISPLACED_READ_EIO.with(|f| f.set(true));
        let mut progress_a = FinalizationProgress::default();
        assert!(finish_call_request_with_progress(
            &ch,
            Some(&pin),
            &req.id,
            Some(&res_a),
            CallRequestStatus::Completed,
            Some(&generation),
            now,
            &mut progress_a,
        )
        .is_err());
        lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(false));
        TEST_FORCE_NEXT_DISPLACED_READ_EIO.with(|f| f.set(false));
        assert!(progress_a.pending_terminal_displacement.is_some());

        // A sweep reconciles A (restoring `Missed` and removing A's tmp/marker).
        let _ = sweep_call_requests(&ch, now).unwrap();
        assert_eq!(
            load_request_from_path(&request_path(&ch, &req.id))
                .unwrap()
                .status,
            CallRequestStatus::Missed
        );

        // Callback Transaction B reserves & attempts to commit, hitting
        // exchange undo EIO over a competing `Completed` record -> B's marker
        // and B's tmp are now live on disk!
        let ClaimOutcome::Claimed(cb_reserved) =
            reserve_call_request(&ch, &req.id, now, 60, true).unwrap()
        else {
            panic!("expected callback Claimed");
        };
        let res_b = cb_reserved.reservation_id.clone().unwrap();
        let mut comp_b = load_request_from_path(&request_path(&ch, &req.id)).unwrap();
        comp_b.status = CallRequestStatus::Completed;
        comp_b.reservation_id = None;
        comp_b.claim_leased = false;
        comp_b.ended_at = Some(
            (now + TimeDelta::seconds(5))
                .format(CALL_TIMESTAMP_FMT)
                .to_string(),
        );
        let comp_b_json = serde_json::to_string_pretty(&comp_b).unwrap();
        let req_path_b = request_path(&ch, &req.id);
        let target_b = format!("{}.json", req.id);
        lifecycle::TEST_BEFORE_PINNED_RENAME_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |_, fname| {
                if fname == target_b {
                    std::fs::write(&req_path_b, &comp_b_json).unwrap();
                    lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(true));
                }
            }));
        });
        let err_b = commit_call_request_claim_checked_with_pin(
            &ch,
            Some(&pin),
            &req.id,
            &res_b,
            Some(&generation),
        )
        .unwrap_err();
        lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(false));
        let disp_b = err_b
            .chain()
            .find_map(|c| c.downcast_ref::<CallClaimUnreconciledError>())
            .and_then(|e| e.displaced_recovery_path.clone())
            .expect("expected B displaced recovery file");
        let marker_path = requests_dir(&ch).join(format!(".cryo-displaced-{}.json", req.id));
        assert!(marker_path.exists() && disp_b.exists());

        // When B's recovery file hits transient EIO, A's stale retry MUST
        // propagate EIO and leave B's marker + B's tmp untouched!
        TEST_FORCE_NEXT_DISPLACED_READ_EIO.with(|f| f.set(true));
        assert!(finish_call_request_with_progress(
            &ch,
            Some(&pin),
            &req.id,
            Some(&res_a),
            CallRequestStatus::Completed,
            Some(&generation),
            now,
            &mut progress_a,
        )
        .is_err());
        TEST_FORCE_NEXT_DISPLACED_READ_EIO.with(|f| f.set(false));
        assert!(
            marker_path.exists() && disp_b.exists(),
            "stale finalizer A must NEVER delete B's marker when B's tmp cannot be read"
        );

        // Once EIO clears, A's retry reconciles B cleanly (restoring B's
        // competing `Completed` record) and returns `Skipped` for A!
        let out_a = finish_call_request_with_progress(
            &ch,
            Some(&pin),
            &req.id,
            Some(&res_a),
            CallRequestStatus::Completed,
            Some(&generation),
            now,
            &mut progress_a,
        )
        .unwrap();
        assert!(matches!(out_a, FinishCallRequestOutcome::Skipped));
        assert!(!marker_path.exists() && !disp_b.exists());
        assert_eq!(
            load_request_from_path(&request_path(&ch, &req.id)).unwrap(),
            comp_b,
            "B's displaced competing record must be restored cleanly"
        );
    }

    // 3. R84-P2-3: `LoadedRequest::commit_cas` preserves post-publication
    //    receipts on `activate_call_request` and `decline_call_request` under
    //    `TEST_FORCE_NEXT_RETIRE_SYNC_EIO`, while preserving pre-publication
    //    failures (`TEST_FORCE_JOURNAL_SYNC_EIO`)!
    {
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("commit-cas-receipts");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let now = chrono::Local::now().naive_local();
        let staged = stage_call_request(
            &ch,
            "Activate Receipt",
            "Must preserve Ringing receipt on retire sync EIO",
            &[],
            CallUrgency::Normal,
            now,
            &OutboundCallConfig::default(),
        )
        .unwrap();
        assert_eq!(staged.status, CallRequestStatus::Creating);

        TEST_FORCE_NEXT_RETIRE_SYNC_EIO.with(|f| f.set(true));
        let activated = activate_call_request(&ch, &staged.id).unwrap();
        TEST_FORCE_NEXT_RETIRE_SYNC_EIO.with(|f| f.set(false));
        assert_eq!(activated.status, CallRequestStatus::Ringing);
        assert_eq!(
            load_request_from_path(&request_path(&ch, &staged.id))
                .unwrap()
                .status,
            CallRequestStatus::Ringing
        );

        // Pre-publication journal sync failure during decline MUST still fail
        // and leave canonical `Ringing` with zero inbox notice!
        lifecycle::TEST_FORCE_JOURNAL_SYNC_EIO.with(|f| f.set(true));
        assert!(decline_call_request(&ch, &staged.id, now).is_err());
        lifecycle::TEST_FORCE_JOURNAL_SYNC_EIO.with(|f| f.set(false));
        assert_eq!(
            load_request_from_path(&request_path(&ch, &staged.id))
                .unwrap()
                .status,
            CallRequestStatus::Ringing
        );
        assert!(crate::message::read_inbox_readonly(&ch)
            .unwrap_or_default()
            .is_empty());

        // Post-publication marker retire sync failure during decline MUST
        // succeed, preserve `Declined`, and immediately deliver inbox notice!
        TEST_FORCE_NEXT_RETIRE_SYNC_EIO.with(|f| f.set(true));
        let declined = decline_call_request(&ch, &staged.id, now).unwrap();
        TEST_FORCE_NEXT_RETIRE_SYNC_EIO.with(|f| f.set(false));
        assert!(matches!(declined, DeclineOutcome::Declined(_)));
        assert_eq!(
            crate::message::read_inbox_readonly(&ch).unwrap().len(),
            1,
            "reconciled Declined commit_cas must immediately deliver unanswered inbox notice"
        );
    }

    // 4. R84-P2-4: `load_settled_request_from_dir` retains the opened `File`
    //    FD across the final marker and pathname verification boundary so the
    //    kernel cannot recycle its inode number mid-check!
    {
        use std::os::unix::fs::MetadataExt;
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("readonly-aba-fd");
        std::fs::create_dir_all(ch.join(".cryo")).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let now = chrono::Local::now().naive_local();
        let req = ringing(&ch, now);
        let req_path = request_path(&ch, &req.id);
        let orig_meta = std::fs::symlink_metadata(&req_path).unwrap();
        let orig_id = (orig_meta.dev(), orig_meta.ino());

        let mut settled = load_request_from_path(&req_path).unwrap();
        settled.status = CallRequestStatus::Completed;
        let settled_bytes = serde_json::to_vec_pretty(&settled).unwrap();
        let fd_still_open = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fd_flag = fd_still_open.clone();

        TEST_AFTER_READONLY_OPEN_BEFORE_VERIFY_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |dir, id| {
                if Path::new("/proc/self/fd").is_dir() {
                    if let Ok(entries) = std::fs::read_dir("/proc/self/fd") {
                        for entry in entries.flatten() {
                            if let Ok(m) = std::fs::metadata(entry.path()) {
                                if (m.dev(), m.ino()) == orig_id {
                                    fd_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                                    break;
                                }
                            }
                        }
                    }
                } else {
                    fd_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                let tmp = requests_dir(dir).join(".aba-fd-settled.tmp");
                std::fs::write(&tmp, &settled_bytes).unwrap();
                std::fs::rename(&tmp, request_path(dir, id)).unwrap();
            }));
        });

        let peeked = peek_call_request(&ch, &req.id, now).unwrap();
        assert!(
            fd_still_open.load(std::sync::atomic::Ordering::SeqCst),
            "load_settled_request_from_dir must keep opened FD alive through final marker/stat check"
        );
        assert_eq!(peeked.status, CallRequestStatus::Completed);
    }
}

#[cfg(unix)]
#[test]
fn round85_p2_5_p2_6_p2_7_p2_8_p2_17_emergency_receipt_restore_journal_lease_and_orphan_cas() {
    // 1. R85-P2-5: Same-reservation competing commitment (`Claimed`, same
    //    `reservation_id`, `reservation_expires_at: None`, altered field) +
    //    claim exchange undo EIO + intervening sweep restoring the competing
    //    commitment -> emergency finalization retaining `EmergencyClaimReceipt`
    //    MUST return `Skipped` without overwriting with `Missed`, AND a
    //    transient canonical read EIO MUST preserve `emergency_claim_receipt`
    //    across retries!
    {
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("r85-p2-5-emergency-receipt");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let pin = ChamberDirPin::capture(&ch).unwrap();
        let now = chrono::Local::now().naive_local();
        let req = ringing(&ch, now);
        let generation = lifecycle::chamber_generation_checked(&ch).unwrap();
        let (ClaimOutcome::Claimed(reserved), _lease) =
            reserve_call_request_leased_checked_with_pin(
                &ch,
                &pin,
                &req.id,
                Some(&generation),
                60,
                false,
            )
            .unwrap()
        else {
            panic!("expected Claimed");
        };
        let res_id = reserved.reservation_id.clone().unwrap();

        let mut competing = load_request_from_path(&request_path(&ch, &req.id)).unwrap();
        competing.status = CallRequestStatus::Claimed;
        competing.reservation_id = Some(res_id.clone());
        competing.reservation_expires_at = None;
        competing.subject = "COMPETING-COMMITMENT-SUBJECT".into();
        let competing_json = serde_json::to_string_pretty(&competing).unwrap();
        let req_path = request_path(&ch, &req.id);
        let target_name = format!("{}.json", req.id);
        lifecycle::TEST_BEFORE_PINNED_RENAME_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |_, fname| {
                if fname == target_name {
                    std::fs::write(&req_path, &competing_json).unwrap();
                    lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(true));
                }
            }));
        });

        let err = commit_call_request_claim_checked_with_pin(
            &ch,
            Some(&pin),
            &req.id,
            &res_id,
            Some(&generation),
        )
        .unwrap_err();
        lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(false));
        let unreconciled = err
            .chain()
            .find_map(|c| c.downcast_ref::<CallClaimUnreconciledError>())
            .expect("expected CallClaimUnreconciledError");
        let receipt = unreconciled
            .emergency_receipt
            .clone()
            .expect("unreconciled error must carry EmergencyClaimReceipt");

        // An intervening sweep reconciles `.cryo-displaced-<id>.json`,
        // restoring the competing commitment and retiring the marker while
        // `_lease` remains live.
        let _ = sweep_call_requests(&ch, now).unwrap();
        assert!(
            !requests_dir(&ch)
                .join(format!(".cryo-displaced-{}.json", req.id))
                .exists(),
            "intervening sweep should have reconciled and retired displacement marker"
        );
        assert_eq!(
            load_request_from_path(&request_path(&ch, &req.id)).unwrap(),
            competing
        );

        let mut progress = FinalizationProgress::with_emergency_receipt(
            unreconciled.displaced_recovery_path.clone(),
            Some(receipt),
        );
        // First retry hits transient canonical read EIO -> MUST preserve
        // `emergency_claim_receipt` in `progress`!
        TEST_FORCE_NEXT_PINNED_LOAD_EIO.with(|f| f.set(true));
        let first_err = finish_call_request_with_progress(
            &ch,
            Some(&pin),
            &req.id,
            Some(&res_id),
            CallRequestStatus::Missed,
            Some(&generation),
            now,
            &mut progress,
        );
        TEST_FORCE_NEXT_PINNED_LOAD_EIO.with(|f| f.set(false));
        assert!(
            first_err.is_err(),
            "transient canonical read EIO must propagate"
        );
        assert!(
            progress.emergency_claim_receipt.is_some(),
            "R85-P2-5: transient canonical read EIO must NOT clear emergency_claim_receipt"
        );

        // Next retry sees restored competing commitment (exact bytes differ
        // from our stranded `published_bytes`) -> MUST return Skipped!
        let outcome = finish_call_request_with_progress(
            &ch,
            Some(&pin),
            &req.id,
            Some(&res_id),
            CallRequestStatus::Missed,
            Some(&generation),
            now,
            &mut progress,
        )
        .unwrap();
        assert!(
            matches!(outcome, FinishCallRequestOutcome::Skipped),
            "R85-P2-5: emergency finalizer must return Skipped instead of overwriting restored competing commitment"
        );
        assert_eq!(
            load_request_from_path(&request_path(&ch, &req.id)).unwrap(),
            competing,
            "restored competing commitment must remain intact"
        );
    }

    // 2. R85-P2-6: Conditional claim rollback CAS in `reconcile_published_claim`
    //    MUST journal nested exchange undo failures in `.cryo-restore-<id>.json`
    //    so sweeps restore a competing `Completed` record cleanly!
    {
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("r85-p2-6-rollback-journal");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let pin = ChamberDirPin::capture(&ch).unwrap();
        let now = chrono::Local::now().naive_local();
        let req = ringing(&ch, now);
        let generation = lifecycle::chamber_generation_checked(&ch).unwrap();
        let ClaimOutcome::Claimed(reserved) =
            reserve_call_request(&ch, &req.id, now, 60, false).unwrap()
        else {
            panic!("expected Claimed");
        };
        let res_id = reserved.reservation_id.clone().unwrap();

        let mut competing_completed = load_request_from_path(&request_path(&ch, &req.id)).unwrap();
        competing_completed.status = CallRequestStatus::Completed;
        competing_completed.reservation_id = None;
        competing_completed.reservation_expires_at = None;
        competing_completed.ended_at = Some(now.format(CALL_TIMESTAMP_FMT).to_string());
        let completed_json = serde_json::to_string_pretty(&competing_completed).unwrap();
        let req_path = request_path(&ch, &req.id);
        let target_name = format!("{}.json", req.id);

        // Force visibility read failure after commit publishes, AND during the
        // resulting rollback CAS replace the file with competing `Completed`
        // + inject exchange undo EIO!
        TEST_BEFORE_VISIBILITY_LOAD_HOOK.with(|cell| {
            *cell.borrow_mut() = Some(Box::new(move |_dir| {
                lifecycle::TEST_FORCE_NEXT_PIN_VERIFY_EIO.with(|f| f.set(true));
                lifecycle::TEST_BEFORE_PINNED_RENAME_HOOK.with(|hook| {
                    *hook.borrow_mut() = Some(Box::new(move |_, fname| {
                        if fname == target_name {
                            std::fs::write(&req_path, &completed_json).unwrap();
                            lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(true));
                        }
                    }));
                });
            }));
        });

        let err = commit_call_request_claim_checked_with_pin(
            &ch,
            Some(&pin),
            &req.id,
            &res_id,
            Some(&generation),
        )
        .unwrap_err();
        lifecycle::TEST_FORCE_NEXT_PIN_VERIFY_EIO.with(|f| f.set(false));
        lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(false));

        let unreconciled = err
            .chain()
            .find_map(|c| c.downcast_ref::<CallClaimUnreconciledError>())
            .expect("expected CallClaimUnreconciledError on rollback exchange undo failure");
        assert!(
            unreconciled.displaced_recovery_path.is_some(),
            "R85-P2-6: rollback exchange undo failure must preserve displaced_recovery_path"
        );
        let restore_marker = requests_dir(&ch).join(format!(".cryo-restore-{}.json", req.id));
        assert!(
            restore_marker.is_file(),
            "R85-P2-6: conditional claim rollback must persist .cryo-restore-<id>.json journal"
        );

        // Subsequent sweep reconciles `.cryo-restore-<id>.json`, restoring the
        // competing `Completed` record and retiring the marker!
        let _ = sweep_call_requests(&ch, now).unwrap();
        assert!(
            !restore_marker.exists(),
            "sweep must retire .cryo-restore-<id>.json after restoring competing Completed record"
        );
        let restored = load_request_from_path(&request_path(&ch, &req.id)).unwrap();
        assert_eq!(
            restored, competing_completed,
            "R85-P2-6: competing Completed record must be restored from .cryo-restore-<id>.json"
        );

        // (2b) Nested exchange undo failure INSIDE `.cryo-displaced-<id>.json`
        //      restoration itself: MUST journal the nested restoration into
        //      `.cryo-restore-<id>.json` WITHOUT overwriting `.cryo-displaced-<id>.json`,
        //      and subsequent sweep MUST restore the newer competing transition
        //      and retire BOTH markers cleanly!
        {
            let ch2 = ws.path().join("r85-p2-6-nested-restore-journal");
            std::fs::create_dir_all(&ch2).unwrap();
            std::fs::write(ch2.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
            let pin2 = ChamberDirPin::capture(&ch2).unwrap();
            let req2 = ringing(&ch2, now);
            let gen2 = lifecycle::chamber_generation_checked(&ch2).unwrap();
            let ClaimOutcome::Claimed(res2) =
                reserve_call_request(&ch2, &req2.id, now, 60, false).unwrap()
            else {
                panic!("expected Claimed");
            };
            let res_id2 = res2.reservation_id.clone().unwrap();

            // First create a `.cryo-displaced-<id>.json` journal via claim
            // exchange undo EIO over a competing `Ringing` record.
            let mut comp1 = load_request_from_path(&request_path(&ch2, &req2.id)).unwrap();
            comp1.status = CallRequestStatus::Ringing;
            comp1.reservation_id = None;
            comp1.reservation_expires_at = None;
            comp1.claimed_at = None;
            comp1.prior_status = None;
            let comp1_json = serde_json::to_string_pretty(&comp1).unwrap();
            let rp2 = request_path(&ch2, &req2.id);
            let tn2 = format!("{}.json", req2.id);
            let rp2_cb = rp2.clone();
            let tn2_cb = tn2.clone();
            lifecycle::TEST_BEFORE_PINNED_RENAME_HOOK.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move |_, fname| {
                    if fname == tn2_cb {
                        std::fs::write(&rp2_cb, &comp1_json).unwrap();
                        lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(true));
                    }
                }));
            });
            assert!(commit_call_request_claim_checked_with_pin(
                &ch2,
                Some(&pin2),
                &req2.id,
                &res_id2,
                Some(&gen2),
            )
            .is_err());
            lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(false));
            let disp_marker = requests_dir(&ch2).join(format!(".cryo-displaced-{}.json", req2.id));
            assert!(disp_marker.is_file());

            // Now, during the sweep that restores `comp1` from
            // `.cryo-displaced-<id>.json`, inject a SECOND competing
            // `Declined` edit + exchange undo EIO right before the restoration
            // exchange!
            let mut comp2 = comp1.clone();
            comp2.status = CallRequestStatus::Declined;
            comp2.ended_at = Some(now.format(CALL_TIMESTAMP_FMT).to_string());
            let comp2_json = serde_json::to_string_pretty(&comp2).unwrap();
            let rp2_cb2 = rp2.clone();
            let tn2_cb2 = tn2.clone();
            lifecycle::TEST_BEFORE_PINNED_RENAME_HOOK.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move |_, fname| {
                    if fname == tn2_cb2 {
                        std::fs::write(&rp2_cb2, &comp2_json).unwrap();
                        lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(true));
                    }
                }));
            });
            assert!(
                sweep_call_requests(&ch2, now).is_err(),
                "nested restoration exchange undo EIO must propagate retryable Err"
            );
            lifecycle::TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.set(false));

            let restore_marker2 =
                requests_dir(&ch2).join(format!(".cryo-restore-{}.json", req2.id));
            assert!(
                restore_marker2.is_file() && disp_marker.is_file(),
                "R85-P2-6: nested restoration failure must persist .cryo-restore-<id>.json alongside intact .cryo-displaced-<id>.json"
            );

            // Next clean sweep reconciles `.cryo-restore-<id>.json` FIRST
            // (restoring `Declined`), then retires `.cryo-displaced-<id>.json`!
            let _ = sweep_call_requests(&ch2, now).unwrap();
            assert!(!restore_marker2.exists() && !disp_marker.exists());
            assert_eq!(
                load_request_from_path(&rp2).unwrap(),
                comp2,
                "R85-P2-6: nested restoration journal must restore exact competing Declined record"
            );
        }
    }

    // 3. R85-P2-7: Expired-claim CAS conflict MUST NOT delete a live
    //    reservation lease when a concurrent writer extended the reservation!
    {
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("r85-p2-7-expired-lease-cas");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let pin = ChamberDirPin::capture(&ch).unwrap();
        let now = chrono::Local::now().naive_local();
        let req = ringing(&ch, now);
        let generation = lifecycle::chamber_generation_checked(&ch).unwrap();
        let (ClaimOutcome::Claimed(reserved), _lease) =
            reserve_call_request_leased_checked_with_pin(
                &ch,
                &pin,
                &req.id,
                Some(&generation),
                60,
                false,
            )
            .unwrap()
        else {
            panic!("expected Claimed");
        };
        let res_id = reserved.reservation_id.clone().unwrap();
        let lease_file = ch
            .join(".cryo")
            .join("claims")
            .join(format!("{res_id}.lock"));
        assert!(lease_file.is_file(), "lease file must exist while reserved");

        // Force the on-disk reservation deadline into the past so
        // `commit_call_request_claim` enters the expired-reservation branch,
        // then replace it in `TEST_BEFORE_PINNED_SAVE_HOOK` with a freshly
        // extended same-reservation `Claimed` record!
        let mut stale = load_request_from_path(&request_path(&ch, &req.id)).unwrap();
        stale.reservation_expires_at = Some(
            (now - TimeDelta::seconds(30))
                .format(CALL_TIMESTAMP_FMT)
                .to_string(),
        );
        std::fs::write(
            request_path(&ch, &req.id),
            serde_json::to_string_pretty(&stale).unwrap(),
        )
        .unwrap();

        let mut extended = stale.clone();
        extended.reservation_expires_at = Some(
            (now + TimeDelta::seconds(300))
                .format(CALL_TIMESTAMP_FMT)
                .to_string(),
        );
        let extended_json = serde_json::to_string_pretty(&extended).unwrap();
        let req_path = request_path(&ch, &req.id);
        TEST_BEFORE_PINNED_SAVE_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |_| {
                std::fs::write(&req_path, &extended_json).unwrap();
            }));
        });

        let committed = commit_call_request_claim_checked_with_pin(
            &ch,
            Some(&pin),
            &req.id,
            &res_id,
            Some(&generation),
        )
        .unwrap();
        assert!(
            !committed,
            "expired-claim CAS conflict must return Ok(false)"
        );
        assert!(
            lease_file.is_file(),
            "R85-P2-7: expired-claim CAS conflict must NOT delete live lease file"
        );
        // Subsequent sweep must see live lease + unexpired reservation and keep `Claimed`!
        let _ = sweep_call_requests(&ch, now).unwrap();
        let after = load_request_from_path(&request_path(&ch, &req.id)).unwrap();
        assert_eq!(after.status, CallRequestStatus::Claimed);
        assert_eq!(after.reservation_id.as_deref(), Some(res_id.as_str()));
    }

    // 4. R85-P2-8: Post-publication receipt reconciliation on the `ENOSYS`
    //    fallback path MUST clean up `.cryo-cas-iso-<id>.json` so a second
    //    CAS in the same call succeeds cleanly!
    {
        struct ClearEnosysGuard;
        impl Drop for ClearEnosysGuard {
            fn drop(&mut self) {
                crate::persistence::TEST_FORCE_RENAMEAT_FLAGS_ENOSYS.with(|f| f.set(false));
                lifecycle::TEST_FORCE_POST_RENAME_SYNC_EIO.with(|f| f.set(false));
            }
        }
        let _guard = ClearEnosysGuard;

        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("r85-p2-8-enosys-iso-cleanup");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let now = chrono::Local::now().naive_local();
        let req = ringing(&ch, now); // 90s ring
        let ClaimOutcome::Claimed(_) = reserve_call_request(&ch, &req.id, now, 60, false).unwrap()
        else {
            panic!("expected initial Claimed reservation");
        };

        // At `now + 70s`, the 60s reservation expired while the 90s ring is
        // still alive: `reserve_call_request` runs CAS #1 (release expired
        // reservation -> Ringing) and CAS #2 (claim fresh reservation).
        // Inject `ENOSYS` + one-shot post-rename sync EIO on CAS #1!
        crate::persistence::TEST_FORCE_RENAMEAT_FLAGS_ENOSYS.with(|f| f.set(true));
        lifecycle::TEST_FORCE_POST_RENAME_SYNC_EIO.with(|f| f.set(true));
        let second = reserve_call_request(&ch, &req.id, now + TimeDelta::seconds(70), 60, false)
            .expect("R85-P2-8: second CAS must succeed after receipt reconciliation cleans up ENOSYS isolation dir");
        assert!(
            matches!(second, ClaimOutcome::Claimed(_)),
            "expected Claimed after expired reservation released and re-reserved, got {second:?}"
        );
        let iso_dir = requests_dir(&ch).join(lifecycle::cas_isolation_dir_name(&format!(
            "{}.json",
            req.id
        )));
        assert!(
            !iso_dir.exists(),
            "ENOSYS CAS isolation directory must be cleaned up after receipt reconciliation"
        );
    }

    // 5. R85-P2-17: CAS conflict in `recover_orphaned_claims_checked` when the
    //    replacement record STILL requires orphan recovery MUST return `Err`
    //    (NOT `Ok(completed: true)`) so the chamber is never cached as recovered!
    {
        let ws = tempfile::tempdir().unwrap();
        let ch = ws.path().join("r85-p2-17-orphan-cas-conflict");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"/bin/sh\"\n").unwrap();
        let pin = ChamberDirPin::capture(&ch).unwrap();
        let generation = lifecycle::chamber_generation_checked(&ch).unwrap();
        let t0 = chrono::Local::now().naive_local();
        let cutoff = t0 + TimeDelta::seconds(60);
        let now = cutoff + TimeDelta::seconds(60);
        let req = ringing(&ch, t0);
        let ClaimOutcome::Claimed(reserved) =
            reserve_call_request(&ch, &req.id, t0, 60, false).unwrap()
        else {
            panic!("expected Claimed");
        };
        let res_id = reserved.reservation_id.clone().unwrap();
        assert!(commit_call_request_claim_checked_with_pin(
            &ch,
            Some(&pin),
            &req.id,
            &res_id,
            Some(&generation),
        )
        .unwrap());

        // Replace on disk right before orphan recovery CAS with an equivalent
        // pre-boot unleased `Claimed` record (different inode, still orphaned!).
        let mut replacement = load_request_from_path(&request_path(&ch, &req.id)).unwrap();
        replacement.subject = "STILL-ORPHANED-REPLACEMENT".into();
        let replacement_json = serde_json::to_string_pretty(&replacement).unwrap();
        let req_path = request_path(&ch, &req.id);
        TEST_BEFORE_PINNED_SAVE_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |_| {
                std::fs::write(&req_path, &replacement_json).unwrap();
            }));
        });

        let first = recover_orphaned_claims_checked(
            &ch,
            Some(&pin),
            Some(&generation),
            Some(cutoff),
            true,
            now,
            None,
        );
        assert!(
            first.is_err(),
            "R85-P2-17: CAS conflict against a still-recoverable Claimed record must return retryable Err, got {first:?}"
        );
        assert_eq!(
            load_request_from_path(&request_path(&ch, &req.id))
                .unwrap()
                .status,
            CallRequestStatus::Claimed
        );

        // Next clean pass recovers the replacement to `Missed`!
        let second = recover_orphaned_claims_checked(
            &ch,
            Some(&pin),
            Some(&generation),
            Some(cutoff),
            true,
            now,
            None,
        )
        .unwrap();
        assert!(second.completed && second.changed());
        assert_eq!(
            load_request_from_path(&request_path(&ch, &req.id))
                .unwrap()
                .status,
            CallRequestStatus::Missed
        );
    }
}
