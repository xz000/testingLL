//! Opt-in GUI for the same FFA frame stream as the three-PC trial.
//! Only the room and presentation are GUI-specific. No second World, local
//! shop prediction, StartConfig, end-of-shopping upload or simulation timer.
use super::super::{FrameClock, FrameError, Phase, Rejection};
use super::{HostCountdown, Opening, Started};
use crate::{logging, steam, Context, Game, GameResult, MatchState, NetCfgSync, World, TICK};
use game_core::shop::{ShopCommand, ShopRejection};
use net::unified::{Action, InputPhase};
use net::{ClientLockstep, FrameData, HostLockstep, Transport};
use net_steam::session::{lobby_member_ids, lobby_owner};

mod checks;
mod migration;
pub(crate) mod recording;
mod returning;
#[cfg(test)]
mod tests;
pub(crate) use returning::Away;

#[derive(Default)]
pub(crate) struct Gate {
    countdown: HostCountdown,
    pub(crate) cancelled: bool,
    // One draw for the upcoming match, even if a player cancels ready.
    // install_unified and reset_to_main_menu both discard the gate.
    layout: Option<(u64, u64)>, // lobby, seed
}

impl Gate {
    // A click / Enter applies only to the roster and settings offered on
    // the previous update. An active timer must never confirm another game.
    fn tick_room<T: Transport>(
        &mut self,
        host: &mut HostLockstep<T>,
        record: &Opening,
        ready: bool,
        pressed: bool,
        dt: f64,
    ) -> Option<(u64, FrameData)> {
        let clock = &mut self.countdown;
        let was_running = clock.pending.is_some();
        let confirm = pressed && clock.offered.as_ref() == Some(record);
        let frame = clock.tick(host, record, ready, confirm, dt);
        if clock.pending.is_some() || frame.is_some() {
            self.cancelled = false;
        } else if was_running || pressed {
            self.cancelled = true;
        }
        frame
    }

    fn seed_for<E>(&mut self, lobby: u64, draw: impl FnOnce() -> Result<u64, E>) -> Result<u64, E> {
        if let Some((room, seed)) = self.layout {
            if room == lobby {
                return Ok(seed);
            }
        }
        let seed = draw()?;
        self.layout = Some((lobby, seed));
        Ok(seed)
    }
}

// Only report the local player's order after applying its authoritative frame.
type LocalShopOutcome = (ShopCommand, Result<(), ShopRejection>);

pub(crate) struct Running {
    checks: checks::Checks,
    recording: Option<recording::Recording>,
    opening: Vec<u8>,
    clock: FrameClock,
    // This is the input sampling budget, independent of client catch-up.
    sampling: f64,
    migration: Option<migration::Migration>,
    last_checkpoint: Option<(std::time::Instant, InputPhase)>,
    buf: Vec<u8>,
}

impl Running {
    fn from_start(start: Started) -> (Self, World, MatchState, Vec<u64>, u8) {
        let Started {
            timeline,
            players,
            slot,
            committed,
        } = start;
        let clock = timeline.clock();
        (
            Self {
                checks: checks::Checks::new(&committed),
                recording: None,
                opening: committed,
                clock,
                sampling: 0.0,
                migration: None,
                last_checkpoint: None,
                buf: vec![0; 256 * 1024],
            },
            timeline.world,
            timeline.meta,
            players,
            slot,
        )
    }

    pub(crate) fn transition_seconds(&self, meta: &MatchState) -> Option<f64> {
        match self.clock.phase(meta) {
            Phase::Transition { left } => Some(left as f64 / super::super::HZ as f64),
            _ => None,
        }
    }

    fn sample_due(&mut self, dt: f64) -> bool {
        self.sampling = crate::accumulate_tick(self.sampling, dt);
        if self.sampling < TICK {
            return false;
        }
        // At most one sample per render. Never replay a click to fill old frames.
        self.sampling %= TICK;
        true
    }

    fn apply(
        &mut self,
        world: &mut World,
        meta: &mut MatchState,
        local: u8,
        seq: u64,
        frame: &FrameData,
    ) -> Result<Option<LocalShopOutcome>, FrameError> {
        let shopping = matches!(self.clock.phase(meta), Phase::Shopping { .. });
        let rejected = self.clock.apply_frame(world, meta, seq, frame)?;
        if !shopping {
            return Ok(None);
        }
        let Some(Action::Shop { command, .. }) = frame
            .get(local as usize)
            .and_then(|(_, b)| Action::decode(b))
        else {
            return Ok(None);
        };
        let result = match rejected.into_iter().find(|(slot, _)| *slot == local) {
            Some((_, Rejection::Shop(e))) => Err(e),
            Some(_) => return Ok(None),
            None => Ok(()),
        };
        logging::log(&format!(
            "[unified] shop seq={seq} slot={local} command={command:?} result={result:?}"
        ));
        Ok(Some((command, result)))
    }
}

