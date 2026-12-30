//! Steam 联机逻辑（`feature = "steam"` 门控）。
//!
//! 这些方法原本散布在 `main.rs` 的 `impl Game` 里，现集中到本模块以便独立阅读与维护。
//! **关键**：所有 `steam_*` 字段仍属 `Game`，方法仍通过 `impl Game` 访问 `self`——
//! 因此这是**纯逻辑分组**，不改变任何行为与借用关系（局域网/单机路径不受影响）。
//!
//! **当前包含**（逻辑类已全部迁入）：
//! - 掉线/重连/迁移/接管：`poll_steam_migration`（含「先探测重连、再选举迁移」）· `steam_do_takeover` · `clear_transient_input`
//! - presence：`steam_transport` · `steam_current_room_info` · `steam_set/clear/refresh_presence`
//! - 社交/状态/工具：`steam_ping_of` · `steam_refresh_network_info` · `steam_draw_avatar` · `steam_ensure_leaderboard` · `steam_record_match_result`
//! - 好友/会话：`steam_refresh_friends` · `steam_mark_played_with`（近期一起玩过）· `steam_ensure_session` · `steam_enter_from_invite`
//!
//! **剩余仍在 `main.rs`**（多为 UI/大厅流程/渲染长方法，暂不迁移）：`steam_lobby_update` · `steam_lobby_act` ·
//! `steam_lobby_create_update` · `steam_lobby_list_update` · `enter_steam_mode` · `steam_config_update` ·
//! `steam_friend_list_update` · `steam_refresh_roster` · `steam_leave_room` ·
//! `draw_steam_ready_overlay` · `draw_steam_friend_panel` · `draw_steam_lobby_list`。
//!
//! 编译说明：默认构建（不启用 `steam` feature）时本模块所有方法都不编译，
//! `main.rs` 的调用点（如 `update` 里的 steam 分支）同样被 `#[cfg(feature = "steam")]` 门控，
//! 故默认路径完全不含 Steam 逻辑。启用 `--features client/steam` 才编译本模块。

use super::*;

#[cfg(feature = "steam")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RoomSearch {
    Idle,
    Searching,
    Complete,
    Failed(&'static str),
}

#[cfg(feature = "steam")]
impl RoomSearch {
    pub(crate) fn should_start(self, refresh: bool, elapsed: f64) -> bool {
        match self {
            Self::Idle => true,
            Self::Searching => false,
            _ => refresh && elapsed >= LOBBY_REFRESH_COOLDOWN_SECS,
        }
    }

    pub(crate) fn failure(error: &std::io::Error) -> Self {
        Self::Failed(match error.kind() {
            std::io::ErrorKind::TimedOut => "搜索房间超时",
            std::io::ErrorKind::NotConnected => "Steam 不可用",
            _ => "搜索房间失败",
        })
    }
}

#[cfg(feature = "steam")]
mod checkpoint;
#[cfg(feature = "steam")]
pub(super) mod room_edit;
#[cfg(feature = "steam")]
pub(super) mod room_time;
#[cfg(feature = "steam")]
pub(super) use checkpoint::Checkpoint;

#[cfg(any(feature = "unified-ffa", all(feature = "steam", test)))]
pub(super) mod timeline;
#[cfg(all(feature = "steam", test))]
pub(super) mod test_wire;

#[cfg(any(feature = "steam", test))]
fn rolls_back_settlement(
    current: &MatchState,
    current_seq: u64,
    world: &World,
    restored: &MatchState,
    seq: u64,
) -> bool {
    // The first shop and round one share a round number. Only a recorded
    // placement proves that this same round has already been settled.
    seq == current_seq
        && restored.round == current.round
        && restored.phase == MatchPhase::Fighting
        && matches!(current.phase, MatchPhase::Learning | MatchPhase::Finished)
        && !current.is_first_config()
        && current.round_placements.len() >= current.round as usize
        && uses_steam_round_boundary(true, world, current)
}

#[cfg(any(feature = "steam", test))]
fn accepts_same_host_recovery(
    current: &MatchState,
    current_seq: u64,
    world: &World,
    restored: &MatchState,
    seq: u64,
) -> bool {
    if seq < current_seq || rolls_back_settlement(current, current_seq, world, restored, seq) {
        return false;
    }
    if current.phase != MatchPhase::Fighting || restored.phase != MatchPhase::Learning {
        return true;
    }
    // A client that missed the terminal frame can recover from an already
    // settled World. A first-shop or previous-round snapshot cannot move it back.
    seq > current_seq
        && restored.round >= current.round
        && !restored.is_first_config()
        && restored.round_placements.len() >= restored.round as usize
        && uses_steam_round_boundary(true, world, restored)
        && world.round_over()
}

#[cfg(any(feature = "steam", test))]
fn preserve_local_learning_config(
    current: &MatchState,
    current_seq: u64,
    current_slot: u8,
    recovery: &mut net::lockstep::RejoinedWorld,
) {
    preserve_local_shop_config(current, current_seq, current_slot, false, recovery);
}

#[cfg(any(feature = "steam", test))]
fn preserve_local_shop_config(
    current: &MatchState,
    current_seq: u64,
    current_slot: u8,
    cutoff: bool,
    recovery: &mut net::lockstep::RejoinedWorld,
) {
    let restored = &mut recovery.meta;
    let same_shop = if cutoff && current.phase == MatchPhase::Fighting {
        current.round == restored.round + u32::from(!restored.is_first_config())
    } else {
        current.phase == MatchPhase::Learning && current.round == restored.round
            && current.is_first_config() == restored.is_first_config()
    };
    if current_seq != recovery.seq
        || current_slot != recovery.index
        || restored.phase != MatchPhase::Learning
        || !same_shop
    {
        return;
    }
    let id = u32::from(current_slot);
    let Some(local) = current.profiles.iter().find(|profile| profile.player_id == id) else { return; };
    let Some(profile) = restored.profiles.iter_mut().find(|profile| profile.player_id == id) else { return; };
    // Learning purchases are made by the slot owner. Preserve that slot's
    // newest local config and keep the authoritative snapshot's team and stats.
    game_core::progress::PlayerConfig::from_profile(local).apply_to(profile);
}

/// R3'：确定性选举新 host = Steam 仲裁的当前 `lobby_owner`（`owner`），全员从后端读到同一值。
/// 仅当 owner 合法（非 0 / 非旧 host / 在本局在线参与集）时返回它；**否则返回 0（不选举）**。
///
/// 为何**不做**“最小 SteamID 回退”（2026-10-08 真机教训）：若 owner 仍是旧 host（说明 Steam 尚未把
/// ownership 移交 / 旧 host 可能还活着），回退会让自己“抢”当 host → 随后又被 R4② 自栅栏打回，
/// 造成误接管与后续混乱。无法确定合法 owner 时，应由调用方继续探测，超时则回菜单。纯函数，便于单测。
#[cfg_attr(not(feature = "steam"), allow(dead_code))]
pub(crate) fn elect_new_host(owner: u64, old_host: u64, online: &[u64]) -> u64 {
    if owner != 0 && owner != old_host && online.contains(&owner) {
        owner
    } else {
        // owner 不可用（未移交/已掉线/不在线）：**不猜**（返回 0）。
        // 曾尝试“回退到在线集最小 SteamID”，真机证明会引发自选举→接管→自栅栏退位→归队失败的连锁；
        // 此处保持原保守语义：调用方等 Steam 移交 owner，超时则回主菜单。
        0
    }
}

#[cfg(feature = "steam")]
fn departing_host_successor(host: u64, members: &[u64], participants: &[u64], online: &[u64]) -> Option<u64> {
    // When only participants are in the lobby, Steam's automatic handoff
    // retains the normal behavior. Explicitly hand off when it could choose a non-player.
    if !members.iter().any(|id| !participants.contains(id)) {
        return None;
    }
    online.iter().copied().find(|id| {
        *id != 0 && *id != host && participants.contains(id) && members.contains(id)
    })
}

#[cfg(feature = "steam")]
use net_steam::session::MATCH_ROSTER_KEY;

/// Steam retains the waiting-room lock across owner changes. This key only
/// mirrors the switch for the next owner. It never grants access to a match.
#[cfg(feature = "steam")]
pub(crate) const WAITING_LOCK_KEY: &str = "cb_waiting_locked";

#[cfg(feature = "steam")]
#[derive(Default)]
pub(crate) struct WaitingLock {
    pub(crate) locked: bool,
    changed_here: bool,
}

#[cfg(feature = "steam")]
impl WaitingLock {
    pub(crate) fn inherit(&mut self, value: Option<&str>) {
        if !self.changed_here {
            match value {
                Some("1") => self.locked = true,
                Some("0") => self.locked = false,
                _ => {}
            }
        }
    }

    pub(crate) fn toggle(&mut self, set_joinable: impl FnOnce(bool) -> bool) -> Option<&'static str> {
        let requested = !self.locked;
        if !set_joinable(!requested) {
            return None;
        }
        self.locked = requested;
        self.changed_here = true;
        Some(if requested { "1" } else { "0" })
    }
}

#[cfg(feature = "steam")]
#[derive(Debug, PartialEq, Eq)]
struct LobbyMatchRoster {
    host: u64,
    players: Vec<u64>,
}

#[cfg(feature = "steam")]
impl LobbyMatchRoster {
    fn parse(value: &str) -> Option<Self> {
        let mut fields = value.split(',');
        let host = fields.next()?.parse().ok()?;
        let mut players = Vec::new();
        for field in fields {
            let player = field.parse().ok()?;
            if player == 0 || players.contains(&player) || players.len() >= usize::from(STEAM_MAX_PLAYERS) {
                return None;
            }
            players.push(player);
        }
        (players.len() >= 2 && players.contains(&host)).then_some(Self { host, players })
    }

    // Only the original host can supply the opening. A waiting room promoted
    // before this metadata arrived has no running match to migrate.
    fn can_wait_for_opening(&self, me: u64, source: Option<u64>) -> bool {
        source == Some(self.host) && self.host != me && self.players.first() == Some(&self.host)
            && self.players.contains(&me)
    }

    fn relay_target(&self, me: u64, owner: u64, members: &[u64]) -> Option<u64> {
        if me != owner || !members.contains(&me) || self.players.contains(&me) || members.contains(&self.host) {
            return None;
        }
        self.players.iter().copied().find(|id| members.contains(id))
    }
}

/// Apply the same rule to search, direct joins and LobbyEnter. The lobby
/// metadata can reject an attempt but cannot authorize a slot or a takeover.
#[cfg(feature = "steam")]
pub(crate) fn allows_room_entry(
    published: Option<&str>,
    lobby: u64,
    me: u64,
    ticket: Option<&crate::rejoin::RejoinSession>,
    now: u64,
    max_age: Option<u64>,
) -> bool {
    let Some(raw) = published else { return true };
    let Some(history) = ticket else { return false };
    me != 0
        && lobby != 0
        && history.my_steam_id == me
        && history.lobby_id == lobby
        && history.is_candidate(now, max_age, net_steam::session::MATCH_VALUE)
        && LobbyMatchRoster::parse(raw).is_some_and(|roster| {
            roster.players.contains(&me) && roster.players == history.participants
        })
}

/// L locks the waiting room. A Steam lock would also prevent the original
/// players from rejoining. Do not lift it if the owner cannot publish the roster.
/// The two Steam calls are not atomic, so clients still check on arrival.
#[cfg(feature = "steam")]
fn publish_return_access(
    host: u64,
    players: &[u64],
    publish: impl FnOnce(&str) -> bool,
    set_joinable: impl FnOnce(bool) -> bool,
) -> Result<(), &'static str> {
    let value = std::iter::once(host).chain(players.iter().copied())
        .map(|id| id.to_string()).collect::<Vec<_>>().join(",");
    if LobbyMatchRoster::parse(&value).is_none() || !publish(&value) {
        return Err("failed to publish match roster");
    }
    // A successor may have inherited a locked lobby without having pressed L.
    if !set_joinable(true) {
        return Err("failed to enable rejoin");
    }
    Ok(())
}

