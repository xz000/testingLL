//! GUI ticks keep the original Steam transport live while the lobby catches
//! up with Leave. No stepping, orders or local profile uploads during the wait.
use super::super::{
    recovery::{loss, LobbyView},
    Timeline,
};
use super::*;
use super::returning::ReturnNotice;
use game_core::world_ser::state_hash_bytes;
use net::Peer;

pub(super) struct Migration {
    since: f64,
    previous: u64,
    departed: Option<u64>,
    recent_return: Option<u64>,
    rejoining: Option<ReturnNotice>,
    last_evidence: Option<(u64, bool, bool, bool, Option<ReturnNotice>, bool)>,
    follow: Option<loss::Follow>,
    state: Timeline,
}

enum Progress<T: Transport> {
    Waiting,
    Resume,
    // Allocate once on promotion. Waiting polls do not carry a whole host.
    Promoted(Box<HostLockstep<T>>),
    Following(loss::Restored),
}

impl Migration {
    fn finish_if_interrupted<T: Transport>(
        &self,
        c: &ClientLockstep<T>,
        run: &mut Running,
        view: &LobbyView<'_>,
    ) -> bool {
        if !self.follow.as_ref().is_some_and(|f| f.snapshot_source_unconfirmed(c, view)) {
            return false;
        }
        // The peer's pending frames belong to a baseline we never installed.
        // Only the pre-handoff segment is playable; don't start a new election.
        logging::log(&format!(
            "[unified] snapshot source unconfirmed peer={:?} owner={} next={} returning to menu",
            c.host_peer(), view.owner, run.clock.next_seq
        ));
        run.end_segment(recording::SegmentEnd::Menu, &self.state.world, &self.state.meta);
        true
    }

    fn finish_if_expired(&self, now: f64, run: &mut Running, world: &World, meta: &MatchState) -> bool {
        if now - self.since < crate::STEAM_REJOIN_TIMEOUT_SECS {
            return false;
        }
        // Only this client's wait ended. Seal the last installed state, never
        // an unconfirmed takeover or the result of an unfinished election.
        logging::log(&format!(
            "[unified] migration timeout previous={} next={} returning to menu",
            self.previous, run.clock.next_seq
        ));
        run.end_segment(recording::SegmentEnd::Menu, world, meta);
        true
    }

    fn start(since: f64, previous: u64, departed: Option<u64>, state: Timeline) -> Self {
        Self {
            since,
            previous,
            departed,
            recent_return: None,
            rejoining: None,
            last_evidence: None,
            follow: None,
            state,
        }
    }

    fn observe_rejoin(&mut self, opening: &[u8], lobby: u64, peer: u64, value: &str) {
        self.rejoining = if peer == self.previous {
            returning::read_notice(opening, lobby, value)
        } else {
            None
        };
    }