// Do not consult a client's preview settings or local countdown here. An
// authoritative opening fixes compact slots even if a roster refresh was late.
fn accept_opening<T: Transport>(
    cli: &mut ClientLockstep<T>,
    lobby: u64,
    owner: u64,
    me: u64,
    buf: &mut [u8],
) -> Result<Option<Started>, FrameError> {
    if owner == 0 || cli.pending_len() == 0 {
        return Ok(None);
    }
    Started::poll(cli, lobby, owner, me, buf)
}

fn send<T: Transport>(
    host: Option<&mut HostLockstep<T>>,
    cli: Option<&mut ClientLockstep<T>>,
    action: Action,
) -> Result<(), FrameError> {
    let bytes = action.encode();
    match (host, cli) {
        (Some(host), None) => {
            host.set_local_input(Some(bytes));
            Ok(())
        }
        (None, Some(cli)) => cli.send_input(&bytes).map_err(|_| FrameError::Transport),
        _ => Err(FrameError::InvalidSetup),
    }
}

impl Game {
    /// Optional per-frame evidence, independent of periodic in-game comparisons.
    fn trace_unified_frame(hash: u64, seq: u64, frame: FrameData) {
        use game_core::world_ser::state_hash_bytes;
        let encoded = net::Packet::Frame {
            seq,
            entries: frame,
        }
        .encode();
        logging::log(&format!(
            "[unified-frame] seq={seq} input={:016x} world={:016x}",
            state_hash_bytes(&encoded),
            hash
        ));
    }

    fn install_unified(&mut self, start: Started, now: f64) {
        if let Some(t) = self.steam_transport() {
            t.clear_member_history();
        }
        let returning = self.steam_rejoin_handshaking;
        self.steam_rejoin_handshaking = false;
        self.steam_rejoin_started_at = 0.0;
        self.unified_away = None;
        self.desync_detected = false;
        let (mut running, world, meta, players, slot) = Running::from_start(start);
        if crate::replay::capture_enabled() || self.local_settings.record_replay {
            running.begin_recording(&world, &meta, returning, self.replay_chat_recording_enabled());
        }
        let trace = (self.net_diag && !returning).then(|| vec![(0, running.opening.clone())]);
        if !returning {
            logging::log(&format!(
                "[unified] opening seq=0 slot={slot} players={players:?} bytes={} battle_seq={} seed={}",
                running.opening.len(),
                running.clock.battle_seq,
                world.round_seed
            ));
        }
        self.discard_room_cfg();
        // Same Steam room. Keep the draft, IME and send cooldown through opening.
        if returning {
            self.lobby_chat = Default::default();
        }
        self.steam_in_lobby = false;
        self.steam_my_index = slot;
        self.steam_online = players.clone();
        // Display names are optional, the SteamID to slot mapping is not.
        self.steam_roster = players
            .iter()
            .enumerate()
            .map(|(i, &id)| {
                let name = self
                    .steam_roster
                    .iter()
                    .find(|(_, _, v)| *v == id)
                    .map(|(_, name, _)| name.clone())
                    .unwrap_or_default();
                (i as u8, name, id)
            })
            .collect();
        self.steam_participants = players;
        self.world = world;
        self.match_cfg = meta.config.clone();
        self.meta = meta;
        self.reseed_presentation();
        self.clear_match_transient_input();
        self.learn_hitboxes.clear();
        self.prev_player_pos.clear();
        self.pre_game_config = self.meta.is_first_config();
        self.net_cfg = NetCfgSync::Idle;
        self.steam_manual_countdown = false;
        self.accumulator = 0.0;
        self.unified_gate = Gate::default();
        self.unified = Some(running);
        self.steam_note_host_alive(now);
        self.save_unified_checkpoint(true);
        if let Some(frame) = trace {
            Self::trace_unified_frame(game_core::world_ser::state_hash(&self.world), 0, frame);
        }
    }