#[cfg(feature = "steam")]
pub(crate) fn publish_lobby_match_roster(t: &net_steam::SteamTransport, lobby: u64, players: &[u64]) {
    let mm = t.matchmaking();
    let id = net_steam::steamworks::LobbyId::from_raw(lobby);
    match publish_return_access(
        t.steam_id(), players,
        |value| mm.set_lobby_data(id, MATCH_ROSTER_KEY, value),
        |allow| mm.set_lobby_joinable(id, allow),
    ) {
        Ok(()) => eprintln!("[steam-lobby] roster published, rejoin enabled lobby={lobby}"),
        Err(reason) => eprintln!("[steam-lobby] {reason} lobby={lobby}"),
    }
}

#[cfg(any(feature = "steam", test))]
fn takeover_online_players(online: &[u64], old_host: u64, me: u64, lobby_members: &[u64]) -> Vec<u64> {
    // A roster without the new owner is not usable evidence of departure.
    let present = lobby_members.contains(&me).then_some(lobby_members);
    online.iter().copied().filter(|&id| {
        id != old_host && present.is_none_or(|members| members.contains(&id))
    }).collect()
}

#[cfg(feature = "steam")]
pub(crate) struct SteamMigrationOrigin {
    host: net::transport::Peer,
    baseline: Option<net::lockstep::RejoinedWorld>,
}

#[cfg(feature = "steam")]
pub(crate) fn takeover_slot(ids: &[u64], players: usize, me: u64, slot: u8) -> Option<u8> {
    if ids.len() != players || ids.get(usize::from(slot)) != Some(&me)
        || ids.iter().enumerate().any(|(i, id)| *id == 0 || ids[..i].contains(id))
    {
        return None;
    }
    Some(slot)
}

#[cfg(feature = "steam")]
impl SteamMigrationOrigin {
    fn capture<T: net::Transport>(cli: &mut net::lockstep::ClientLockstep<T>, world_slot: u8) -> Self {
        Self { host: cli.host_peer(), baseline: cli.take_takeover_world_for_slot(world_slot) }
    }

    fn take_baseline<T: net::Transport>(
        &mut self,
        cli: &mut net::ClientLockstep<T>,
        current: &MatchState,
        world_slot: u8,
    ) -> Option<net::lockstep::RejoinedWorld> {
        // Retarget clears the abandoned candidate's cache, but is a no-op
        // for the original owner. Consume any late packet from that owner
        // here, before takeover() can prefer it over the validated fallback.
        cli.retarget_host(self.host);
        let late = cli.take_takeover_world_for_slot(world_slot);
        if current.phase == MatchPhase::Finished {
            return None;
        }
        let valid = |b: &net::lockstep::RejoinedWorld| {
            !rolls_back_settlement(current, cli.expect_seq(), &b.world, &b.meta, b.seq)
        };
        let captured = self.baseline.take().filter(valid);
        match (captured, late.filter(valid)) {
            (Some(a), Some(b)) if a.seq > b.seq
                || rolls_back_settlement(&a.meta, a.seq, &b.world, &b.meta, b.seq) => Some(a),
            // Learning can change (e.g. a purchase) without advancing next_seq.
            (_, Some(b)) => Some(b),
            (a, None) => a,
        }
    }

    fn capture_finished<T: net::Transport>(
        cli: &mut net::lockstep::ClientLockstep<T>,
        owner: u64,
        me: u64,
        assigned_id: Option<u64>,
    ) -> Option<Self> {
        let host = cli.host_peer();
        let net::transport::Peer::Steam { id: previous, .. } = host else { return None };
        if me == 0 || owner != me || previous == me || assigned_id != Some(me) {
            return None;
        }
        // The local World already includes settlement. A periodic snapshot
        // from the departed host must not replace it, even at the same seq.
        let _ = cli.take_takeover_world();
        Some(Self { host, baseline: None })
    }

    fn select_owner<T: net::Transport>(
        &self,
        owner: u64,
        me: u64,
        online: &[u64],
        cli: &mut net::lockstep::ClientLockstep<T>,
    ) -> Option<u64> {
        let original = match self.host {
            net::transport::Peer::Steam { id, .. } => id,
            _ => return None,
        };
        let successor = elect_new_host(owner, original, online);
        if successor == 0 {
            return None;
        }
        if successor != me {
            cli.retarget_host(net::transport::Peer::Steam { id: successor, conn: None });
        }
        Some(successor)
    }
}

/// Feed trusted SDK ownership into the transport-independent Host state machine.
/// An assigned game participant is necessary, but only the current owner is authorized.
#[cfg(feature = "steam")]
pub(crate) fn refresh_takeover_authority(
    host: &mut net::lockstep::HostLockstep<net_steam::SteamTransport>,
    lobby: Option<u64>,
) {
    let me = host.transport_ref().steam_id();
    let owner = lobby.map(|lid| net_steam::session::lobby_owner(host.transport_ref(), lid)).unwrap_or(0);
    let successor = elect_new_host(owner, me, &host.participant_ids(me));
    host.set_takeover_authority((successor != 0).then_some(net::transport::Peer::Steam { id: successor, conn: None }));
}

/// R4②：host 是否应自栅栏退位。
/// host 正常情况下就是 Steam 的 lobby owner；一旦 `owner` 变成别人（且是本局参与成员），
/// 说明本端已被取代（可能因 P2P 隔离而没收到 `Takeover`）→ 应退位，避免“僵尸 host”。
/// `participants` 为空（原 host 尚未登记参与集）时不作为阻塞条件。纯函数，便于单测。
#[cfg_attr(not(feature = "steam"), allow(dead_code))]
pub(crate) fn should_self_fence(owner: u64, me: u64, participants: &[u64]) -> bool {
    owner != 0 && owner != me && (participants.is_empty() || participants.contains(&owner))
}

impl Game {
    /// Steam（client）主机迁移状态机：每帧在「收不到权威帧、疑似 host 掉线」后调用。
    /// 分两阶段：
    ///  A) 探测 host 是否还在：发 `ReconnectReq` 等 Snapshot 应答；收到则（host 还在）恢复对局；超时则判定 host 掉线。
    ///  B) 判定 host 掉线后：持续以 Steam 大厅所有者和本局在线参与集校验接管目标。
    ///     - 本端是新 host → `steam_do_takeover`（ClientLockstep 转 HostLockstep，广播 Takeover+Snapshot 接管）。
    ///     - 本端不是 → 向新 host 请求定向快照及匹配的 Resync。
    #[cfg(feature = "steam")]
    pub(crate) fn poll_steam_migration(
        &mut self,
        mut cli: net::lockstep::ClientLockstep<net_steam::SteamTransport>,
        rcv: &mut [u8],
        now: f64,
    ) -> GameResult<Option<net::lockstep::ClientLockstep<net_steam::SteamTransport>>> {
        self.steam_migrate_ticks = self.steam_migrate_ticks.saturating_add(1);
        // —— 阶段 A：探测 host 是否还在（尚未决定新 host）。
        if self.steam_new_host_id == 0 {
            // S4：节流重发 `ReconnectReq`（每 ~0.25s），避免每帧刷可靠通道（host 侧另有回包限速）。
            if self.steam_migrate_ticks % RECONNECT_REQ_EVERY == 0 {
                let _ = cli.send_reconnect_req(self.steam_my_id);
            }
            let old_host = cli.host_peer();
            // 探测恢复：**只有收到旧 host 的定向 Snapshot 才算恢复**（重建 world+meta）。
            //
            // 为何不把「任意包」当恢复信号（修复 2026-10-08 真机死循环）：若本端落后超过帧缓冲
            // （frame_buf_capacity=60≈1s），仅靠锁步补帧**无法补齐**，必须靠整快照重建；
            // 若此时收到一帧/StateHash 就提前 resume，会继续卡在缺口 → 又 stale → 死循环，
            // 表现为“显示重连、操作无反应，但输入仍上行到 host（host 用 held 输入让角色继续动）”。
            // 本端在阶段 A 每 ~0.25s 重发 ReconnectReq，host 会回 Snapshot（限速≤0.5s）；
            // 且 host 还有周期快照广播——取定向 Snapshot，取到即恢复。
            if self.finish_migration_with_snapshot(&mut cli, rcv, old_host, now, false) {
                return Ok(Some(cli));
            }
            if self.steam_migrate_ticks >= MIGRATE_PROBE_TICKS {
                // 判定 host 掉线 → 选举新 host。
                // R3'：等待 Steam 仲裁出本局在线参与者中的新 owner。
                // 候选集用 `steam_online`（已排除历次掉线的 host），避免把已掉线的旧 host 再选出。
                let old_host_id = match old_host {
                    net::transport::Peer::Steam { id, .. } => id,
                    _ => 0,
                };
                let owner = self
                    .steam_lobby_id
                    .map(|lid| net_steam::session::lobby_owner(cli.transport_ref(), lid))
                    .unwrap_or(0);
                let new_host_id = elect_new_host(owner, old_host_id, &self.steam_online);
                if new_host_id != 0 {
                    self.steam_migration_origin = Some(SteamMigrationOrigin::capture(&mut cli, self.steam_my_index));
                    self.steam_new_host_id = new_host_id;
                    // F3'：**采纳 Steam owner 的那一刻，就把上行通道指向新宿主 X**（早 retarget）。
                    // 为什么：
                    //  ① “谁是房主”只认 Steam（全员同一时刻读到同一答案）；`Takeover`/`Snapshot` 从此只当
                    //     “接管基线 + 状态交接”，不再兼作“谁是房主”的来源；
                    //  ② 迁程中的端不再对 X 静默 → X 的 `idle_ticks` 攒不起来（不会被误 AUTO-DROP）；
                    //  ③ 本端随后的 `ReconnectReq` 会打到 X，X 用现成的 `unmark_dropped` + 定向
                    //     `Snapshot{your_index}` + `PauseState` 应答即可完成回归——**不依赖广播 Takeover 是否被收到**。
                    // 时机约束：必须在**阶段 A 对旧宿主探测超时之后**才换（否则会跳过“旧宿主只是暂时静默”的误判保护）。
                    // 例外：**选举结果就是本端**（我要接管）时**不早 retarget** —— 否则 `host` 会指向自己，
                    // 而 `steam_do_takeover` 要用 `cli.host_peer()` 拿来“旧宿主是谁”（去通知它退位），
                    // 就会变成“给自己发 supersede 通知” → Steam 自会话疯狂断言/会话失败（真机 2026-10-17 坐实）。
                    if new_host_id != self.steam_my_id {
                        cli.retarget_host(net::transport::Peer::Steam { id: new_host_id, conn: None });
                        self.steam_last_sent_cfg.clear();
                    }
                    // S6：进入阶段 B 重新计时，使 MIGRATE_BAIL_TICKS 的“接管窗口”名副其实。
                    self.steam_migrate_ticks = 0;
                    eprintln!(
                        "[steam-client] host gone (probe timeout), elected new host={new_host_id} (lobby_owner={owner}, I {}), online={:?}; retargeted early",
                        if new_host_id == self.steam_my_id { "am new host" } else { "am client" },
                        self.steam_online
                    );
                } else if self.steam_migrate_ticks >= MIGRATE_NO_OWNER_BAIL_TICKS {
                    // owner 未移交/未知（无法确定合法新 host）→ 不再猜测（不做最小 ID 回退），回菜单。
                    eprintln!(
                        "[steam-client] cannot determine a valid new host (lobby_owner={owner}) after {MIGRATE_NO_OWNER_BAIL_TICKS} ticks; returning to menu"
                    );
                    // 无法确定新 host：保留会话（可重试归队）。
                    self.reset_to_main_menu(true);
                    self.menu_hint = i18n::t("无法确定新主机，已返回主菜单").to_string();
                    self.accumulator = 0.0;
                    return Ok(None);
                }
            }
            return Ok(Some(cli));
        }
        // —— 阶段 B：已决定新 host。本端接管，或向新 host 请求恢复基线。
        // S3：阶段 B 超时保护——新 host 迟迟未提供可用快照时放弃迁移，
        // 退回主菜单，避免永久冻结在「已冻结世界」状态。阈值远大于探测超时，给足重连窗口。
        const MIGRATE_BAIL_TICKS: u64 = 600;
        if self.steam_migrate_ticks >= MIGRATE_BAIL_TICKS {
            eprintln!(
                "[steam-client] migration Phase-B STALL: 收不到新 host 的有效恢复基线（{MIGRATE_BAIL_TICKS} 帧），放弃并退回主菜单"
            );
            // 迁移迟迟收不到 Takeover：保留会话（可重试归队）。
            self.reset_to_main_menu(true);
            // S3：失败不再静默——回菜单后在主菜单底部提示原因。
            self.menu_hint = i18n::t("连接未能恢复，已返回主菜单").to_string();
            self.accumulator = 0.0;
            return Ok(None); // 不归还 cli（reset_to_main_menu 已清 steam_cli_ls），避免呆cli被重新存回。
        }
        // Re-read ownership before polling the selected peer or promoting ourselves.
        let owner = self.steam_lobby_id
            .map(|lid| net_steam::session::lobby_owner(cli.transport_ref(), lid)).unwrap_or(0);
        let Some(origin) = self.steam_migration_origin.as_ref() else {
            return Ok(Some(cli));
        };
        let Some(successor) = origin.select_owner(owner, self.steam_my_id, &self.steam_online, &mut cli) else {
            return Ok(Some(cli));
        };
        let changed = successor != self.steam_new_host_id;
        if changed {
            eprintln!("[steam-client] migration owner changed while waiting: {} -> {successor}", self.steam_new_host_id);
            self.steam_new_host_id = successor;
            self.steam_last_sent_cfg.clear();
        }
        if successor == self.steam_my_id {
            let Some(origin) = self.steam_migration_origin.take() else {
                return Ok(Some(cli));
            };
            self.steam_do_takeover(cli, origin)?;
            Ok(None)
        } else {
            // F3'：主动向 Steam 认可的继任房主请求定向快照。
            let want = cli.host_peer(); // 阶段 A→B 交界已早 retarget 到 X
            if changed || self.steam_migrate_ticks % RECONNECT_REQ_EVERY == 0 {
                let _ = cli.send_reconnect_req(self.steam_my_id);
            }
            // Steam Lobby ownership authorizes X. A Takeover notice alone
            // cannot install a World or change the client's frame baseline.
            self.finish_migration_with_snapshot(&mut cli, rcv, want, now, true);
            Ok(Some(cli))
        }
    }