    fn poll<T: Transport>(
        &mut self,
        client: &mut Option<ClientLockstep<T>>,
        run: &mut Running,
        view: LobbyView<'_>,
        trace: bool,
    ) -> Result<Progress<T>, FrameError> {
        let c = client.as_mut().ok_or(FrameError::InvalidSlot)?;
        let Peer::Steam { id: me, conn: None } = c.transport_ref().local() else {
            return Err(FrameError::InvalidSlot);
        };
        // Restored can only corroborate following a different owner. Never
        // use a completed return to promote ourselves in a later election.
        let notice = self.rejoining.take();
        let rejoining = match notice {
            Some(ReturnNotice::Waiting) => Some(self.previous),
            Some(ReturnNotice::Restored) if me != view.owner && view.owner != self.previous => {
                Some(self.previous)
            }
            _ => None,
        };
        let returned = self.recent_return.take();
        if self.follow.as_ref().is_some_and(|f| f.can_reselect(&view)) {
            self.follow = None;
            logging::log(&format!(
                "[unified] owner changed before takeover owner={} expect={} pending={}",
                view.owner, c.expect_seq(), c.pending_len()
            ));
        }
        if let Some(follow) = &mut self.follow {
            let observation = loss::Election { view, leave: self.departed, returned, rejoining };
            return Ok(
                match follow.poll(c, &mut self.state, &run.opening, observation, &mut run.buf)? {
                    Some(restored) => Progress::Following(restored),
                    None => Progress::Waiting,
                },
            );
        }
        let heard = c
            .pump_learning(&mut run.buf)
            .map_err(|_| FrameError::Transport)?;
        self.departed = c.take_host_left().or(self.departed);
        if c.host_peer() != (Peer::Steam { id: self.previous, conn: None }) {
            return Err(FrameError::InvalidRecovery);
        }
        let election = loss::Election {
            view,
            leave: self.departed,
            returned,
            rejoining,
        };
        let view = &election.view;
        let present = view.members.contains(&self.previous);
        let leave = election.leave == Some(self.previous);
        let returned = election.returned == Some(self.previous);
        let yielding = rejoining == Some(self.previous);
        if trace {
            let owner = view.owner;
            let early = c.early_rejoin_count();
            // Trace the first early request, not every repeated packet.
            let evidence = (owner, present, leave, returned, notice, early != 0);
            if self.last_evidence != Some(evidence) {
                self.last_evidence = Some(evidence);
                logging::log(&format!(
                    "[unified] migration check owner={owner} previous_present={present} leave={leave} recent_return={returned} rejoining={yielding} early_rejoins={early} expect={} pending={} notice={notice:?}",
                    c.expect_seq(), c.pending_len()
                ));
            }
        }
        // A temporary loss of traffic may resolve before an ownership change.
        // Never retarget merely because another participant sent Takeover.
        if !election.observed_departure(self.previous) {
            if self.departed.is_none() && !yielding && view.owner == self.previous && heard {
                return Ok(Progress::Resume);
            }
            return Ok(Progress::Waiting);
        }
        if view.owner == self.previous
            || !view.members.contains(&me)
            || !view.members.contains(&view.owner)
            || view.owner == 0
        {
            return Ok(Progress::Waiting);
        }
        if trace {
            let evidence = if !present {
                "absent"
            } else if leave && returned {
                "leave_and_return"
            } else if notice == Some(ReturnNotice::Restored) {
                if returned { "return_and_restored" } else { "leave_and_restored" }
            } else if returned {
                "return_and_notice"
            } else {
                "leave_and_notice"
            };
            logging::log(&format!(
                "[unified] migration candidate owner={} previous={} evidence={evidence}",
                view.owner, self.previous
            ));
        }
        if me == view.owner {
            let c = client.take().ok_or(FrameError::InvalidSlot)?;
            let (host, _) = loss::promote_observed(
                c,
                &mut self.state,
                &run.opening,
                election,
                &mut run.buf,
                None,
                |seq, frame, state| {
                    recording::applied(
                        &mut run.recording, &state.clock(), &state.world, &state.meta, seq, &frame,
                    );
                    if trace {
                        Game::trace_unified_frame(game_core::world_ser::state_hash(&state.world), seq, frame);
                    }
                },
            )?;
            Ok(Progress::Promoted(Box::new(host)))
        } else {
            let view_owner = view.owner;
            let previous_present = view.members.contains(&self.previous);
            self.follow = Some(loss::Follow::begin(
                c,
                &self.state,
                &run.opening,
                election,
            )?);
            logging::log(&format!(
                "[unified] successor verified owner={view_owner} previous_present={previous_present}"
            ));
            Ok(Progress::Waiting)
        }
    }
}

impl Running {
    pub(crate) fn migration_elapsed(&self, now: f64) -> Option<f64> {
        self.migration.as_ref().map(|m| now - m.since)
    }
}

impl Game {
    pub(super) fn begin_unified_migration(&mut self, now: f64, departed: Option<u64>) {
        let Some(run) = self.unified.as_mut() else {
            return;
        };
        let Some(Peer::Steam {
            id: previous,
            conn: None,
        }) = self.steam_cli_ls.as_ref().map(|c| c.host_peer())
        else {
            self.fail_unified("无法核对原房主");
            return;
        };
        let Ok(state) = Timeline::restore(&run.clock.capture(&self.world, &self.meta)) else {
            self.fail_unified("无法保存当前对局进度");
            return;
        };
        logging::log(&format!(
            "[unified] migration old={previous} left={} next={}",
            departed == Some(previous),
            state.next_seq
        ));
        run.migration = Some(Migration::start(now, previous, departed, state));
        self.steam_migrating = true;
        // The hidden pause dialog must not consume input or confirm a stale request.
        self.pause_confirm = false;
        self.pause_pending = None;
        self.clear_match_transient_input();
        self.tick_unified_migration(now);
    }