    fn fail_unified(&mut self, reason: &str) {
        logging::log(&format!("[unified] ended: {reason}"));
        if self.steam_in_lobby {
            // No opening was installed. Keep any return ticket from an earlier game.
            self.steam_leave_room();
        } else {
            self.unified_away = None;
            self.reset_to_main_menu(false);
        }
        self.menu_hint = crate::i18n::t(reason).to_owned();
    }

    pub(crate) fn poll_unified_opening(&mut self, ctx: &Context, buf: &mut [u8]) -> GameResult {
        let (Some(lobby), Some(cli)) = (self.steam_lobby_id, self.steam_cli_ls.as_mut()) else {
            self.fail_unified("无法确认开局房间");
            return Ok(());
        };
        let owner = lobby_owner(cli.transport_ref(), lobby);
        let now = ctx.time.time_since_start().as_secs_f64();
        match accept_opening(cli, lobby, owner, self.steam_my_id, buf) {
            Ok(Some(start)) => self.install_unified(start, now),
            Ok(None)
                if self.steam_room_clock.opening_timed_out(ctx.time.time_since_start()) =>
            {
                self.fail_unified("等待房主开局超时")
            }
            Ok(None) => (),
            Err(e) => self.fail_unified(&format!("无效开局帧 {e:?}")),
        }
        Ok(())
    }