    /// 用**指定来源**（`want`）的定向 `Snapshot` 完成迁移收尾：重建 world/meta + 纠正本端 index + 两本账复位。
    /// 只采纳 `ReconnectReq` 的定向应答（`your_index != 0xFF`）——周期广播快照不带 index，用它“恢复”会导致
    /// 本端 index 不被纠正（输入发到错槽位）→ “看得到别人动、自己无法操作”（已坐实）。
    /// 返回 `true` = 已恢复（调用方应直接归还 `cli`）。
    #[cfg(feature = "steam")]
    fn finish_migration_with_snapshot(
        &mut self,
        cli: &mut net::lockstep::ClientLockstep<net_steam::SteamTransport>,
        rcv: &mut [u8],
        want: net::transport::Peer,
        now: f64,
        migrated: bool,
    ) -> bool {
        if cli.host_peer() != want {
            return false;
        }
        let previous_seq = cli.expect_seq();
        let cutoff = matches!(self.net_cfg, NetCfgSync::ClientWait | NetCfgSync::ClientVerify(_));
        let Ok(Some(mut rejoin)) = cli.recv_rejoined_world_if(rcv, |world, meta, seq| {
            if migrated {
                return !rolls_back_settlement(&self.meta, previous_seq, world, meta, seq);
            }
            (cutoff && seq == previous_seq && meta.phase == MatchPhase::Learning
                && self.meta.round == meta.round + u32::from(!meta.is_first_config()))
                || accepts_same_host_recovery(&self.meta, previous_seq, world, meta, seq)
        }) else {
            return false;
        };
        let slot = u32::from(rejoin.index);
        let snapshot_shop = if self.net_diag && rejoin.meta.phase == MatchPhase::Learning {
            rejoin.meta.profiles.iter().find(|profile| profile.player_id == slot)
                .map(|profile| (profile.gold, profile.items.clone()))
        } else {
            None
        };
        if cutoff {
            preserve_local_shop_config(&self.meta, previous_seq, self.steam_my_index, true, &mut rejoin);
        } else {
            preserve_local_learning_config(&self.meta, previous_seq, self.steam_my_index, &mut rejoin);
        }
        let seq = rejoin.seq;
        if let Some((gold, items)) = snapshot_shop {
            if let Some(profile) = rejoin.meta.profiles.iter().find(|profile| profile.player_id == slot) {
                eprintln!("[shop-recovery] seq={seq} migrated={migrated} slot={slot} snapshot_gold={gold} snapshot_items={items:?} applied_gold={} applied_items={:?}", profile.gold, profile.items);
            }
        }
        self.install_rejoined_world(rejoin);
        // A successful send to the old session doesn't prove the host applied
        // that configuration before it produced the recovery snapshot.
        self.steam_last_sent_cfg.clear();
        if migrated {
            if let Some(online) = cli.take_online_participants() {
                self.steam_online = online;
            }
        }
        let tag = if migrated { "resume-new-host" } else { "resume" };
        eprintln!("[steam-client] host alive, resumed from snapshot seq={seq} ({tag})");
        self.log_migration_consistency(tag);
        self.steam_migrating = false;
        self.steam_migrate_ticks = 0;
        self.steam_new_host_id = 0;
        self.steam_migration_origin = None;
        // 迁移结束 ＝“刚收到 host 的东西”——**两本账一起复位**（计数 + 墙钟计时器）。
        self.steam_note_host_alive(now);
        true
    }

    /// A finished client can serve its committed result after Steam transfers ownership.
    #[cfg(feature = "steam")]
    pub(crate) fn steam_takeover_finished_if_owner(&mut self) -> GameResult {
        if self.meta.phase != MatchPhase::Finished
            || !crate::uses_steam_round_boundary(self.steam_active(), &self.world, &self.meta)
        {
            return Ok(());
        }
        let Some(lobby) = self.steam_lobby_id else { return Ok(()) };
        let Some(cli) = self.steam_cli_ls.as_mut() else { return Ok(()) };
        let owner = net_steam::session::lobby_owner(cli.transport_ref(), lobby);
        let assigned_id = self.steam_participants.get(usize::from(self.steam_my_index)).copied();
        if let Some(origin) = SteamMigrationOrigin::capture_finished(cli, owner, self.steam_my_id, assigned_id) {
            if let Some(cli) = self.steam_cli_ls.take() {
                self.steam_do_takeover(cli, origin)?;
            }
        }
        Ok(())
    }

    /// 迁移接管：本端被选为新 host。把原 client lockstep 转为 host lockstep，从缓存快照续打，
    /// 广播 `Takeover`+`Snapshot` 让其余端重定向并对齐。
    /// 用**原始** `steam_participants` 定位 world index（对局开始时确定、迁移不变）与掉线旧 host 的 index；
    /// 用 `steam_online`（排除掉线 host）作为选举/广播的新在线集，保证下一次迁移仍能正确选新 host。
    #[cfg(feature = "steam")]
    fn steam_do_takeover(
        &mut self,
        mut cli: net::lockstep::ClientLockstep<net_steam::SteamTransport>,
        mut origin: SteamMigrationOrigin,
    ) -> GameResult {
        let old_host_peer = cli.host_peer();
        let cutoff = matches!(self.net_cfg, NetCfgSync::ClientWait | NetCfgSync::ClientVerify(_));
        let seq = if let Some(mut baseline) = origin.take_baseline(&mut cli, &self.meta, self.steam_my_index) {
            let seq = baseline.seq;
            if cutoff && baseline.meta.phase == MatchPhase::Fighting && baseline.seq <= cli.expect_seq() {
                eprintln!("[cfg-sync] takeover has no recoverable shop snapshot");
                self.steam_cli_ls = Some(cli);
                self.reset_to_main_menu(true);
                return Ok(());
            }
            preserve_local_shop_config(&self.meta, cli.expect_seq(), self.steam_my_index, cutoff, &mut baseline);
            self.install_rejoined_world(baseline);
            seq
        } else if cutoff {
            eprintln!("[cfg-sync] takeover has no recoverable shop snapshot");
            self.steam_cli_ls = Some(cli);
            self.reset_to_main_menu(true);
            return Ok(());
        } else {
            self.clear_match_transient_input();
            cli.expect_seq()
        };
        let wb = game_core::world_ser::world_to_bytes(&self.world);
        let effective_snap = (game_core::world_ser::pack_snapshot(&wb, &self.meta), seq);
        // S2：接管前先记下旧 host 的 peer，接管后单发 `Takeover` 通知它已被取缔（防脑裂/孤儿 host 续产帧）。
        let original_host_id = match origin.host {
            net::transport::Peer::Steam { id, .. } => id,
            _ => 0,
        };
        let total = self.world.players.len();
        let Some(my_index) = takeover_slot(&self.steam_participants, total, self.steam_my_id, self.steam_my_index) else {
            eprintln!("[steam-host] takeover cancelled: incomplete or inconsistent slot mapping");
            self.steam_cli_ls = Some(cli);
            self.reset_to_main_menu(true);
            self.menu_hint = i18n::t("连接未能恢复，已返回主菜单").to_string();
            return Ok(());
        };
        // 第二次移交时，在线广播仍可能来自最初的房主。用大厅成员表排除已离开的玩家，保留其槽位供归队。
        let lobby_members = self.steam_lobby_id
            .map(|lobby| net_steam::session::lobby_member_ids(cli.transport_ref(), lobby))
            .unwrap_or_default();
        let new_online = takeover_online_players(&self.steam_online, original_host_id, self.steam_my_id, &lobby_members);
        self.steam_online = new_online.clone();
        // 其余参与端（按原始 world index）；不在新在线集里的玩家（历次掉线的 host）用默认输入占位。
        let mut other_indices = Vec::new();
        let mut peers = Vec::new();
        let mut dropped = Vec::new();
        let mut identities = Vec::new();
        for i in 0..total {
            let iu = i as u8;
            if iu != my_index {
                other_indices.push(iu);
                let gone = !new_online.contains(&self.steam_participants[i]); // 掉线占位
                peers.push(if gone {
                    None
                } else {
                    Some(net::transport::Peer::Steam { id: self.steam_participants[i], conn: None })
                });
                dropped.push(gone);
                identities.push(Some(self.steam_participants[i]));
            }
        }
        // 把选定的基线（已含 max 逻辑）交给 takeover；无缓存时它就是本端 world。
        let fallback = Some(effective_snap.clone());
        let mut host = net::lockstep::HostLockstep::takeover(
            cli,
            my_index,
            total,
            other_indices,
            peers,
            dropped,
            identities,
            fallback,
        );
        // 立即登记本端身份（新宿主 = 本端）：
        // ① 供 `HostLockstep::poll` 的自会话防御用（忽略“来自自己”的 Takeover）；
        // ② 供暂停额度列表 / 自暂停用。放在广播之前，保证第一帧就生效。
        host.set_local_identity(self.steam_my_id);
        host.set_config_round(self.steam_config_round());
        // 广播 Takeover（带更新后的在线参与集）+ Snapshot（接管基线）给其余在线端。
        // S7：即便没有缓存快照也必广播（基线取自本端 world），否则其余端收不到 Takeover → 零 host。
        let seq = host.next_seq();
        let (wb, _) = &effective_snap;
        // S1 诊断：广播的快照字节数（迁移基线）。若接近接收端缓冲上限（256KiB）需留意，避免被 transport 静默丢弃。
        eprintln!("[steam-host] TAKEOVER broadcast snapshot: {} bytes (seq={seq})", wb.len());
        host.broadcast_takeover(seq, new_online.clone());
        host.broadcast_snapshot(wb.clone(), seq, 0xFF);
        // 立即广播**在线子集**（排除已掉线的旧 host）→ 各端据此把旧 host 标为“已离开”；并置脏位供后续重播。
        host.mark_online_dirty();
        let online_ids = host.online_ids(self.steam_my_id);
        host.broadcast_participants(&online_ids);
        // S2：单发 Takeover 给旧 host，令其标记 superseded 并停止作为权威（防脑裂）。
        // 防御：`old_host_id` 可能为 0（未知）或**就是本端**（早 retarget 的副作用 / 选举结果为本端时的边界）——
        // 这两种情况一律**不发**：给自己发会建一条“自会话”，Steam 会刷断言且会话必失败（真机 2026-10-17）。
        let old_host_id = match old_host_peer {
            net::transport::Peer::Steam { id, .. } => id,
            _ => 0,
        };
        if old_host_id != 0 && old_host_id != self.steam_my_id {
            host.notify_old_host_takeover(old_host_peer, seq, new_online.clone());
            eprintln!("[steam-host] TAKEOVER notified old host ({old_host_id}) it is superseded");
        } else {
            eprintln!("[steam-host] TAKEOVER skip supersede notice (old_host={old_host_id}, me={})", self.steam_my_id);
        }
        self.steam_my_index = my_index;
        eprintln!("[steam-host] TAKEOVER: I am new host (player {my_index}/{total}), resume seq={seq}, online={new_online:?}");
        self.steam_host_ls = Some(host);
        self.steam_cli_ls = None;
        self.steam_migrating = false;
        self.steam_migrate_ticks = 0;
        self.steam_new_host_id = 0;
        if let (Some(lobby), Some(host)) = (self.steam_lobby_id, self.steam_host_ls.as_ref()) {
            publish_lobby_match_roster(host.transport_ref(), lobby, &host.participant_ids(self.steam_my_id));
        }
        self.persist_rejoin_session();
        if self.meta.phase == MatchPhase::Finished {
            // Results remain fixed. The new host only services recovery requests.
            self.steam_host_broadcasting_takeover = false;
            return Ok(());
        }
        // C2'：**换主机系统暂停**——接管即冻结，等各端重新联系上、由人确认后再恢复。
        // 必须在**发出第一帧之前**、且在 `Takeover`/`Snapshot` 之后（客户端只采纳“当前 host”的 PauseState；
        // 此时它们已处理过 Takeover → 已 retarget 到本端），暂停才能被两端同时认定。
        // 它不消耗任何人的暂停额度、恢复也不进冷却（`by == 0` 哨兵）。
        if let Some(host) = self.steam_host_ls.as_mut() {
            host.request_handover_pause();
        }
        eprintln!("[steam-host] TAKEOVER handover pause armed (by=0 system pause; wait for clients)");
        // 接管后持续广播 Takeover，直到首个在线 client 连上（产帧成功）才停，避免晚进入迁移的 client 错过。
        self.steam_host_broadcasting_takeover = true;
        Ok(())
    }

