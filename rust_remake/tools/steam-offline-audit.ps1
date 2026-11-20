# Offline Steam-related network checks. No Steam login or remote machines needed.
# Use -JsonPath to optionally save results; no result file is written by default.
param([string]$JsonPath = '')

$ErrorActionPreference = 'Continue'
Push-Location (Join-Path $PSScriptRoot '..')
try {
    $results = @()
    function Run-Check([string]$Name, [string[]]$CargoArgs, [string]$Marker, [string]$BlockedMarker = '') {
        Write-Host "Running $Name ..."
        $output = @(& cargo @CargoArgs 2>&1 | ForEach-Object { $_.ToString() })
        $code = $LASTEXITCODE
        $joined = $output -join "`n"
        $summaries = [regex]::Matches($joined, '(?m)^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed;')
        $passed = 0
        $failed = 0
        foreach ($summary in $summaries) {
            $passed += [int]$summary.Groups[1].Value
            $failed += [int]$summary.Groups[2].Value
        }
        if ($Marker -eq '') {
            $status = if ($code -eq 0 -and $passed -gt 0 -and $failed -eq 0) { 'PASS' } else { 'ERROR' }
        } elseif ($code -eq 0 -and $passed -eq 1 -and $failed -eq 0) {
            $status = 'PASS_REVIEW'
        } elseif ($code -ne 0 -and $passed -eq 0 -and $failed -eq 1 -and $joined.Contains($Marker)) {
            $status = 'REPRODUCED'
        } elseif ($code -ne 0 -and $passed -eq 0 -and $failed -eq 1 -and $BlockedMarker -and $joined.Contains($BlockedMarker)) {
            $status = 'BLOCKED'
        } else {
            $status = 'ERROR'
        }
        if ($status -eq 'ERROR') { $output | Write-Host }
        return [pscustomobject]@{
            Check = $Name; Status = $status; ExitCode = $code; Passed = $passed; Failed = $failed
            BlockedAt = if ($status -eq 'BLOCKED') { $BlockedMarker } else { $null }
        }
    }
    $results += Run-Check 'net-baseline-excluding-lan-handshake' @('test','--locked','-p','net','--offline','--','--skip','handshake::tests') ''
    $results += Run-Check 'game-core-baseline' @('test','--locked','-p','game-core','--offline') ''
    $results += Run-Check 'client-steam-excluding-lan-netlink' @('test','--locked','-p','client','--features','steam','--offline','--','--skip','netlink::tests') ''
    $results += Run-Check 'headless-steam-probe-unit' @('test','--locked','-p','net-steam','--features','steam','--example','headless_steam_probe','--offline') ''
    $results += Run-Check 'cfg-wait-host-leave' @('test','--locked','-p','net','--offline','audit_cfg_wait_preserves_host_leave','--','--include-ignored') 'AUDIT_CFG_LEAVE_LOST'
    $results += Run-Check 'final-learning-sale-at-kickoff' @('test','--locked','-p','net','--offline','audit_final_learning_sale_survives_config_collection','--','--include-ignored') 'AUDIT_FINAL_LEARNING_SALE'
    $results += Run-Check 'host-gather-client-leave-drained' @('test','--locked','-p','net','--offline','audit_host_gather_preserves_leave_at_learning_boundary','--','--include-ignored') 'AUDIT_HOST_GATHER_LEAVE_DRAIN'
    $results += Run-Check 'rejoin-config-before-snapshot' @('test','--locked','-p','net','--offline','audit_rejoin_preserves_config_broadcast_before_snapshot','--','--include-ignored') 'AUDIT_REJOIN_CFG_LOST'
    $results += Run-Check 'phoenix-input-repeated' @('test','--locked','-p','net','--offline','audit_held_input_does_not_repeat_phoenix_order','--','--include-ignored') 'AUDIT_PHOENIX_EDGE_REPEAT'
    $results += Run-Check 'rejoin-snapshot-world-mismatch' @('test','--locked','-p','net','--offline','audit_rejoin_mismatched_baseline_diverges_with_real_world','--','--include-ignored') 'AUDIT_REJOIN_BASELINE_MISMATCH'
    $results += Run-Check 'rejoin-invalid-world-frame-baseline' @('test','--locked','-p','net','--offline','audit_rejoin_invalid_world_does_not_advance_frame_baseline','--','--include-ignored') 'AUDIT_REJOIN_INVALID_WORLD_BASELINE'
    $results += Run-Check 'resync-last-frame-without-successor' @('test','--locked','-p','net','--offline','audit_resync_preserves_last_buffered_frame_without_successor','--','--include-ignored') 'AUDIT_FINAL_FRAME_RESYNC' 'an empty pending queue does not request the expected frame'
    $results += Run-Check 'other-peer-reconnect-final-frame' @('test','--locked','-p','net','--offline','audit_other_peer_reconnect_discards_final_frame','--','--include-ignored') 'AUDIT_OTHER_RECONNECT_FINAL_FRAME' 'assertion failed: slow.apply_resync(&mut rcv).unwrap()'
    $results += Run-Check 'current-learning-snapshot-rejected' @('test','--locked','-p','client','--features','steam','--offline','audit_current_learning_snapshot_can_recover_missing_final_frame','--','--include-ignored') 'AUDIT_CURRENT_LEARNING_SNAPSHOT'
    $results += Run-Check 'takeover-invalid-cached-snapshot' @('test','--locked','-p','net','--offline','audit_takeover_rejects_undecodable_cached_snapshot','--','--include-ignored') 'AUDIT_TAKEOVER_INVALID_SNAPSHOT'
    $results += Run-Check 'learning-takeover-purchase-rollback' @('test','--locked','-p','net','--offline','audit_learning_takeover_preserves_local_purchase_at_same_seq','--','--include-ignored') 'AUDIT_LEARNING_PURCHASE_ROLLBACK'
    $results += Run-Check 'restored-client-config-rollback' @('test','--locked','-p','net','--offline','audit_restored_client_config_does_not_undo_host_purchase','--','--include-ignored') 'AUDIT_RESTORED_CFG_ROLLBACK'
    $results += Run-Check 'learning-retarget-unacknowledged-config' @('test','--locked','-p','net','--offline','audit_learning_retarget_resends_unacknowledged_config','--','--include-ignored') 'AUDIT_LEARNING_RETARGET_CFG'
    $results += Run-Check 'old-round-frame-after-config-sync' @('test','--locked','-p','net','--offline','audit_extra_old_round_frame_not_applied_after_config_sync','--','--include-ignored') 'AUDIT_OLD_FRAME_NEXT_ROUND'
    $results += Run-Check 'learning-dropped-old-frame-retransmitted' @('test','--locked','-p','net','--offline','audit_learning_dropped_old_frame_retransmitted_after_config_sync','--','--include-ignored') 'AUDIT_LEARNING_DROPPED_OLD_FRAME' 'learning discards the old frame'
    $results += Run-Check 'extra-round-frame-settlement-score' @('test','--locked','-p','net','--offline','audit_extra_round_frame_changes_settlement_and_score_survives_config_sync','--','--include-ignored') 'AUDIT_ROUND_SETTLEMENT_SCORE'
    $results += Run-Check 'three-peer-round-settlement-score' @('test','--locked','-p','net','--offline','audit_three_peer_round_boundary_score_diverges_after_config_sync','--','--include-ignored') 'AUDIT_THREE_PEER_ROUND_SCORE'
    $results += Run-Check 'three-player-team-setup' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_three_player_team_setup_copies_teams_before_round_start','--','--include-ignored') 'AUDIT_THREE_PLAYER_TEAM_SETUP'
    $results += Run-Check 'sparse-three-player-learning-purchase-owner' @('test','--locked','-p','net','--offline','audit_sparse_three_player_learning_purchase_owner','--','--include-ignored') 'AUDIT_SPARSE_PURCHASE_OWNER'
    $results += Run-Check 'king-stale-team-config' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_king_first_config_does_not_restore_stale_profile_team','--','--include-ignored') 'AUDIT_STALE_KING_TEAM'
    $results += Run-Check 'king-lobby-stale-team' @('test','--locked','-p','client','--features','steam','--offline','audit_king_lobby_mode_change_keeps_stale_participant_team','--','--include-ignored') 'AUDIT_KING_LOBBY_STALE_TEAM'
    $results += Run-Check 'deathmatch-single-death-ends-round' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_deathmatch_single_death_does_not_end_match','--','--include-ignored') 'AUDIT_DEATHMATCH_SINGLE_DEATH'
    $results += Run-Check 'deathmatch-terminal-double-settlement' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_deathmatch_score_target_settles_only_once','--','--include-ignored') 'AUDIT_DEATHMATCH_DOUBLE_SETTLE'
    $results += Run-Check 'three-player-deathmatch-double-settlement' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_three_player_deathmatch_terminal_settlement_once','--','--include-ignored') 'AUDIT_THREE_PLAYER_DM_DOUBLE_SETTLE' 'the earlier recorded damage must remain available'
    $results += Run-Check 'revived-player-duplicate-placement' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_revived_player_appears_once_in_final_placement','--','--include-ignored') 'AUDIT_REVIVED_PLAYER_DUPLICATE'
    $results += Run-Check 'deathmatch-repeated-deaths-snapshot' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_deathmatch_repeated_deaths_snapshot_roundtrip','--','--include-ignored') 'AUDIT_DM_REPEATED_DEATH_SNAPSHOT'
    $results += Run-Check 'deathmatch-respawn-predeath-velocity' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_deathmatch_respawn_does_not_reuse_predeath_velocity','--','--include-ignored') 'AUDIT_DM_RESPAWN_VELOCITY'
    $results += Run-Check 'deathmatch-dead-rewind-respawn' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_deathmatch_death_cancels_pending_rewind','--','--include-ignored') 'AUDIT_S006_DEAD_REWIND'
    $results += Run-Check 'deathmatch-respawn-fire-stream' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_deathmatch_respawn_does_not_resume_old_fire_stream','--','--include-ignored') 'AUDIT_S015_STREAM_AFTER_RESPAWN'
    $results += Run-Check 's015-stream-owner-self-kill' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','s015_stream_keeps_actual_owner_and_does_not_self_kill','--','--include-ignored') 'AUDIT_S015_STREAM_OWNER'
    $results += Run-Check 's015-stream-teammate-hit' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','s015_stream_does_not_damage_teammate','--','--include-ignored') 'AUDIT_S015_TEAMMATE_HIT'
    $results += Run-Check 'last-survivor-recent-hit-ends-round' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_last_survivor_recent_hits_do_not_finish_round','--','--include-ignored') 'AUDIT_LMS_RECENT_HITS'
    $results += Run-Check 'last-survivor-pending-victim-respawn' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_last_survivor_waits_for_victim_respawn_after_killer_dies','--','--include-ignored') 'AUDIT_LMS_PENDING_REVIVAL'
    $results += Run-Check 'unattributed-death-streak' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_environment_death_clears_deathmatch_streak','--','--include-ignored') 'AUDIT_UNATTRIBUTED_DEATH'
    $results += Run-Check 'default-ffa-earned-streak-on-death' @('test','--locked','-p','client','--features','steam','--offline','tests::ffa_settlement_clears_lava_victim_streak_without_creating_a_kill','--','--include-ignored','--exact') 'AUDIT_DEFAULT_FFA_DEATH_STREAK'
    $results += Run-Check 'posthumous-kill-streak' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_deathmatch_posthumous_kill_does_not_restart_dead_streak','--','--include-ignored') 'AUDIT_POSTHUMOUS_STREAK'
    $results += Run-Check 'avatar-environment-self-kill' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_avatar_environment_death_does_not_award_self_kill','--','--include-ignored') 'AUDIT_AVATAR_SELF_KILL'
    $results += Run-Check 'deathmatch-per-update-kill-hash' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_deathmatch_kill_consumption_does_not_change_world_hash','--','--include-ignored') 'AUDIT_PER_UPDATE_KILL_HASH'
    $results += Run-Check 'deathmatch-network-checkpoint-kill-hash' @('test','--locked','-p','net','--offline','audit_deathmatch_update_grouping_can_trigger_network_desync','--','--include-ignored') 'AUDIT_STEAM_CHECKPOINT_EVENT_HASH'
    $results += Run-Check 'original-normal-damage-points' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_normal_mode_damage_does_not_grant_avatar_points','--','--include-ignored') 'AUDIT_NORMAL_DAMAGE_POINTS'
    $results += Run-Check 'original-lava-credit-damage-awards' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_lava_credit_does_not_change_damage_awards','--','--include-ignored','--exact') 'AUDIT_LAVA_DAMAGE_AWARDS'
    $results += Run-Check 'original-root-assist-contribution' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_root_contribution_can_assist_fireball_kill','--','--include-ignored','--exact') 'AUDIT_ROOT_ASSIST'
    $results += Run-Check 'original-area-root-lava-killer' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_root_area_hit_updates_lava_killer','--','--include-ignored','--exact') 'AUDIT_ROOT_AREA_LAVA'
    $results += Run-Check 'original-area-root-on-pillar' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_root_area_triggers_on_pillar_contact','--','--include-ignored','--exact') 'AUDIT_ROOT_PILLAR_AREA'
    $results += Run-Check 'original-fireball-blast-contribution' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','fireball_blast_contribution_in_default_round','--','--include-ignored','--exact') 'AUDIT_FIREBALL_BLAST_CREDIT'
    $results += Run-Check 'original-fire-staff-burn-target' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_fire_staff_burn_follows_victim','--','--include-ignored','--exact') 'AUDIT_FIRE_STAFF_BURN_TARGET'
    $results += Run-Check 'original-fire-staff-refresh' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_fire_staff_repeated_hits_refresh_one_burn','--','--include-ignored','--exact') 'AUDIT_FIRE_STAFF_REFRESH'
    $results += Run-Check 'original-fire-staff-watch-duration' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_fire_staff_pocket_watch_duration','--','--include-ignored','--exact') 'AUDIT_FIRE_STAFF_WATCH'
    $results += Run-Check 'original-reflected-fireball-mastery' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_reflected_staff_fireball_uses_reflector_mastery','--','--include-ignored','--exact') 'AUDIT_REFLECTED_FIREBALL_MASTERY' 'AUDIT_PRECONDITION_REFLECTED_FIREBALL_LEDGER'
    $results += Run-Check 'original-s015-stream-radius' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_original_s015_stream_projectile_radius','--','--include-ignored') 'AUDIT_ORIGINAL_S015_RADIUS'
    $results += Run-Check 'original-s015-stream-knockback' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_original_s015_stream_hit_has_knockback','--','--include-ignored') 'AUDIT_ORIGINAL_S015_KNOCKBACK'
    $results += Run-Check 'original-s015-stream-spread' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_original_s015_stream_aim_offsets','--','--include-ignored') 'AUDIT_ORIGINAL_S015_SPREAD'
    $results += Run-Check 'original-deathmatch-respawn-delay' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_original_deathmatch_respawn_delay','--','--include-ignored') 'AUDIT_ORIGINAL_DM_RESPAWN'
    $results += Run-Check 'original-rewind-duration-difference' @('test','--locked','-p','game-core','--offline','audit_s006_rewind_delay_scales_with_jn','--','--include-ignored') 'AUDIT_ORIGINAL_REWIND_DURATION'
    $results += Run-Check 'original-windwalk-duration-difference' @('test','--locked','-p','game-core','--offline','audit_s010_state_timer_scales_with_jn','--','--include-ignored') 'AUDIT_ORIGINAL_WINDWALK_DURATION'
    $results += Run-Check 'original-shield-duration-difference' @('test','--locked','-p','game-core','--offline','audit_aegis_duration_scales_once_with_jn','--','--include-ignored') 'AUDIT_ORIGINAL_AEGIS_DURATION'
    $results += Run-Check 'original-boots-exclusivity-difference' @('test','--locked','-p','game-core','--offline','audit_boots_and_lava_boots_are_mutually_exclusive','--','--include-ignored') 'AUDIT_ORIGINAL_BOOTS_EXCLUSIVE'
    $results += Run-Check 'original-zero-score-final-tie' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_final_all_eliminated_zero_scores_requests_extra_round','--','--include-ignored') 'AUDIT_ORIGINAL_ZERO_SCORE_TIE'
    $results += Run-Check 'original-eliminated-teammate-win-gold' @('test','--locked','-p','game-core','--offline','--test','round_config_flow','audit_eliminated_teammate_receives_team_victory_gold','--','--include-ignored') 'AUDIT_ORIGINAL_TEAM_WIN_GOLD'
    $results | Format-Table Check, Status, ExitCode, Passed, Failed -AutoSize | Out-Host
    Write-Host 'REPRODUCED = known counterexample observed; PASS_REVIEW = expectation passed, inspect why.'
    Write-Host 'original-* checks compare to the Warcraft map; differences may be intentional design choices.'
    Write-Host 'BLOCKED = a known earlier assertion prevented testing the named behavior. ERROR = an unclassified failure or unusable test count.'
    Write-Host 'Network scenarios use in-memory transports or local UDP; no check tests real Steam or rendered UI.'
    if ($JsonPath) {
        $results | ConvertTo-Json | Set-Content -LiteralPath $JsonPath -Encoding UTF8
        Write-Host "Results saved to $JsonPath"
    }
    if (@($results | Where-Object { $_.Status -eq 'ERROR' }).Count -gt 0) { exit 1 }
} finally {
    Pop-Location
}