    pub(super) fn tick_unified_migration(&mut self, now: f64) {
        let (Some(lobby), Some(c), Some(run)) = (
            self.steam_lobby_id,
            self.steam_cli_ls.as_ref(),
            self.unified.as_mut(),
        ) else {
            self.fail_unified("接管时房间连接丢失");
            return;
        };
        let Some(mut pending) = run.migration.take() else {
            self.fail_unified("房主交接状态丢失");
            return;
        };
        if pending.finish_if_expired(now, run, &self.world, &self.meta) {
            // Keep steam_migrating set until reset reads the last validated
            // checkpoint. The normal rejoin path still checks the live match.
            self.reset_to_main_menu(true);
            self.menu_hint = crate::i18n::t("对局连接超时，已返回主菜单").to_owned();
            return;
        }
        let owner = lobby_owner(c.transport_ref(), lobby);
        let members = lobby_member_ids(c.transport_ref(), lobby);
        if members.contains(&pending.previous) && c.transport_ref().servers_online() {
            if let Some(value) = c.transport_ref().lobby_member_data(lobby, pending.previous, returning::REJOIN_KEY) {
                pending.observe_rejoin(&run.opening, lobby, pending.previous, &value);
            }
        }
        if members.contains(&pending.previous) {
            let window = std::time::Duration::from_secs_f64(crate::STEAM_REJOIN_TIMEOUT_SECS);
            pending.recent_return = c.transport_ref()
                .recent_lobby_return(lobby, pending.previous, window)
                .then_some(pending.previous);
        }
        let view = LobbyView {
            lobby,
            owner,
            members: &members,
        };
        if pending.finish_if_interrupted(c, run, &view) {
            // Keep steam_migrating set. reset reads only the last verified
            // opening ticket, not a checkpoint made with the uncommitted peer.
            self.reset_to_main_menu(true);
            self.menu_hint = crate::i18n::t("房主交接中断，若对局仍在可重新归队").to_owned();
            return;
        }
        let slot = self.steam_my_index;
        let outcome = pending.poll(&mut self.steam_cli_ls, run, view, self.net_diag);
        let next = |state: &Timeline| {
            (
                state.next_seq,
                state_hash_bytes(&state.recovery_bytes(&run.opening)),
            )
        };
        let msg = match outcome {
            Ok(Progress::Waiting) => {
                run.migration = Some(pending);
                return;
            }
            Ok(Progress::Resume) => {
                if let Some(c) = &self.steam_cli_ls {
                    c.transport_ref().clear_member_history();
                }
                self.steam_migrating = false;
                self.accumulator = 0.0;
                run.sampling = 0.0;
                self.steam_note_host_alive(now);
                logging::log("[unified] original host resumed");
                return;
            }
            Ok(Progress::Promoted(mut host)) => {
                host.transport_ref().clear_member_history();
                returning::clear_on_promotion(host.transport_ref(), lobby);
                let (seq, hash) = next(&pending.state);
                logging::log(&format!("[unified] promoted slot={slot} owner={owner} next={seq} bytes_hash={hash:016x}"));
                if self.net_diag {
                    let pause = host.pause_view();
                    let remaining: Vec<_> = self.steam_participants.iter()
                        .map(|&id| host.pause_budget_of(id)).collect();
                    logging::log(&format!(
                        "[unified] inherited pause active={} resume_in={} remaining_by_slot={remaining:?}",
                        pause.paused, pause.resume_in
                    ));
                }
                host.mark_online_dirty();
                steam::publish_lobby_match_roster(
                    host.transport_ref(),
                    lobby,
                    &self.steam_participants,
                );
                self.steam_host_ls = Some(*host);
                self.app = crate::AppState::SteamHost {
                    players: self.steam_participants.len() as u8,
                };
                "你已接任房主"
            }
            Ok(Progress::Following(restored)) => {
                // Only a verified new baseline replaces the local World.
                self.desync_detected = false;
                if let Some(c) = &self.steam_cli_ls {
                    c.transport_ref().clear_member_history();
                }
                let (seq, hash) = next(&pending.state);
                logging::log(&format!("[unified] following slot={slot} owner={owner} next={seq} bytes_hash={hash:016x} {restored:?} previous_present={}", members.contains(&pending.previous)));
                if restored.shop_changed {
                    "已切换房主，近期购买有变动，请核对装备和技能"
                } else if restored.replaced_settlement {
                    "已切换房主，上回合结算可能有变动"
                } else if restored.discarded > 0 {
                    "已切换房主，进度已回退到新房主的记录"
                } else {
                    "已切换房主"
                }
            }
            Err(e) => {
                self.fail_unified(&format!("房主交接校验失败 {e:?}"));
                return;
            }
        };
        run.checks.reset();
        run.record_handoff(&pending.state);
        run.clock = pending.state.clock();
        run.sampling = 0.0;
        self.world = pending.state.world;
        self.meta = pending.state.meta;
        self.steam_online = self
            .steam_participants
            .iter()
            .copied()
            .filter(|p| *p != pending.previous && members.contains(p))
            .collect();
        self.pre_game_config = self.meta.is_first_config();
        self.steam_migrating = false;
        self.steam_toast = (crate::i18n::t(msg).to_owned(), now + 6.0);
        self.accumulator = 0.0;
        self.pause_pending = None;
        self.prev_player_pos.clear();
        self.learn_hitboxes.clear();
        self.clear_match_transient_input();
        self.reseed_round_presentation();
        self.steam_note_host_alive(now);
        self.save_unified_checkpoint(true);
    }
}

#[cfg(test)]
mod tests;