    /// M4：迁移后一致性自检——名单人数应等于世界人数；不一致则告警（便于定位“少一人”类问题）。
    #[cfg(feature = "steam")]
    fn log_migration_consistency(&self, tag: &str) {
        let n = self.world.players.len();
        let p = self.steam_participants.len();
        if p != n {
            eprintln!(
                "[steam] M4 不一致({tag}): participants({p}) != world.players({n}); participants={:?}",
                self.steam_participants
            );
        }
    }

    #[cfg(feature = "steam")]
    pub(crate) fn steam_waiting_room_error(&mut self, now: std::time::Duration) -> Option<&'static str> {
        let lid = self.steam_lobby_id?;
        let t = self.steam_cli_ls.as_ref().map(|c| c.transport_ref())
            .or_else(|| self.steam_host_ls.as_ref().map(|h| h.transport_ref()))?;
        let mm = t.matchmaking();
        let lobby = net_steam::steamworks::LobbyId::from_raw(lid);
        let raw = mm.lobby_data(lobby, MATCH_ROSTER_KEY)?;
        let guest = "对局已开始，仅限原玩家归队";
        let Some(roster) = LobbyMatchRoster::parse(&raw) else { return Some(guest) };
        let me = t.steam_id();
        let source = self.steam_cli_ls.as_ref().and_then(|cli| match cli.host_peer() {
            net::Peer::Steam { id, .. } => Some(id),
            _ => None,
        });
        if roster.can_wait_for_opening(me, source) {
            self.steam_room_clock.note_match(now);
            return None;
        }
        if roster.players.contains(&me) {
            return Some("开局时房主已更换，未能同步对局");
        }
        // Throttle ownership checks, including transient SDK failures.
        if self.steam_servers_online() && self.steam_room_clock.handoff_due(now) {
            let owner = mm.lobby_owner(lobby).raw();
            if owner == me {
                let members = net_steam::session::lobby_member_ids(t, lid);
                if let Some(target) = roster.relay_target(me, owner, &members) {
                    let ok = t.set_lobby_owner(lid, target);
                    eprintln!("[steam-lobby] nonparticipant owner transfer: lobby={lid} target={target} ok={ok}");
                }
            }
        }
        Some(guest)
    }

    #[cfg(feature = "steam")]
    pub(crate) fn steam_handoff_before_leaving_match(&self) {
        if self.steam_in_lobby {
            return;
        }
        let (Some(lobby), Some(host)) = (self.steam_lobby_id, self.steam_host_ls.as_ref()) else {
            return;
        };
        let transport = host.transport_ref();
        let me = transport.steam_id();
        if me == 0 || net_steam::session::lobby_owner(transport, lobby) != me {
            return;
        }
        let members = net_steam::session::lobby_member_ids(transport, lobby);
        if let Some(next) = departing_host_successor(me, &members, &host.participant_ids(me), &host.online_ids(me)) {
            let ok = transport.set_lobby_owner(lobby, next);
            eprintln!("[steam-host] departing lobby owner transfer: lobby={lobby} target={next} ok={ok}");
        }
    }

    #[cfg(feature = "steam")]
    pub(crate) fn install_rejoined_world(&mut self, rejoin: net::lockstep::RejoinedWorld) {
        self.world = rejoin.world;
        self.meta = rejoin.meta;
        self.steam_my_index = rejoin.index;
        self.pre_game_config = self.meta.is_first_config();
        self.net_cfg = NetCfgSync::Idle;
        self.steam_cfg_wait_since = 0.0;
        self.clear_match_transient_input();
    }

    /// 读取当前房间名与备注，host 从 matchmaking 读，无房间或非 host 时返回默认，返回二元组。
    #[cfg(feature = "steam")]
    pub(crate) fn steam_current_room_info(&self) -> (String, String) {
        // host 建房后由 lockstep 持有 transport（steam_host_ls）；客户端用进房前的 cli transport（steam_cli_ls）。
        // 两者取其一即可读取房间数据；都缺失（尚未进房）才回退默认。
        let t = match self.steam_host_ls.as_ref() {
            Some(ls) => ls.transport_ref(),
            None => match self.steam_cli_ls.as_ref() {
                Some(ls) => ls.transport_ref(),
                None => return (i18n::t("未命名房间").to_string(), String::new()),
            },
        };
        let Some(lid) = self.steam_lobby_id else {
            return (i18n::t("未命名房间").to_string(), String::new());
        };
        let mm = t.matchmaking();
        let lobby = net_steam::steamworks::LobbyId::from_raw(lid);
        let name = mm
            .lobby_data(lobby, net_steam::session::ROOM_NAME_KEY)
            .unwrap_or_else(|| i18n::t("未命名房间").to_string());
        let note = mm.lobby_data(lobby, net_steam::session::ROOM_NOTE_KEY).unwrap_or_default();
        (name, note)
    }

    /// 客户端：从大厅元数据回读房名/备注/人数上限到 `room_meta`，供只读设置编辑器显示房主设置。
    ///
    /// 房主自持权威 `room_meta`（`publish_room_cfg` 写入），此处**不覆盖房主**；
    /// 不在房间 / 没有 client 传输时不动。`MatchConfig` 部分由 `room_cfg` 串单独同步，不在此处。
    #[cfg(feature = "steam")]
    pub(crate) fn steam_sync_room_meta(&mut self) {
        if self.steam_host_ls.is_some() {
            return;
        }
        if let (Some(cli), Some(lid)) = (&self.steam_cli_ls, self.steam_lobby_id) {
            room_edit::read_room_meta(&mut self.room_meta, cli.transport_ref(), lid);
        }
    }

    /// 当前可用的 Steam 传输：进房后归 lockstep 持有（`into_transport`），进房前在 `steam_sess` 里。
    /// 好友邀请 / Rich Presence 只需 `&SteamTransport`（它持有唯一的 `steamworks::Client`）。
    #[cfg(feature = "steam")]
    pub(crate) fn steam_transport(&self) -> Option<&net_steam::SteamTransport> {
        if let Some(ls) = self.steam_host_ls.as_ref() {
            return Some(ls.transport_ref());
        }
        if let Some(ls) = self.steam_cli_ls.as_ref() {
            return Some(ls.transport_ref());
        }
        self.steam_sess.as_ref().map(|s| &s.transport)
    }

    /// 在覆盖层打开本作创意工坊页（订阅音频包）。
    #[cfg(feature = "steam")]
    pub(crate) fn steam_open_workshop(&self) {
        let url = crate::appid::workshop_url();
        match self.steam_transport() {
            Some(t) => t.open_url(&url),
            None => eprintln!("[workshop] Steam 未初始化，无法打开创意工坊"),
        }
    }

    /// 已订阅/已就绪物品数（`None` = Steam 不可用）。
    #[cfg(feature = "steam")]
    pub(crate) fn steam_subscribed_counts(&self) -> Option<(usize, usize)> {
        self.steam_transport().map(|t| t.subscribed_item_counts())
    }

    /// 写 Rich Presence（内容变化立即写；不变则按 `STEAM_PRESENCE_INTERVAL_SECS` 节流，Steam 对频繁 set 有限速）。
    #[cfg(feature = "steam")]
    pub(crate) fn steam_set_presence(&mut self, now: f64, status: &str, connect: Option<&str>) {
        let key = format!("{status}|{}", connect.unwrap_or(""));
        let changed = key != self.steam_presence_text;
        if !changed && now - self.steam_presence_last < STEAM_PRESENCE_INTERVAL_SECS {
            return;
        }
        let Some(t) = self.steam_transport() else { return };
        net_steam::session::set_presence(t, status, connect);
        self.steam_presence_text = key;
        self.steam_presence_last = now;
        if changed {
            eprintln!("[steam-presence] status='{status}' connect={connect:?}");
        }
    }

    /// 清空 Rich Presence（回主菜单/退出房间：好友不再看到「加入游戏」）。
    #[cfg(feature = "steam")]
    pub(crate) fn steam_clear_presence(&mut self) {
        if self.steam_transport().is_none() {
            return;
        }
        if self.steam_presence_text.is_empty() {
            return;
        }
        if let Some(t) = self.steam_transport() {
            net_steam::session::clear_presence(t);
        }
        self.steam_presence_text = String::new();
        self.steam_presence_last = -999.0;
        eprintln!("[steam-presence] cleared");
    }

    /// 按当前所处阶段刷新 Rich Presence（每帧调用，内部节流）：主菜单/无房间 → 清空；
    /// 房间 → 房名 + 人数 + 等待中；配置阶段 → 配置中；对局中 → 对局中（第 N 局）。
    /// 处于房间里时带 `connect` 串 → 好友在 Steam 好友列表里看到「加入游戏」，点了能直接进同一房间。
    #[cfg(feature = "steam")]
    pub(crate) fn steam_refresh_presence(&mut self, now: f64) {
        // 没有 Steam 传输（未初始化 / 非 Steam 模式）→ 无事可做。
        if self.steam_transport().is_none() {
            return;
        }
        let in_room = self.steam_lobby_id.is_some();
        if !in_room {
            self.steam_clear_presence();
            return;
        }
        let connect = net_steam::lobby::format_connect_string(self.steam_lobby_id.unwrap_or(0));
        let status = if self.steam_in_lobby {
            let (name, _) = self.steam_current_room_info();
            let n = self.steam_roster.len();
            let limit = room_edit::room_capacity(self.room_meta.player_limit, n);
            i18n::tf(
                "房间「{name}」{n}/{limit} 等待中",
                &[("name", name), ("n", n.to_string()), ("limit", limit.to_string())],
            )
        } else if self.pre_game_config {
            i18n::t("正在配置技能").to_string()
        } else {
            i18n::tf("对局中（第 {round} 局）", &[("round", self.meta.round.to_string())])
        };
        self.steam_set_presence(now, &status, self.steam_in_lobby.then_some(connect.as_str()));
    }

    /// 某位成员的 ping（毫秒）；没测到返回 `None`（界面显示“--”，不要显示 0 误导）。
    #[cfg(feature = "steam")]
    pub(crate) fn steam_ping_of(&self, id: u64) -> Option<i32> {
        self.steam_pings.iter().find(|(k, _)| *k == id).map(|(_, ms)| *ms)
    }

    /// 节流刷新网络信息：各成员 ping + 补拉缺失头像（每 30 帧一次）。
    /// 头像只补没缓存过的（Steam 首次进房常拉不到，下一轮自动重试）。
    #[cfg(feature = "steam")]
    pub(crate) fn steam_refresh_network_info(&mut self, ctx: &Context) {
        // 注：`steam_net_ticks` 已由 `update` **每帧全局递增一次**（单一计数源）。
        // 千万不要在这里再递增一次：那样 check 时计数恒为偶数 → `% 30 != 1` → 本函数永不执行
        // （真机回归：对局中头像/ping 不再刷新）。
        if self.steam_net_ticks % 30 != 1 {
            return;
        }
        // 顺手把同房/同局玩家标记为「近期一起玩过」（填充 Steam 自带的 Recently Played With 列表）。
        self.steam_mark_played_with();
        // R0 诊断（`--netdiag`）：大厅/连接状态日志（默认关）。
        self.steam_log_net_diag();
        // 先把要查的 SteamID 抄出来（避免 `steam_transport()` 的借用挡住后面的 &mut self）。
        // 含房间成员 +（邀请面板展开时）好友列表里的人，好让两边都能显示头像。
        let member_ids: Vec<u64> = self.steam_roster.iter().map(|(_, _, id)| *id).collect();
        let mut ids = member_ids.clone();
        if self.steam_friend_list {
            for f in self.steam_friends.iter() {
                if !ids.contains(&f.id) {
                    ids.push(f.id);
                }
            }
        }
        let Some(t) = self.steam_transport() else { return };
        let my_id = t.steam_id();
        // 触发头像/昵称下载：steamworks 不会自动拉**非好友**的 lobby 成员头像，
        // 不显式 request 的话 medium_avatar() 可能一直返回 None，导致房友（随机匹配来的）头像永远空白。
        // 好友已在 list_friends 里 request 过，这里再 request 是幂等 no-op；非阻塞（false）避免卡帧。
        for id in ids.iter().copied() {
            t.friends()
                .request_user_information(net_steam::steamworks::SteamId::from_raw(id), false);
        }
        // ping：只查房间成员里的别人（自己到自己是 0，没意义；好友没建会话也测不出来）。
        let mut pings = Vec::new();
        for id in member_ids.iter().copied().filter(|id| *id != my_id) {
            if let Some(ms) = net_steam::session::ping_to(t, id) {
                pings.push((id, ms));
            }
        }
        // 头像：只补缺失的。先把字节取出来（此时仍在借用 t），等 t 用完了再写回 self。
        let mut fetched: Vec<(u64, Vec<u8>, u32)> = Vec::new();
        for id in ids {
            if self.steam_avatars.iter().any(|(k, _)| *k == id) {
                continue;
            }
            // Medium(64) 而非 Small(32)：裁成内切圆后要缩放到角色身上显示，
            // 64px 源图的圆边明显比 32px 平滑（羽化后不糊）。
            if let Some((rgba, side)) = net_steam::session::avatar_rgba(t, id, net_steam::session::AvatarSize::Medium) {
                fetched.push((id, rgba, side));
            }
        }
        // t 到此不再使用 → 可以改 self 了。
        if self.net_diag {
            eprintln!(
                "[netdiag] avatar fetch: roster={:?} fetched_new={} cached={}",
                self.steam_roster.iter().map(|(s, _, id)| (*s, *id)).collect::<Vec<_>>(),
                fetched.len(),
                self.steam_avatars.len()
            );
        }
        self.steam_pings = pings;
        for (id, mut rgba, side) in fetched {
            // 裁成内切圆：角色/化身上的头像是叠在圆形角色体里的，方形图会在四角露方角。
            net_steam::session::circular_crop_rgba(&mut rgba, side);
            let img = graphics::Image::from_pixels(
                &ctx.gfx,
                &rgba,
                graphics::ImageFormat::Rgba8UnormSrgb,
                side,
                side,
            );
            self.steam_avatars.push((id, img));
        }
    }

    /// 画某位成员的头像（有缓存才画）；返回是否画了，调用方据此调整文字缩进。
    #[cfg(feature = "steam")]
    pub(crate) fn steam_draw_avatar(&self, canvas: &mut Canvas, id: u64, x: f32, y: f32, size: f32) -> bool {
        let Some((_, img)) = self.steam_avatars.iter().find(|(k, _)| *k == id) else {
            return false;
        };
        let s = size / 64.0; // 缓存的是 64x64 头像（已裁成内切圆）
        canvas.draw(img, graphics::DrawParam::new().dest(Point2 { x, y }).scale([s, s]));
        true
    }

    /// 排行榜句柄：每会话只查找一次（Steam 的查找是异步回调，结果写回 `steam_lb_slot`）。
    /// 建房后待在房间时就会查好，整场结束要用时直接取。
    #[cfg(feature = "steam")]
    pub(crate) fn steam_ensure_leaderboard(&mut self) {
        if !crate::appid::stats_enabled() {
            return; // demo：不提供排行榜（也不发无谓的异步请求）
        }
        if self.steam_lb_requested {
            return;
        }
        let Some(t) = self.steam_transport() else { return };
        net_steam::session::request_leaderboard(t, net_steam::stats::LEADERBOARD, &self.steam_lb_slot);
        self.steam_lb_requested = true;
    }

    #[cfg(feature = "steam")]
    fn steam_match_id(&self) -> Option<crate::match_identity::MatchId> {
        self.steam_lobby_id.map(|lobby| crate::match_identity::MatchId { app: crate::appid::APP_ID, lobby })
    }

    #[cfg(feature = "steam")]
    pub(crate) fn replay_chat_recording_enabled(&self) -> bool {
        crate::replay::chat_capture_enabled() || self.local_settings.record_replay_chat
    }

    #[cfg(feature = "steam")]
    pub(crate) fn begin_steam_replay(&mut self, host: &net::lockstep::HostLockstep<net_steam::SteamTransport>) {
        if !(crate::replay::capture_enabled() || self.local_settings.record_replay)
            || !crate::uses_steam_ffa_boundary(true, &self.world, &self.meta)
        {
            return;
        }
        let Some(id) = self.steam_match_id() else { return; };
        let path = std::path::Path::new("logs/replays");
        match crate::replay::Recorder::start(path, id, crate::STEAM_SEED, host.next_seq(), &self.world, &self.meta) {
            Ok((recorder, path)) => {
                crate::logging::log(&format!("[replay] match_id={id} path={}", path.display()));
                self.steam_replay_chat = crate::replay::ChatCapture::start(
                    self.replay_chat_recording_enabled(), self.steam_replay_chat_advertised,
                ).map(|chat| (path, chat));
                self.steam_replay = Some(recorder);
            }
            Err(error) => crate::logging::log(&format!("[replay] match_id={id} could not record: {error}")),
        }
    }

    #[cfg(feature = "steam")]
    pub(crate) fn end_partial_steam_replay(&mut self, reason: &str) {
        self.steam_replay_chat = None;
        if let Some(mut recorder) = self.steam_replay.take() {
            let result = recorder.flush();
            crate::logging::log(&format!("[replay] partial: {reason}; flush={result:?}"));
        }
    }

    #[cfg(feature = "steam")]
    pub(crate) fn record_steam_replay_shop(&mut self, seq: u64, entries: &net::proto::FrameData) {
        if let Some(recorder) = self.steam_replay.as_mut() {
            if let Err(error) = recorder.shop(seq, entries.clone(), &self.world, &self.meta) {
                self.end_partial_steam_replay(&error.to_string());
                return;
            }
            self.trace_steam_replay_checkpoint("shop", seq, true);
        }
    }

    #[cfg(feature = "steam")]
    pub(crate) fn record_steam_replay_frame(&mut self, seq: u64, entries: net::proto::FrameData, terminal: bool) {
        if let Some(recorder) = self.steam_replay.as_mut() {
            match recorder.frame(seq, entries, &self.world, &self.meta, terminal) {
                Ok(finished) => {
                    self.trace_steam_replay_checkpoint("frame", seq, terminal);
                    if finished {
                        self.steam_replay = None;
                        crate::logging::log(&format!("[replay] complete at seq={seq}"));
                        if let Some((path, chat)) = self.steam_replay_chat.take() {
                            match chat.finish(&path) {
                                Ok((messages, omitted)) => eprintln!("[replay-chat] finished messages={messages} omitted={omitted}"),
                                Err(error) => eprintln!("[replay-chat] could not write chat file: {error}"),
                            }
                        }
                    }
                }
                Err(error) => self.end_partial_steam_replay(&error.to_string()),
            }
        }
    }

    #[cfg(feature = "steam")]
    pub(crate) fn trace_steam_replay_checkpoint(&self, kind: &str, seq: u64, force: bool) {
        if !(crate::replay::capture_enabled() || self.local_settings.record_replay)
            || !crate::replay::checkpoint_due(seq, force)
            || !crate::uses_steam_ffa_boundary(true, &self.world, &self.meta)
        {
            return;
        }
        if let Some(id) = self.steam_match_id() {
            let meta = if force {
                format!(" meta={:016x}", crate::replay::meta_hash(&self.meta))
            } else {
                String::new()
            };
            crate::logging::log(&format!("[replay-check] match_id={id} slot={} kind={kind} seq={seq} round={} world={:016x}{meta}",
                self.steam_my_index, self.meta.round, game_core::world_ser::state_hash(&self.world)));
        }
    }

    /// 整场结束（进入 Finished）时把战绩上报 Steam。每个账号、每场比赛在本机只发起一次尝试。
    /// 统计/成就/排行榜都要在 Steamworks 后台先定义 key，没配置时只会打日志、不影响游戏。
    #[cfg(feature = "steam")]
    pub(crate) fn steam_record_match_result(&mut self, now: f64) {
        if !crate::appid::stats_enabled() {
            // 暂停累计战绩时，也保持结算画面的 Steam 统计区域为空。
            return;
        }
        if !self.steam_stats_attempt.due(now) {
            return;
        }
        if self.steam_transport().is_none() {
            return;
        }
        let Some(id) = self.steam_match_id() else {
            self.steam_stats_attempt = crate::match_identity::StatsAttempt::Done;
            crate::logging::log("[steam-stats] skipping upload: missing match identity");
            return;
        };
        let root = crate::local_settings::default_path().with_file_name("steam-match-attempts");
        let attempt = crate::match_identity::reserve_stats_attempt(&root, id, self.steam_my_id);
        self.steam_stats_attempt.reserved(now, &attempt);
        if let (crate::match_identity::StatsAttempt::RetryAt(_), Err(error)) = (&self.steam_stats_attempt, &attempt) {
            crate::logging::log(&format!("[steam-stats] match_id={id} reservation failed: {error}; retry in 5s"));
            return;
        }
        let Some(t) = self.steam_transport() else { return };
        let lb = self.steam_lb_slot.lock().unwrap().clone();
        match attempt {
            Ok(true) => crate::logging::log(&format!("[steam-stats] match_id={id} reserved upload attempt")),
            previous => {
                match previous {
                    Ok(_) => crate::logging::log(&format!("[steam-stats] match_id={id} already attempted on this device")),
                    Err(error) => crate::logging::log(&format!("[steam-stats] match_id={id} could not reserve upload: {error}")),
                }
                let snapshot = net_steam::session::stats_snapshot(t);
                if let Some(lb) = lb.as_ref() {
                    net_steam::session::request_leaderboard_top(t, lb, 5, &self.steam_lb_rows);
                }
                self.steam_stats_snapshot = Some(snapshot);
                return;
            }
        }
        // 本场战绩摘要：从我方档案取（击杀/最佳名次/存活局数），人数与局数从 world/meta 取。
        let me = self.self_index();
        let (kills, best_placement, rounds_survived) = self
            .meta
            .profiles
            .iter()
            .find(|p| p.player_id == me)
            .map(|p| (p.total_kills, p.best_placement, p.rounds_survived))
            .unwrap_or((0, 0, 0));
        let summary = net_steam::stats::MatchSummary {
            kills,
            best_placement,
            players: self.world.players.len().max(1) as u32,
            rounds: self.meta.round.max(1),
            rounds_survived,
        };
        let report = net_steam::session::record_match_result(t, summary);
        // 排行榜：句柄查到了就上传分数；没查到（后台没建榜/还没回调）就跳过。
        if let Some(lb) = lb.as_ref() {
            net_steam::session::upload_leaderboard_score(t, lb, report.score);
        }
        // 结算界面要展示：读回统计 + 拉一次榜单前 5（都是异步/只读，失败不影响）。
        let snap = net_steam::session::stats_snapshot(t);
        if let Some(lb) = lb.as_ref() {
            net_steam::session::request_leaderboard_top(t, lb, 5, &self.steam_lb_rows);
        }
        // t 到此不再使用 → 写回 self。
        self.steam_stats_snapshot = Some(snap);
        let msg = if !report.achievements.is_empty() {
            let names: Vec<&str> = report
                .achievements
                .iter()
                .map(|k| net_steam::stats::achievement_label(k))
                .collect();
            i18n::tf("成就已上报：{names}", &[("names", names.join(i18n::t("、")))])
        } else if report.had_failure {
            i18n::t("战绩上报未生效（需在 Steamworks 后台配置统计/成就）").to_string()
        } else {
            String::new()
        };
        if !msg.is_empty() {
            self.steam_toast = (msg, now + 6.0);
        }
    }

    /// 读 **Steam 语言设置**并应用（进入主菜单/大厅时调用；无 Steam 会话时不清空已有值）。
    ///
    /// 语义：`LangPref::Auto` 跟随 Steam；`LangPref::Fixed` 无视 Steam（手动覆盖）。
    /// 也负责把最新 Steam 值缓存到 `self.steam_lang`，供设置界面里切换“自动/固定”时重新解析。
    #[cfg(feature = "steam")]
    pub(crate) fn steam_sync_language(&mut self) {
        // 取出 Steam 游戏语言码（自有 String，借此结束对 `self` 的不可变借用）。
        let code = self.steam_transport().and_then(|t| t.current_game_language());
        let steam = code.as_deref().and_then(i18n::Lang::from_steam_code);
        if steam == self.steam_lang {
            return;
        }
        if let Some(code) = code.as_deref() {
            eprintln!("[i18n] Steam game language: {code} -> {steam:?}");
        }
        self.steam_lang = steam;
        let resolved = self.lang_pref().resolve(steam);
        i18n::set_lang(resolved);
    }

    /// 把房间成员 + 对局参与者标记为 Steam「近期一起玩过」（填充 Steam 客户端自带列表）。
    /// Steam 要求当前用户与对方在同一游戏里才会建立关联，故在房间/对局中调用；
    /// 仅当目标集合**变化**时才真正调 Steam（避免每 0.5s 重复标记同一批人）。
    /// 建议放在节流的 `steam_refresh_network_info` 里调用。
    #[cfg(feature = "steam")]
    pub(crate) fn steam_mark_played_with(&mut self) {
        // 汇总房间成员 + 对局参与者（两处各自可能包含对方没有的 id）。
        let mut ids: Vec<u64> = self.steam_roster.iter().map(|(_, _, id)| *id).collect();
        ids.extend(self.steam_participants.iter().copied());
        let Some(t) = self.steam_transport() else { return };
        let targets = net_steam::session::played_with_targets(t.steam_id(), &ids);
        if targets.is_empty() || targets == self.steam_played_with {
            return; // 没人可标 / 集合没变 → 不重复调 Steam。
        }
        let n = net_steam::session::mark_played_with(t, &ids);
        eprintln!("[steam-coplay] marked {n} player(s) as recently-played-with: {targets:?}");
        self.steam_played_with = targets;
    }

    /// 诊断（R0，`--netdiag`）：打印大厅 owner/成员 + 各 peer 连接状态，并广播大厅聊天探针。
    /// 用途：真机验证 V1（房主离开后大厅是否存活 / 大厅聊天是否可用）与 V2（断链时的连接状态取值）。
    /// 默认关闭，不影响正常游玩。
    #[cfg(feature = "steam")]
    pub(crate) fn steam_log_net_diag(&self) {
        if !self.net_diag {
            return;
        }
        let Some(t) = self.steam_transport() else { return };
        let me = t.steam_id();
        // 每 30 帧（~0.5s）：各 peer 的 Steam 连接状态（V2，细粒度观察断链时的状态迁移）。
        let ids: Vec<u64> = self.steam_roster.iter().map(|(_, _, id)| *id).collect();
        for id in ids {
            if id == me {
                continue;
            }
            eprintln!("[netdiag] conn[{id}]={:?}", net_steam::session::peer_connection_state(t, id));
        }
        // 每 150 帧（~2.5s）：大厅 owner/成员 + 发一条大厅聊天探针（V1，看房主离开后大厅是否还在）。
        if self.steam_net_ticks % 150 == 1 {
            if let Some(lid) = self.steam_lobby_id {
                let lobby = net_steam::steamworks::LobbyId::from_raw(lid);
                let mm = t.matchmaking();
                let owner = mm.lobby_owner(lobby).raw();
                let members: Vec<u64> = mm.lobby_members(lobby).iter().map(|s| s.raw()).collect();
                eprintln!("[netdiag] lobby={lid} owner={owner} members={members:?} me={me}");
                let msg = format!("[CB1]diag from={me}");
                let ok = net_steam::session::send_lobby_chat(t, lid, msg.as_bytes());
                eprintln!("[netdiag] lobby-chat send ok={ok} bytes={}", msg.len());
            }
        }
    }

    /// 刷新好友列表（展开邀请面板时调一次；R 手动刷新）。
    #[cfg(feature = "steam")]
    pub(crate) fn steam_refresh_friends(&mut self) {
        let lobby = self.steam_lobby_id;
        let Some(t) = self.steam_transport() else { return };
        let friends = net_steam::session::list_friends(t, lobby);
        self.steam_friends = friends;
        if self.steam_friend_selection >= self.steam_friends.len() {
            self.steam_friend_selection = self.steam_friends.len().saturating_sub(1);
        }
    }

    /// 主菜单：best-effort 初始化一次 Steam 会话，好让好友从 Steam 好友列表点「加入游戏」时
    /// 我们这边的 `GameLobbyJoinRequested` 回调能收到（回调只在 `run_callbacks` 时泵出，必须有 Client）。
    /// 失败（Steam 未运行/未登录）不影响单机与局域网，只是收不到邀请。
    #[cfg(feature = "steam")]
    pub(crate) fn steam_ensure_session(&mut self) {
        if self.steam_sess.is_some() || self.steam_session_tried {
            return;
        }
        self.steam_session_tried = true;
        match net_steam::session::SteamSession::init(APP_ID, STEAM_VIRTUAL_PORT) {
            Ok(s) => {
                self.steam_my_display_name = s
                    .transport
                    .friends()
                    .get_friend(net_steam::steamworks::SteamId::from_raw(s.transport.steam_id()))
                    .name();
                eprintln!("[steam] session ready, display name='{}'", self.steam_my_display_name);
                self.steam_sess = Some(s);
                #[cfg(feature = "unified-ffa")]
                self.load_unified_checkpoint();
            }
            Err(e) => eprintln!("[steam] session init failed (邀请将不可用): {e:?}"),
        }
    }

    /// 仅由空闲主菜单调用。与列表点击共用查房和归队校验，保留本机的归队凭据。
    #[cfg(feature = "steam")]
    pub(crate) fn steam_enter_from_invite(&mut self, ctx: &mut Context, req: net_steam::session::JoinRequest) {
        eprintln!("[steam-invite] checking lobby={} from={}", req.lobby, req.from);
        self.discard_room_cfg();
        self.create_confirm_pending = false;
        self.close_settings_panels();
        self.training_open = false;
        self.steam_lobby_menu = false;
        self.steam_lobby_create = false;
        self.steam_lobby_list = false;
        self.steam_search = RoomSearch::Idle;
        self.steam_list_lobbies.clear();
        self.steam_list_all.clear();
        self.steam_join_lobby_id = Some(req.lobby);
        self.enter_steam_mode(ctx, false, 2, None, None);
    }
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "steam")]
    #[test]
    fn room_search_never_supersedes_an_active_request() {
        use super::RoomSearch::*;
        assert!(Idle.should_start(false, 0.0));
        assert!(!Searching.should_start(true, 30.0));
        for state in [Complete, Failed("error")] {
            assert!(!state.should_start(false, 30.0));
            assert!(!state.should_start(true, 0.1));
            assert!(state.should_start(true, super::LOBBY_REFRESH_COOLDOWN_SECS));
        }
    }

    #[cfg(feature = "steam")]
    #[test]
    fn search_timeout_missing_session_and_failed_call_are_not_empty_results() {
        use super::RoomSearch;
        use std::io::{Error, ErrorKind};
        let failed = |kind| RoomSearch::failure(&Error::from(kind));
        assert_eq!(failed(ErrorKind::TimedOut), RoomSearch::Failed("搜索房间超时"));
        assert_eq!(failed(ErrorKind::NotConnected), RoomSearch::Failed("Steam 不可用"));
        assert_eq!(failed(ErrorKind::Other), RoomSearch::Failed("搜索房间失败"));
    }

    #[test]
    fn takeover_online_players_exclude_departed_successor_without_admitting_guests() {
        let online = [100, 200, 300, 400];
        assert_eq!(super::takeover_online_players(&online, 100, 300, &[300, 400, 999]), [300, 400]);
        assert_eq!(super::takeover_online_players(&online, 100, 300, &[100, 300]), [300]);
        assert_eq!(super::takeover_online_players(&online, 100, 300, &[]), [200, 300, 400]);
        assert_eq!(super::takeover_online_players(&online, 100, 300, &[400]), [200, 300, 400]);
    }

    #[cfg(feature = "steam")]
    #[test]
    fn finished_takeover_serves_committed_result_to_returning_slot() {
        use game_core::meta::{MatchConfig, MatchPhase, MatchState};
        use game_core::world::World;
        use game_core::world_ser::{pack_snapshot, snapshot_from_bytes, world_to_bytes};
        use net::{ClientLockstep, HostLockstep, Packet, Peer, Transport};
        use std::{cell::RefCell, io};

        struct Wire {
            incoming: RefCell<Option<(Peer, Vec<u8>)>>,
            sent: Vec<(Peer, Packet)>,
        }
        fn peer(id: u64) -> Peer { Peer::Steam { id, conn: None } }
        impl Transport for Wire {
            fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<Option<(usize, Peer)>> {
                Ok(self.incoming.get_mut().take().map(|(from, bytes)| {
                    buf[..bytes.len()].copy_from_slice(&bytes);
                    (bytes.len(), from)
                }))
            }
            fn send_to(&mut self, bytes: &[u8], to: &Peer) -> io::Result<usize> {
                self.sent.push((*to, Packet::decode(bytes).unwrap()));
                Ok(bytes.len())
            }
            fn local(&self) -> Peer { peer(200) }
        }

        let world = World::new(3, 42);
        let world_bytes = world_to_bytes(&world);
        let config = MatchConfig { total_rounds: 1, ..MatchConfig::default() };
        let mut meta = MatchState::new(config, &[0, 1, 2], 8);
        let late = Packet::Snapshot {
            seq: 41,
            your_index: 0xff,
            world_bytes: pack_snapshot(&world_bytes, &meta),
        };
        let wire = Wire { incoming: RefCell::new(Some((peer(100), late.encode()))), sent: Vec::new() };
        let mut client = ClientLockstep::new(wire, 1, peer(100));
        client.set_start_seq(40);
        let mut rcv = vec![0; 256 * 1024];
        client.pump_learning(&mut rcv).unwrap();
        assert!(super::SteamMigrationOrigin::capture_finished(&mut client, 100, 200, Some(200)).is_none());
        assert!(super::SteamMigrationOrigin::capture_finished(&mut client, 200, 200, Some(300)).is_none());
        assert_eq!(client.cached_snapshot().unwrap().1, 41);

        meta.register_round_win(1);
        meta.finish_round(vec![1, 0, 2]);
        assert_eq!(meta.phase, MatchPhase::Finished);
        let origin = super::SteamMigrationOrigin::capture_finished(&mut client, 200, 200, Some(200)).unwrap();
        assert_eq!(origin.host, peer(100));
        assert!(origin.baseline.is_none());
        assert!(client.cached_snapshot().is_none());
        let seq = client.expect_seq();
        let mut host = HostLockstep::takeover(
            client, 1, 3, vec![0, 2], vec![None, None], vec![true, true],
            vec![Some(100), Some(300)], Some((pack_snapshot(&world_bytes, &meta), seq)),
        );
        host.set_local_identity(200);
        let request = Packet::ReconnectReq { identity: 300, last_known_seq: 0 };
        host.transport_ref().incoming.replace(Some((peer(300), request.encode())));
        crate::service_finished_steam_recovery(MatchPhase::Finished, Some(&mut host));
        assert_eq!(host.next_seq(), 40);
        let served = host.transport_ref().sent.iter().find_map(|(to, packet)| match packet {
            Packet::Snapshot { world_bytes, seq: 40, your_index: 2 } if *to == peer(300) => {
                Some(snapshot_from_bytes(world_bytes).unwrap().1)
            }
            _ => None,
        }).expect("returning player must receive the committed result and original slot");
        assert_eq!(served.to_bytes(), meta.to_bytes());
    }
    #[test]
    fn learning_migration_keeps_local_purchase_and_other_players_authoritative_config() {
        use game_core::{item::ItemId, meta::{MatchConfig, MatchState}, world::World};
        use net::lockstep::RejoinedWorld;

        let mut local = MatchState::new(MatchConfig { starting_gold: 100, ..Default::default() }, &[0, 1, 2], 8);
        local.begin_first_round_config();
        let mut old_host = local.clone();
        assert!(local.profiles[1].buy_item(ItemId::Boots1));
        assert!(old_host.profiles[2].buy_item(ItemId::Boots1));
        old_host.profiles[1].score = 3;
        old_host.profiles[1].team = 7;
        let prepare = |seq| RejoinedWorld {
            world: World::new(3, 42),
            meta: old_host.clone(),
            seq,
            index: 1,
        };
        let mut same = prepare(40);
        super::preserve_local_learning_config(&local, 40, 1, &mut same);
        assert_eq!((same.meta.profiles[1].gold, same.meta.profiles[2].gold), (95, 95));
        assert!(same.meta.profiles[1].items.contains(&ItemId::Boots1));
        assert!(same.meta.profiles[2].items.contains(&ItemId::Boots1));
        assert_eq!((same.meta.profiles[1].score, same.meta.profiles[1].team), (3, 7));

        let mut other_frame = prepare(41);
        super::preserve_local_learning_config(&local, 40, 1, &mut other_frame);
        assert!(other_frame.meta.profiles[1].items.is_empty());
        let mut other_round = prepare(40);
        other_round.meta.round += 1;
        super::preserve_local_learning_config(&local, 40, 1, &mut other_round);
        assert!(other_round.meta.profiles[1].items.is_empty());

        let mut after_first_round = prepare(40);
        after_first_round.meta.finish_first_round_config();
        after_first_round.meta.finish_round(vec![0, 1, 2]);
        assert_eq!(after_first_round.meta.phase, game_core::meta::MatchPhase::Learning);
        assert_eq!(after_first_round.meta.round, local.round);
        super::preserve_local_learning_config(&local, 40, 1, &mut after_first_round);
        assert!(after_first_round.meta.profiles[1].items.is_empty());
    }

    #[test]
    fn learning_migration_keeps_a_sale_against_an_older_snapshot() {
        use game_core::{item::ItemId, meta::{MatchConfig, MatchState}, world::World};
        use net::lockstep::RejoinedWorld;

        let mut cached = MatchState::new(MatchConfig { starting_gold: 100, ..Default::default() }, &[0, 1, 2], 8);
        cached.begin_first_round_config();
        assert!(cached.profiles[2].buy_item(ItemId::Boots1));
        let mut local = cached.clone();
        assert!(local.profiles[2].sell_item(ItemId::Boots1));
        assert!(cached.profiles[1].buy_item(ItemId::Boots1));

        let mut recovery = RejoinedWorld { world: World::new(3, 42), meta: cached, seq: 40, index: 2 };
        super::preserve_local_learning_config(&local, 40, 2, &mut recovery);

        assert_eq!(recovery.meta.profiles[2].gold, 99);
        assert!(!recovery.meta.profiles[2].items.contains(&ItemId::Boots1));
        assert_eq!(recovery.meta.profiles[1].gold, 95);
        assert!(recovery.meta.profiles[1].items.contains(&ItemId::Boots1));
    }

    #[test]
    fn same_host_learning_recovery_keeps_unconfirmed_local_purchase() {
        use game_core::{item::ItemId, meta::{MatchConfig, MatchState}, world::World, world_ser::snapshot_from_bytes};
        use net::lockstep::RejoinedWorld;

        let mut authoritative = MatchState::new(MatchConfig::default(), &[0, 1], 8);
        authoritative.begin_first_round_config();
        let mut local = authoritative.clone();
        assert!(local.profiles[1].buy_item(ItemId::Boots1));

        let world_bytes = game_core::world_ser::world_to_bytes(&World::new(2, 42));
        let bytes = game_core::world_ser::pack_snapshot(&world_bytes, &authoritative);
        let (world, meta) = snapshot_from_bytes(&bytes).unwrap();
        assert!(super::accepts_same_host_recovery(&local, 40, &world, &meta, 40));
        let mut recovery = RejoinedWorld { world, meta, seq: 40, index: 1 };
        super::preserve_local_learning_config(&local, 40, 1, &mut recovery);

        assert_eq!(recovery.meta.profiles[1].items, vec![ItemId::Boots1]);
        assert_eq!(recovery.meta.profiles[1].gold, authoritative.profiles[1].gold - 5);
        assert_eq!(recovery.meta.profiles[0].gold, authoritative.profiles[0].gold);
    }

    #[test]
    fn cutoff_recovery_keeps_only_the_local_sale_at_the_same_shop_boundary() {
        use game_core::{item::ItemId, meta::{MatchConfig, MatchState}, world::World};
        use net::lockstep::RejoinedWorld;

        let mut cached = MatchState::new(MatchConfig { starting_gold: 100, ..Default::default() }, &[0, 1, 2], 8);
        cached.begin_first_round_config();
        assert!(cached.profiles[2].buy_item(ItemId::Boots1));
        let mut local = cached.clone();
        assert!(local.profiles[2].sell_item(ItemId::Boots1));
        local.finish_first_round_config();
        let saved = |seq| RejoinedWorld { world: World::new(3, 42), meta: cached.clone(), seq, index: 2 };

        let mut same = saved(40);
        super::preserve_local_shop_config(&local, 40, 2, true, &mut same);
        assert_eq!(same.meta.profiles[2].gold, 99);
        assert!(same.meta.profiles[2].items.is_empty());

        let mut newer = saved(41);
        super::preserve_local_shop_config(&local, 40, 2, true, &mut newer);
        assert_eq!(newer.meta.profiles[2].gold, 95);
        let mut fighting = saved(40);
        super::preserve_local_shop_config(&local, 40, 2, false, &mut fighting);
        assert_eq!(fighting.meta.profiles[2].gold, 95);
    }

    #[cfg(feature = "steam")]
    #[test]
    fn migration_retargets_after_owner_changes_without_installing_old_candidate_snapshot() {
        use game_core::meta::{MatchConfig, MatchState};
        use game_core::world::World;
        use game_core::world_ser::{pack_snapshot, world_to_bytes};
        use net::{Packet, Peer, Transport};
        use std::{cell::RefCell, collections::VecDeque, io, rc::Rc};

        #[derive(Default)]
        struct Wire {
            packets: Rc<RefCell<VecDeque<(Peer, Vec<u8>)>>>,
            last_send: Option<Peer>,
        }
        impl Transport for Wire {
            fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<Option<(usize, Peer)>> {
                Ok(self.packets.borrow_mut().pop_front().map(|(peer, bytes)| {
                    buf[..bytes.len()].copy_from_slice(&bytes);
                    (bytes.len(), peer)
                }))
            }
            fn send_to(&mut self, bytes: &[u8], to: &Peer) -> io::Result<usize> {
                self.last_send = Some(*to);
                Ok(bytes.len())
            }
            fn local(&self) -> Peer { peer(400) }
        }
        fn peer(id: u64) -> Peer { Peer::Steam { id, conn: None } }

        let world = World::new(4, 42);
        let meta = MatchState::new(MatchConfig::default(), &[0, 1, 2, 3], 8);
        let bytes = pack_snapshot(&world_to_bytes(&world), &meta);
        let snapshot = |seq, your_index| Packet::Snapshot { seq, your_index, world_bytes: bytes.clone() };
        let wire = Wire::default();
        let inbox = Rc::clone(&wire.packets);
        inbox.borrow_mut().push_back((peer(100), snapshot(10, 0xff).encode()));
        let mut cli = net::ClientLockstep::new(wire, 3, peer(100));
        let mut rcv = vec![0; 256 * 1024];
        cli.pump_learning(&mut rcv).unwrap();
        let origin = super::SteamMigrationOrigin::capture(&mut cli, 1);
        let online = [100, 200, 300, 400];

        assert_eq!(origin.select_owner(200, 400, &online, &mut cli), Some(200));
        inbox.borrow_mut().push_back((peer(200), snapshot(20, 3).encode()));
        cli.pump_learning(&mut rcv).unwrap();
        assert_eq!(cli.cached_snapshot().unwrap().1, 20);

        for owner in [0, 100, 999] {
            assert_eq!(origin.select_owner(owner, 400, &online, &mut cli), None);
        }
        assert_eq!(origin.select_owner(400, 400, &online, &mut cli), Some(400));
        assert_eq!(cli.host_peer(), peer(200), "self-promotion must not target our own SteamID");
        assert_eq!(origin.baseline.as_ref().unwrap().seq, 10);
        assert_eq!(origin.baseline.as_ref().unwrap().index, 1, "cached takeover uses the World slot");

        assert_eq!(origin.select_owner(300, 400, &online, &mut cli), Some(300));
        assert!(cli.cached_snapshot().is_none());
        cli.send_reconnect_req(400).unwrap();
        assert_eq!(cli.transport_ref().last_send, Some(peer(300)));
        inbox.borrow_mut().extend([
            (peer(200), snapshot(20, 3).encode()),
            (peer(200), Packet::Resync { seq: 20 }.encode()),
            (peer(300), snapshot(12, 3).encode()),
            (peer(300), Packet::Resync { seq: 12 }.encode()),
        ]);
        assert_eq!(cli.recv_rejoined_world_if(&mut rcv, |_, _, _| true).unwrap().unwrap().seq, 12);
    }
    use super::elect_new_host;

    #[test]
    fn learning_snapshots_before_and_after_first_round_have_distinct_metadata() {
        use game_core::meta::{MatchConfig, MatchPhase, MatchState};
        use game_core::world::World;
        use game_core::world_ser::{pack_snapshot, snapshot_from_bytes, world_to_bytes};
        let world = World::new(3, 21);
        let mut meta = MatchState::new(MatchConfig::default(), &[0, 1, 2], 8);
        meta.begin_first_round_config();
        let before = pack_snapshot(&world_to_bytes(&world), &meta);
        assert!(meta.tick_learning(41.0));
        assert_eq!((meta.round, meta.phase), (1, MatchPhase::Fighting));
        meta.finish_round(vec![0, 1, 2]);
        let after = pack_snapshot(&world_to_bytes(&world), &meta);
        let (_, before_meta) = snapshot_from_bytes(&before).unwrap();
        let (_, after_meta) = snapshot_from_bytes(&after).unwrap();
        assert_eq!((before_meta.round, before_meta.phase), (after_meta.round, after_meta.phase));
        assert!(before_meta.is_first_config());
        assert!(!after_meta.is_first_config());
        assert!(meta.tick_learning(41.0));
        assert_eq!((meta.round, meta.phase), (2, MatchPhase::Fighting));
        assert_eq!(after_meta.round + 1, meta.round);
    }

    #[test]
    fn audit_current_learning_snapshot_can_recover_missing_final_frame() {
        use game_core::fix::{Fix64, Vec2};
        use game_core::meta::{MatchConfig, MatchPhase, MatchState};
        use game_core::world::{PlayerInput, World};
        use game_core::world_ser::{pack_snapshot, snapshot_from_bytes, world_to_bytes};
        let mut world = World::new(3, 21);
        world.obstacles.clear();
        world.ice.clear();
        world.players[1].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
        world.players[2].pos = Vec2::new(Fix64::from_num(-1800), Fix64::ZERO);
        world.players[1].hp = Fix64::from_num(0.05);
        world.players[2].hp = Fix64::from_num(0.05);
        let client_world = world.clone();
        let client_meta = MatchState::new(MatchConfig::default(), &[0, 1, 2], 8);
        let mut host_meta = client_meta.clone();
        world.step(vec![PlayerInput::default(); 3], Fix64::from_num(1.0 / 60.0));
        assert!(world.round_over() && !client_world.round_over());
        for winner in world.round_winners() { host_meta.register_round_win(winner); }
        host_meta.finish_round(world.placement());
        assert_eq!(host_meta.phase, MatchPhase::Learning);
        let snapshot = pack_snapshot(&world_to_bytes(&world), &host_meta);
        let (mut restored, mut restored_meta) = snapshot_from_bytes(&snapshot).unwrap();
        assert!(restored.round_over());
        assert_eq!(restored_meta.phase, MatchPhase::Learning);
        assert_eq!(restored_meta.round, client_meta.round);
        assert!(super::accepts_same_host_recovery(&client_meta, 39, &restored, &restored_meta, 40));
        assert!(!super::accepts_same_host_recovery(&client_meta, 40, &restored, &restored_meta, 40));
        // Same-host recovery cannot replay a previously consumed frame even
        // when the snapshot is in the same phase.
        assert!(!super::accepts_same_host_recovery(&client_meta, 40, &restored, &client_meta, 39));
        assert!(super::accepts_same_host_recovery(&client_meta, 40, &restored, &client_meta, 40));
        let mut next_round = client_meta.clone();
        next_round.round += 1;
        assert!(!super::accepts_same_host_recovery(&next_round, 39, &restored, &restored_meta, 40));
        let mut first_shop = client_meta.clone();
        first_shop.begin_first_round_config();
        assert!(!super::accepts_same_host_recovery(&client_meta, 39, &restored, &first_shop, 40));
        // At equal next_seq a settled round must not go back to Fighting.
        assert!(!super::accepts_same_host_recovery(&restored_meta, 40, &restored, &client_meta, 40));
        assert!(super::accepts_same_host_recovery(&first_shop, 40, &client_world, &client_meta, 40));
        assert!(super::accepts_same_host_recovery(&restored_meta, 40, &client_world, &next_round, 40));

        #[cfg(feature = "steam")]
        {
            let before = restored_meta.to_bytes();
            assert!(!super::super::settle_steam_round_frame(&mut restored, &mut restored_meta, 39));
            assert_eq!(restored_meta.to_bytes(), before, "installing the settled World must not award score or placements twice");
        }
    }

    /// R3'：owner 合法（是参与成员且非旧 host）时优先选 owner——即使它不是最小 SteamID。
    #[test]
    fn elect_prefers_lobby_owner_when_valid() {
        assert_eq!(elect_new_host(500, 100, &[100, 500, 300]), 500);
    }

    #[cfg(feature = "steam")]
    #[test]
    fn departing_host_hands_lobby_to_an_online_participant() {
        use super::departing_host_successor;

        let participants = [10, 20, 30, 40];
        let members = [10, 99, 30, 40];
        assert_eq!(departing_host_successor(10, &members, &participants, &[10, 99, 20, 30, 40]), Some(30));
        assert_eq!(departing_host_successor(10, &members, &participants, &[10, 99, 20]), None);
        assert_eq!(departing_host_successor(10, &[10, 30, 40], &participants, &[10, 30, 40]), None);
    }

    #[cfg(feature = "steam")]
    #[test]
    fn waiting_lock_survives_owner_change_and_one_press_unlocks() {
        let mut a = super::WaitingLock::default();
        let published = a.toggle(|joinable| !joinable);
        assert_eq!(published, Some("1"));
        let mut b = super::WaitingLock::default();
        b.inherit(published);
        b.inherit(None);
        assert!(b.locked);
        assert_eq!(b.toggle(|_| false), None);
        assert!(b.locked, "failed Steam call leaves the old state intact");
        let unlocked = b.toggle(|joinable| joinable);
        assert_eq!(unlocked, Some("0"));
        b.inherit(published);
        assert!(!b.locked, "late update cannot undo a successful local change");
        let mut c = super::WaitingLock::default();
        c.inherit(published);
        c.inherit(unlocked);
        assert!(!c.locked);
    }

    #[cfg(feature = "steam")]
    #[test]
    fn late_roster_only_allows_waiting_for_the_original_opening() {
        let roster = super::LobbyMatchRoster::parse("10,10,20,30").unwrap();
        assert!(roster.can_wait_for_opening(20, Some(10)));
        assert!(!roster.can_wait_for_opening(40, Some(10)));
        assert!(!roster.can_wait_for_opening(20, None), "already promoted in the waiting room");
        assert!(!roster.can_wait_for_opening(20, Some(30)), "already retargeted");
        let migrated = super::LobbyMatchRoster::parse("30,10,20,30").unwrap();
        assert!(!migrated.can_wait_for_opening(20, Some(30)));
        assert!(!migrated.can_wait_for_opening(30, Some(10)));
    }

    #[cfg(feature = "steam")]
    #[test]
    fn room_lock_reopens_only_after_the_match_roster_is_published() {
        let published = std::cell::Cell::new(false);
        let mut joinable = false;
        super::publish_return_access(10, &[10, 20], |raw| {
            assert_eq!(raw, "10,10,20");
            published.set(true);
            true
        }, |allow| {
            assert!(published.get());
            joinable = allow;
            true
        }).unwrap();
        assert!(joinable);

        for players in [&[10, 20], &[10, 10]] {
            assert!(super::publish_return_access(10, players,
                |raw| { assert_eq!(raw, "10,10,20"); false },
                |_| panic!("never unlock without a valid published roster"),
            ).is_err());
        }
        assert!(super::publish_return_access(10, &[10, 20], |_| true, |_| false).is_err());
    }

    #[cfg(feature = "steam")]
    #[test]
    fn running_lobby_requires_this_accounts_live_return_ticket() {
        let mut h = crate::rejoin::RejoinSession {
            lobby_id: 42, my_steam_id: 20, participants: vec![10, 20], host_id: 10,
            match_key: net_steam::session::MATCH_VALUE.to_string(),
            protocol_version: game_core::PROTOCOL_VERSION, saved_at_unix: 100,
            in_match: true, ended: false, round: 1, room_name: String::new(),
        };
        let active = Some("10,10,20");
        let allowed = |roster, id, me, ticket| {
            super::allows_room_entry(roster, id, me, ticket, 110, Some(10))
        };
        assert!(allowed(None, 42, 30, None), "waiting room");
        assert!(!allowed(active, 42, 30, None), "guest found a now stale list entry");
        assert!(!allowed(active, 42, 20, None), "deleted ticket");
        assert!(allowed(active, 42, 20, Some(&h)));
        assert!(!allowed(active, 41, 20, Some(&h)));
        assert!(!allowed(active, 42, 30, Some(&h)));
        assert!(!super::allows_room_entry(active, 42, 20, Some(&h), 111, Some(10)));
        h.ended = true;
        assert!(!super::allows_room_entry(active, 42, 20, Some(&h), 110, None));
    }

    #[cfg(feature = "steam")]
    #[test]
    fn running_lobby_accepts_changed_host_but_not_replaced_or_reordered_players() {
        let h = crate::rejoin::RejoinSession {
            lobby_id: 42, my_steam_id: 10, participants: vec![10, 20, 30], host_id: 10,
            match_key: net_steam::session::MATCH_VALUE.to_string(),
            protocol_version: game_core::PROTOCOL_VERSION, saved_at_unix: 100,
            in_match: true, ended: false, round: 1, room_name: String::new(),
        };
        let allowed = |raw| super::allows_room_entry(Some(raw), 42, 10, Some(&h), 100, None);
        assert!(allowed("30,10,20,30"));
        for invalid in ["", "10,10,20", "30,10,30,20", "30,10,40,30", "10,10,10,30", "bad"] {
            assert!(!allowed(invalid), "{invalid}");
        }
    }

    #[cfg(feature = "steam")]
    #[test]
    fn waiting_lobby_owner_hands_off_only_after_match_host_leaves() {
        let roster = super::LobbyMatchRoster::parse("10,10,20,30").unwrap();
        assert_eq!(roster.relay_target(99, 99, &[99, 30, 20]), Some(20));
        assert_eq!(roster.relay_target(99, 99, &[99, 30]), Some(30));
        assert_eq!(roster.relay_target(99, 99, &[99, 10, 20]), None);
        assert_eq!(roster.relay_target(99, 10, &[99, 20, 30]), None);
        assert_eq!(roster.relay_target(20, 20, &[20, 30, 99]), None);
        assert_eq!(roster.relay_target(99, 99, &[20, 30]), None);
        assert_eq!(roster.relay_target(99, 99, &[99, 98]), None);

        for malformed in ["", "10,20,30", "10,10,10", "0,0,20", "10,10,0", "10,10,broken"] {
            assert!(super::LobbyMatchRoster::parse(malformed).is_none(), "{malformed}");
        }
    }

    /// R4②：自栅栏判定。
    #[test]
    fn self_fence_only_when_owner_is_someone_else() {
        assert!(!super::should_self_fence(7, 7, &[7, 9]), "自己是 owner，不退位");
        assert!(!super::should_self_fence(0, 7, &[7, 9]), "无 owner，不退位");
        assert!(super::should_self_fence(9, 7, &[7, 9]), "owner 是别的参与成员 → 退位");
        assert!(super::should_self_fence(9, 7, &[]), "参与集为空（原 host）也退位");
        assert!(!super::should_self_fence(9, 7, &[7]), "owner 不在参与集 → 不退位（保守）");
    }

    /// owner 不可用（未移交 / 无效 / 不在参与集）时**不选举**（返回 0，不做最小 ID 回退）。
    #[test]
    fn elect_returns_zero_when_owner_invalid() {
        // owner 仍是旧 host（Steam 移交未反映）→ 不选举。
        assert_eq!(elect_new_host(100, 100, &[100, 500, 300]), 0);
        // 无大厅 / owner 无效（0）→ 不选举。
        assert_eq!(elect_new_host(0, 100, &[100, 500, 300]), 0);
        // owner 不在本局在线参与集（如只在大厅但未参与）→ 不选举。
        assert_eq!(elect_new_host(999, 100, &[100, 500, 300]), 0);
    }
}