    pub(crate) fn tick_unified_opening(&mut self, ctx: &Context, dt: f64, confirm: bool) -> GameResult {
        let now = ctx.time.time_since_start().as_secs_f64();
        self.accumulator = 0.0;
        if self.steam_room_clock.roster_due(ctx.time.time_since_start()) {
            self.steam_refresh_roster();
        }
        self.steam_refresh_network_info(ctx);
        self.steam_refresh_presence(now);
        let (Some(lobby), Some(host)) = (self.steam_lobby_id, self.steam_host_ls.as_mut()) else {
            self.fail_unified("无法确认开局房间");
            return Ok(());
        };
        let me = self.steam_my_id;
        let mut players = lobby_member_ids(host.transport_ref(), lobby);
        let owner_ok = lobby_owner(host.transport_ref(), lobby) == me && players.contains(&me);
        players.retain(|id| *id != me);
        players.sort_unstable();
        players.insert(0, me);
        let seed = match self.unified_gate.seed_for(lobby, getrandom::u64) {
            Ok(seed) => seed,
            Err(e) => {
                logging::log(&format!("[unified] layout seed unavailable: {e}"));
                self.fail_unified("无法生成本局地图种子");
                return Ok(());
            }
        };
        let gate = &self.unified_gate.countdown;
        let match_id = gate
            .pending
            .as_ref()
            .or(gate.offered.as_ref())
            .map(|p| p.match_id)
            .unwrap_or_else(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos() as u64)
            });
        let record = Opening {
            lobby,
            match_id,
            players,
            seed,
            rules: self.match_cfg.clone(),
        };
        let cancelled = self.unified_gate.cancelled;
        let emitted = self.unified_gate.tick_room(
            host,
            &record,
            owner_ok && self.steam_local_ready,
            confirm,
            dt,
        );
        let gate = &self.unified_gate.countdown;
        self.steam_manual_start_pending = gate.offered.is_some();
        self.steam_manual_countdown = gate.pending.is_some() && record.players.len() < host.expected_clients() + 1;
        self.steam_countdown = gate.remaining as f32;
        self.steam_was_all_ready = gate.pending.is_some();
        self.steam_all_ready = self.steam_was_all_ready;
        if confirm && self.steam_manual_countdown {
            eprintln!("[steam-host] host confirms underfull start ({}/{} clients) -> {}s countdown",
                host.present_clients_count(), host.expected_clients(), crate::STEAM_READY_COUNTDOWN_SECS);
        }
        if self.unified_gate.cancelled && !cancelled {
            eprintln!("[unified-room] opening cancelled; recheck roster, settings and readiness");
        }
        if emitted.is_none() {
            let manual_ms = if self.steam_manual_countdown {
                (gate.remaining * 1000.0).ceil() as u16
            } else {
                0
            };
            host.broadcast_roster_ready(self.steam_local_ready, manual_ms);
        }
        if self.net_diag && self.steam_room_clock.log_due(ctx.time.time_since_start()) {
            logging::log(&format!(
                "[unified-room] present_clients={}/{} ready={} local_ready={} countdown={:.2}",
                host.present_clients_count(),
                host.expected_clients(),
                host.ready_clients_count(),
                self.steam_local_ready,
                self.steam_countdown
            ));
        }
        if let Some((seq, entries)) = emitted {
            match Started::apply(lobby, me, me, seq, &entries) {
                Ok(start) => {
                    steam::publish_lobby_match_roster(host.transport_ref(), lobby, &start.players);
                    self.install_unified(start, now);
                }
                Err(e) => self.fail_unified(&format!("无法应用开局帧 {e:?}")),
            }
        }
        Ok(())
    }

    pub(crate) fn submit_unified_order(&mut self, round: u32, command: ShopCommand) {
        if self.steam_migrating
            || self.steam_paused_now()
            || !self
                .unified
                .as_ref()
                .is_some_and(|r| r.clock.input_phase(&self.meta) == InputPhase::Shop(round))
        {
            return;
        }
        if let Err(e) = send(
            self.steam_host_ls.as_mut(),
            self.steam_cli_ls.as_mut(),
            Action::Shop { round, command },
        ) {
            logging::log(&format!("[unified] order send failed {e:?}"));
            self.audio.play(crate::audio::AudioCue::UiError);
        }
    }

    // Preserve the terminal frame cache, without starting legacy snapshot service.
    pub(crate) fn unified_service_results(&mut self) {
        if let (Some(host), Some(run)) = (&mut self.steam_host_ls, &mut self.unified) {
            run.serve(host, &self.world, &self.meta);
        } else if let (Some(cli), Some(run)) = (&mut self.steam_cli_ls, &mut self.unified) {
            // The terminal frame can precede its hash. Never run another tick
            // or wait to display the results just for this diagnostic.
            if run.checks.pending() && cli.pump_learning(&mut run.buf).is_ok() {
                self.desync_detected |= run.checks.compare(cli, self.net_diag);
            }
        }
    }

    pub(crate) fn unified_update(&mut self, ctx: &Context, dt: f64, gameplay: bool) {
        let now = ctx.time.time_since_start().as_secs_f64();
        self.steam_refresh_network_info(ctx);
        self.steam_refresh_presence(now);
        if self.steam_migrating {
            self.tick_unified_migration(now);
            return;
        }
        let Some(run) = self.unified.as_mut() else {
            return;
        };
        let phase = run.clock.phase(&self.meta);
        if let Some(host) = self.steam_host_ls.as_mut() {
            host.set_local_identity(self.steam_my_id);
            host.set_pause_budget_default(self.match_cfg.pause_budget);
            run.serve(host, &self.world, &self.meta);
            if host.is_superseded() {
                self.fail_unified("房主权限已失效");
                return;
            }
            if let Some(want) = self.pause_pending.take() {
                if want {
                    host.request_pause(self.steam_my_id);
                } else {
                    host.request_resume();
                }
            }
            host.auto_drop_silent(now, crate::STEAM_CLIENT_SILENT_SECS);
            if host.take_online_dirty() || now - self.steam_last_online_bcast_at >= 2.0 {
                self.steam_online = host.online_ids(self.steam_my_id);
                host.broadcast_participants(&self.steam_online);
                self.steam_last_online_bcast_at = now;
            }
        } else if let Some(cli) = self.steam_cli_ls.as_mut() {
            if let Some(want) = self.pause_pending.take() {
                if let Err(e) = cli.send_pause_req(self.steam_my_id, !want) {
                    logging::log(&format!("[unified] pause request failed {e:?}"));
                }
            }
            // Dispatch only. Do not consume even one frame ahead of the step budget.
            let Ok(traffic) = cli.pump_learning(&mut run.buf) else {
                self.fail_unified("接收权威帧失败");
                return;
            };
            if let Some(ids) = cli.take_online_participants() {
                self.steam_online = ids;
            }
            let departed = cli.take_host_left();
            // A queued later frame is not fresh proof the host is alive.
            if departed.is_some() || self.steam_host_timeout(now, traffic, true, false).is_some() {
                self.begin_unified_migration(now, departed);
                return;
            }
        }

        if gameplay && !self.steam_paused_now() {
            match phase {
                Phase::Shopping { .. } => self.poll_shop_ui(ctx),
                Phase::Battle => self.poll_input(ctx),
                _ => {}
            }
        }
        // Only borrow the driver out after GUI order submission. All failure
        // paths below end the match instead of falling through to legacy play.
        let Some(mut run) = self.unified.take() else {
            return;
        };
        let result = self.drive_unified(&mut run, dt);
        if let Some(cli) = self.steam_cli_ls.as_mut() {
            // Also runs on updates with no simulation steps (pause or missing frame).
            self.desync_detected |= run.checks.compare(cli, self.net_diag);
        }
        self.unified = Some(run);
        if let Err(e) = result {
            self.fail_unified(&format!("统一帧中断 {e:?}"));
        } else {
            self.save_unified_checkpoint(false);
        }
    }

    fn drive_unified(&mut self, run: &mut Running, dt: f64) -> Result<(), FrameError> {
        let host_side = self.steam_host_ls.is_some();
        if !host_side && run.sample_due(dt) {
            let action = if run.clock.phase(&self.meta) == Phase::Battle && !self.steam_paused_now()
            {
                Action::Battle {
                    round: self.meta.round,
                    input: self.local_player_input(),
                }
            } else {
                Action::Idle
            };
            send(None, self.steam_cli_ls.as_mut(), action)?;
        }
        self.accumulator = crate::accumulate_tick(self.accumulator, dt);
        let mut steps = 0;
        loop {
            let pending = self.steam_cli_ls.as_ref().map_or(0, |c| c.pending_len());
            if !crate::should_step_more(self.accumulator, pending, steps) {
                break;
            }
            let before = run.clock.input_phase(&self.meta);
            let (seq, frame) = if host_side {
                // Pause countdown uses real ticks, never display refresh rate.
                let host = self.steam_host_ls.as_mut().ok_or(FrameError::Transport)?;
                host.tick_pause();
                if host.is_paused() {
                    self.accumulator -= TICK;
                    continue;
                }
                if let InputPhase::Battle(round) = before {
                    let action = Action::Battle {
                        round,
                        input: self.local_player_input(),
                    };
                    send(self.steam_host_ls.as_mut(), None, action)?;
                }
                self.steam_host_ls
                    .as_mut()
                    .and_then(|h| h.try_emit())
                    .ok_or(FrameError::Transport)?
            } else {
                let cli = self.steam_cli_ls.as_mut().ok_or(FrameError::Transport)?;
                if cli.pause_view().paused {
                    self.accumulator = 0.0;
                    break;
                }
                let seq = cli.expect_seq();
                let Some(frame) = cli
                    .step_frame(&mut run.buf)
                    .map_err(|_| FrameError::Transport)?
                else {
                    // Never pay for missing ticks by skipping authoritative frames.
                    self.accumulator = self.accumulator.min(TICK);
                    break;
                };
                (seq, frame)
            };
            if matches!(before, InputPhase::Battle(_)) {
                self.prev_player_pos = self.world.players.iter().map(|p| p.pos).collect();
            }
            let feedback = run.apply(
                &mut self.world,
                &mut self.meta,
                self.steam_my_index,
                seq,
                &frame,
            )?;
            let after = run.clock.input_phase(&self.meta);
            recording::applied(&mut run.recording, &run.clock, &self.world, &self.meta, seq, &frame);
            let sampled = run.checks.after_frame(
                self.steam_host_ls.as_mut(), &self.world, seq, before, before != after,
            );
            if self.net_diag {
                let hash = sampled.unwrap_or_else(|| game_core::world_ser::state_hash(&self.world));
                Self::trace_unified_frame(hash, seq, frame);
            }
            if let Some(host) = self.steam_host_ls.as_mut() {
                host.set_unified_input_phase(after);
                self.host_frame_count += 1;
            }
            if let Some((cmd, result)) = feedback {
                self.shop_feedback(cmd, result);
            }
            if matches!(before, InputPhase::Battle(_)) {
                self.note_self_cast();
            }
            self.accumulator = (self.accumulator - TICK).max(0.0);
            steps += 1;
            if before != after {
                logging::log(&format!(
                    "[unified] seq={seq} {before:?} -> {after:?} world={:016x} gold={:?}",
                    game_core::world_ser::state_hash(&self.world),
                    self.meta
                        .profiles
                        .iter()
                        .map(|p| p.gold)
                        .collect::<Vec<_>>()
                ));
                self.clear_match_transient_input();
                self.learn_hitboxes.clear();
                self.prev_player_pos.clear();
                if after == InputPhase::Frozen {
                    self.pre_game_config = false;
                    self.reseed_round_presentation();
                }
                if after == InputPhase::Finished {
                    self.accumulator = 0.0;
                    break;
                }
            }
        }
        Ok(())
    }
}
