//! 帧同步核心状态机（传输无关，彻底重写）。
//!
//! 分层：`HostLockstep` 负责 host 侧「收齐输入 → 打 seq 帧 → 广播 + 缓冲补发」；
//! `ClientLockstep` 负责 client 侧「严格按序接收 → 推进 → 漏帧请求补发」。
//! 二者只依赖 `crate::transport::Transport` 抽象收发字节，故可在测试里注入
//! 「丢包 / 乱序 / 重复」的假 transport，验证在丢帧下两端仍逐位一致。
#![allow(clippy::type_complexity)] // 网络二进制签名的复杂元组类型：属协议固有，允许。
//!
//! 正确性要点：
//! - host **固定节拍**产帧：每 tick 都产（`try_emit` 恒返回 `Some`，除非已被 Takeover 取缔）；某端本 tick 无新输入时用其**上一条输入的连续量**（held，丢弃离散动作）或默认占位，不再因“缺某端输入”而停摆。
//! - client 严格按 `expect_seq` 顺序推进；收到 `seq > expect_seq`（漏帧）时向 host 发 `ReqFrame` 补发，
//!   补齐前不推进——杜绝「跳 seq」导致的永久分叉。
//! - host 保留最近 K 帧（`frame_buf`），收到 `ReqFrame` 时补发。

use crate::proto::{FrameData, Packet};
use crate::transport::{Peer, Transport};
use std::collections::{BTreeMap, VecDeque};
use std::io;

/// Stable transport identity, independent of a replaceable Steam connection handle.
fn same_peer(a: Peer, b: Peer) -> bool {
    match (a, b) {
        (Peer::Steam { id: a, .. }, Peer::Steam { id: b, .. }) => a == b,
        (Peer::Udp(a), Peer::Udp(b)) => a == b,
        _ => false,
    }
}

/// Payload validation only: membership claimed here NEVER authorizes a takeover.
pub fn takeover_payload_valid(from: Peer, seq: u64, participants: &[u64]) -> bool {
    seq != u64::MAX && !participants.is_empty() && participants.len() <= 256
        && participants.iter().enumerate().all(|(i, id)| *id != 0 && !participants[..i].contains(id))
        && match from { Peer::Steam { id, .. } => participants.contains(&id), Peer::Udp(_) => true }
}

/// 掉线客户端用的“默认输入”占位（玩家原地不动）。
fn default_input_bytes() -> Vec<u8> {
    game_core::netcode::encode_player_input(&game_core::world::PlayerInput::default())
}

// In a rules-bound lobby RoomState's presence payload is unused for gameplay.
// Fingerprint the exact published room_cfg. This checks freshness, not identity.
fn room_ready_tag(rules: &str) -> [u8; 12] {
    let mut tag = *b"CBR1........";
    tag[4..].copy_from_slice(&game_core::world_ser::state_hash_bytes(rules.as_bytes()).to_be_bytes());
    tag
}

// Only rules-bound waiting rooms require a continuous stream of ready heartbeats.
// The last intent survives coalescing, but a withdrawal must break the old timer.
#[derive(Clone, Copy, Default)]
struct RoomVote {
    ready: bool,
    interrupted: bool,
    last_ready: Option<std::time::Instant>,
}

impl RoomVote {
    fn active(&self) -> bool {
        self.ready && !self.interrupted
    }

    fn update(&mut self, ready: bool, bound: bool) {
        self.interrupted = bound && (self.interrupted || (self.ready && !ready));
        self.ready = ready;
        self.last_ready = None; // stamp the latest accepted heartbeat once per drain
    }

    fn begin_poll(&mut self, now: std::time::Instant) {
        self.interrupted = false;
        if self.last_ready.is_some_and(|last| now.saturating_duration_since(last) >= std::time::Duration::from_secs(3)) {
            self.update(false, true);
        }
    }
}

use crate::unified::{Action, InputPhase};

/// Only a timeout on an existing unified stream may be cleared by input.
/// A Leave or an absent participant at takeover requires a real rejoin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Presence {
    Online,
    Silent { first_unsent: u64 },
    Away,
}

/// One action sample per authority tick, in arrival order. Keep only the newest
/// continuous sample that followed those actions. Never recreate an action while holding input.
#[derive(Clone, Default)]
struct InputBuffer {
    orders: VecDeque<Vec<u8>>,
    actions: VecDeque<game_core::world::PlayerInput>,
    latest: Option<Vec<u8>>,
    held_target: Option<game_core::fix::Vec2>,
    overflow_reported: bool,
}

impl InputBuffer {
    const ACTION_LIMIT: usize = 64;

    fn submit(&mut self, phase: Option<InputPhase>, bytes: Vec<u8>) {
        let Some(phase) = phase else { return self.push(bytes); };
        match (phase, Action::decode(&bytes)) {
            (InputPhase::Shop(current), Some(Action::Shop { round, .. })) if round == current => {
                // Orders are edges. Idle samples never replace them, and a full
                // queue must not evict an already accepted earlier transaction.
                if self.orders.len() < Self::ACTION_LIMIT {
                    self.orders.push_back(bytes);
                    self.overflow_reported = false;
                } else if !self.overflow_reported {
                    eprintln!("[net] shop order buffer full; dropping new orders");
                    self.overflow_reported = true;
                }
            }
            (InputPhase::Battle(current), Some(Action::Battle { round, input })) if round == current => {
                self.push(game_core::netcode::encode_player_input(&input));
            }
            (InputPhase::Battle(_), Some(Action::Idle)) => self.push(bytes),
            _ => {}
        }
    }

    fn take_slot(&mut self, phase: Option<InputPhase>) -> Vec<u8> {
        match phase {
            None => self.take_for_frame(),
            Some(InputPhase::Shop(_)) => self.orders.pop_front().unwrap_or_else(default_input_bytes),
            Some(InputPhase::Frozen | InputPhase::Finished) => default_input_bytes(),
            Some(InputPhase::Battle(round)) => crate::unified::battle_bytes(round, self.take_for_frame()),
        }
    }

    fn is_chain_action(input: &game_core::world::PlayerInput) -> bool {
        matches!(input.cast, Some((game_core::skill::SkillId::S031, _)))
    }

    fn push(&mut self, bytes: Vec<u8>) {
        use game_core::netcode::decode_player_input;
        if let Ok(input) = decode_player_input(&bytes) {
            let chain_action = Self::is_chain_action(&input);
            if chain_action || input.phoenix_order || input.stop_move || input.clear_queue || !input.queued.is_empty() {
                if self.actions.len() < Self::ACTION_LIMIT {
                    self.actions.push_back(input);
                    self.latest = None;
                    self.overflow_reported = false;
                    return;
                }
                if !self.overflow_reported {
                    eprintln!("[net] input action buffer full; dropping new discrete actions");
                    self.overflow_reported = true;
                }
                // Preserve continuous intent when the bounded action queue is full.
                self.latest = Some(game_core::netcode::encode_player_input(&game_core::world::PlayerInput {
                    set_target: input.set_target,
                    cast: if chain_action { None } else { input.cast },
                    ..Default::default()
                }));
                return;
            }
        }
        self.latest = Some(bytes);
    }

    fn has_pending(&self) -> bool {
        self.latest.is_some() || !self.actions.is_empty() || !self.orders.is_empty()
    }

    fn take_for_frame(&mut self) -> Vec<u8> {
        use game_core::netcode::{decode_player_input, encode_player_input};
        if let Some(mut action) = self.actions.pop_front() {
            if self.has_pending() && !Self::is_chain_action(&action) {
                // Ordinary casts are current intent. S031 is a single action that
                // must survive later movement or idle samples.
                action.cast = None;
            }
            self.held_target = action.set_target;
            return encode_player_input(&action);
        }
        if let Some(bytes) = self.latest.take() {
            self.held_target = decode_player_input(&bytes).ok().and_then(|input| input.set_target);
            return bytes;
        }
        encode_player_input(&game_core::world::PlayerInput {
            set_target: self.held_target,
            ..Default::default()
        })
    }
}

/// 从两份世界基线（`(world_bytes, seq)`）里取 **seq 更大** 的一份；某一侧为 `None` 则取另一侧。
///
/// 用于主机迁移：host 周期广播快照（cache）与「新 host 自己的 World（fallback）」二者择新，
/// 避免低频/无周期广播时新 host 无谓回滚到更旧的缓存快照。纯函数，便于单测。
pub fn newer_snapshot(
    a: Option<(Vec<u8>, u64)>,
    b: Option<(Vec<u8>, u64)>,
) -> Option<(Vec<u8>, u64)> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if x.1 >= y.1 { x } else { y }),
        (Some(x), None) => Some(x),
        (None, y) => y,
    }
}

/// 重连应答限速间隔（S5，单位=host 产帧/tick）：client 每帧发 `ReconnectReq` 时，
/// host 仅在冷却归零时回整快照+Resync，避免在迁移探测期间被反复广播整快照刷屏。
const RECONNECT_RESP_INTERVAL: u32 = 30;

/// Fix1：补帧请求（`ReqFrame`）的**节流**：同一缺口每这么多步（≈0.25s@60fps）最多请求一次。
/// 原为每次 `step_frame` 都发（~60/s）——链路拥塞时会反向加压（host 每收一条就回一帧）。
/// 新缺口仍**立即**请求一次；且**不放弃**（UDP 靠重试补包；Steam 真补不到时由上层 3s 静默→探测/Resync 兜底）。
const REQ_FRAME_EVERY: u32 = 15;

/// R7：每位参与者默认暂停额度。
pub const PAUSE_BUDGET_DEFAULT: u8 = 3;
/// R7：恢复请求后的倒计时帧数（60fps 下约 3s，War3/Dota2 风格）。
pub const RESUME_COUNTDOWN_TICKS: u16 = 180;
/// R7：恢复完成后不可再次暂停的冷却帧数（60fps 下约 5s，防刷）。
pub const PAUSE_COOLDOWN_TICKS: u16 = 300;

/// R7：暂停状态快照（host 权威；client 收到的视图）。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PauseView {
    pub paused: bool,
    /// 暂停发起者稳定身份（0=无）；`paused && by == 0` = **系统暂停**（换主机自动暂停）。
    pub by: u64,
    /// 恢复倒计时剩余帧（>0 表示正在恢复；0 且 `paused` 表示单纯暂停中）。
    pub resume_in: u16,
    /// 各参与者剩余暂停次数（id, left）。
    pub remaining: Vec<(u64, u8)>,
    /// 换主机系统暂停期间的“已联系上玩家数”（含 host；非系统暂停时为 0）。
    pub present: u8,
    /// 换主机系统暂停期间的“应到玩家数”（含 host；非系统暂停时为 0）。
    pub total: u8,
}

/// host 侧帧同步状态机。
pub struct HostLockstep<T: Transport> {
    transport: T,
    /// 0 = host 不参与对局；1 = host 自身参与（默认占 player 0）。
    local_base: u8,
    /// host 本地的 player index（参与时有效；默认 0）。迁移后新 host 可指定为自己的原 index（不再恒为 0）。
    host_index: u8,
    /// 各 client 槽位对应的 player index（默认：host 参与时 [1..N]，不参与时 [0..N-1]；迁移后按新 host 重排）。
    client_indices: Vec<u8>,
    /// 需要收齐的 client 数。
    expected: usize,
    /// 本局实际参与对局的 client 槽位集合（`None`=全部 expected 槽位都参与，兼容满员/局域网）。
    /// 用于“人不满也启动”：建房上限里只有部分 client 进场就绪，host 开局时把“实际就绪者”设为参与集，
    /// 产帧与就绪/配置判定仅对参与集要求，其余 vacant 槽位排除在局外。
    active: Option<Vec<bool>>,
    /// 本局参与玩家的【原 player index】有序列表（host=0 恒在首，其余按参与 client 槽升序）。
    /// new(=本局世界内) index 即“在该列表中的位置”，产帧/配置/self_index 都用 new index，保证不满员时两端角色数量与编号一致。
    participants_orig: Vec<u8>,
    recovery_uses_world_slots: bool,
    /// 各 client peer（下标=client 序号 - local_base）。
    client_peers: Vec<Option<Peer>>,
    client_inputs: Vec<InputBuffer>,
    local_input: InputBuffer,
    // None keeps the existing game protocol until a unified opening is committed.
    input_phase: Option<InputPhase>,
    /// 下一帧 seq。
    next_seq: u64,
    /// 最近若干帧（含全部玩家输入），供补发。
    frame_buf: VecDeque<(u64, FrameData)>,
    /// frame_buf 保留的帧数。
    pub frame_buf_capacity: usize,
    /// 各 client 上报的玩家配置（`PlayerCfg` 字节；下标=client 序号 - local_base）。
    cfgs: Vec<Option<Vec<u8>>>,
    /// 各 client 的 cfg 自上次取用后是否新到 → 供上层在学习期**增量应用**到 `meta`。
    cfgs_dirty: Vec<bool>,
    final_cfgs: Vec<bool>,
    verified_cfgs: Vec<bool>,
    config_proof: Option<(u64, Vec<u8>)>,
    /// True from the shop cutoff until the verified combat baseline is committed.
    /// Rejoin requests must wait instead of receiving the last learning snapshot.
    shop_transition: bool,
    /// host 自身（player 0）上报的配置（学习阶段结束时设定）。
    local_cfg: Option<Vec<u8>>,
    config_round: u32,
    /// 非在线席位用默认输入占位。静默与主动离开使用不同的恢复条件。
    presence: Vec<Presence>,
    /// 正在等待恢复基线的归队者。它们不阻塞商店屏障，但也不等同于
    /// “已离开”：不清空输入/端点，成功后直接回到正常客户端状态。
    rejoin_pending: Vec<bool>,
    /// 在线集自上次取用后是否变化（离开/掉线/重连）→ 上层据此重新广播。
    online_dirty: bool,
    /// 各 client 的稳定端点（掉线丢失 `client_peers` 后仍保留，用于把重连请求的 from 映射回槽位）。
    client_addr: Vec<Option<Peer>>,
    /// 各 client 的稳定身份（u64：Steam=SteamID；局域网=握手时登记的随机/指定身份）。重连按身份找回槽位。
    client_identities: Vec<Option<u64>>,
    /// 各 client 连续「未在本帧提供输入」的已产帧数（用于 host 自动判定掉线）。
    idle_ticks: Vec<u32>,
    /// Steam 判活独立于输入消费。收到上行时清空，由收包后的首次检查记录单调时间。
    silent_since: Vec<Option<f64>>,
    /// 各 client 重连应答限速剩余帧数（S5）：>0 时忽略其 `ReconnectReq` 的快照/Resync 广播，
    /// 避免 client 每帧重连探测时被 host 反复广播整快照刷屏（Steam 迁移探测即每帧发 ReconnectReq）。
    reconnect_cooldown: Vec<u32>,
    /// 各 client 当前是否已就绪（可撤销；由 `Packet::PlayerReady` 更新）。
    clients_ready: Vec<RoomVote>,
    room_ready_tag: Option<[u8; 12]>,
    /// 各 client 当前是否已配好技能/配置（开局配置阶段由 `Packet::RoomState.build_done` 更新）。
    /// host 收齐所有端(含自身) `build_done` 才产首帧统一开战（对齐局域网机制，消除“各端分别按 o 进对局不同步”）。
    clients_build_done: Vec<bool>,
    /// 累计收到过的 `PlayerReady` 包总数（诊断用：区分“包根本没到”与“到了但值为 false”）。
    ready_packets_seen: u64,
    /// 累计收到过并被 `poll`/`poll_cfg` 处理记进 `cfgs` 的 `PlayerCfg` 包数（诊断用）。
    player_cfg_packets_seen: u64,
    /// 最近一次保存的整场 World 快照字节 + 接回 seq（供重连者重建后从该 seq 继续）。
    snapshot: Option<(Vec<u8>, u64)>,
    /// 距上次成功产帧/收到有效回包的 tick（用于 host 侧自动判定客户端掉线）。
    /// 仅在需要时由调用方驱动更新（见 `bump_alive`）。
    pub alive_tick: u64,
    /// 本 host 是否已被另一新 host 的 `Takeover` 取缔（S2/S4，防脑裂）：
    /// 置位后 `try_emit` 不再产权威帧、上层应据此降级或退回主菜单，避免与新 host 双权威。
    superseded: bool,
    /// R6b：若被取缔，记录发来 `Takeover` 的端（通常即新 host），供上层转 client 归队。
    superseded_by: Option<Peer>,
    /// Trusted coordinator's current elected successor, never derived from packets.
    takeover_authority: Option<Peer>,
    /// 旧 host 退位通知：一次性单发可能丢 → 暂存目标与包体，在若干 tick 内重发，缩短僵尸窗口。
    old_host_notice: Option<Peer>,
    old_host_notice_pkt: Vec<u8>,
    old_host_notice_left: u32,
    old_host_notice_tick: u32,
    /// “被遗弃 host”自检：应到客户端≥1 且**全部已掉线**连续的 tick 数（见 `all_clients_dropped`）。
    /// 达阈值 → 上层判定自己被孤立（旧 host 未收到 Takeover 的情况），主动退位/退大厅。
    deserted_ticks: u64,
    /// R7：本 host 的稳定身份（用于暂停额度列表与自暂停）。0=未知。
    local_identity: u64,
    /// R7：当前是否已暂停（暂停期间 `try_emit` 不产帧）。
    paused: bool,
    /// R7：暂停发起者身份。
    pause_by: u64,
    /// R7：恢复倒计时剩余帧（0=未在恢复）。
    pause_resume: u16,
    /// R7：恢复后冷却剩余帧（>0 时拒绝新的暂停请求）。
    pause_cooldown: u16,
    /// R7：各参与者剩余暂停次数（懒初始化，缺省为 `pause_budget_default`）。
    pause_budget: Vec<(u64, u8)>,
    /// R7：每人默认暂停额度（房间设置；0=禁用）。
    pause_budget_default: u8,
    /// R7：暂停状态周期重播计数（每 15 帧重播一次，避免丢包）。
    pause_bcast: u16,
    /// 换主机**系统暂停**标记（`paused && pause_by == 0`）：不消耗任何人额度、恢复时不设冷却。
    pause_system: bool,
}

impl<T: Transport> HostLockstep<T> {
    /// `total_players` 含 host 自身（host 参与时）；host 不参与时 total 即 client 数。
    pub fn new(transport: T, total_players: usize, host_participates: bool) -> Self {
        let local_base = if host_participates { 1 } else { 0 };
        let expected = total_players.saturating_sub(local_base as usize);
        // 参与 client 的 player index：host 参与时从 1 起，否则从 0 起。
        let host_index: u8 = if host_participates { 0 } else { u8::MAX }; // 不参与时 host_index 无效
        let client_indices: Vec<u8> = (local_base as usize..total_players).map(|i| i as u8).collect();
        HostLockstep {
            transport,
            local_base,
            host_index,
            client_indices,
            expected,
            active: None,
            participants_orig: Vec::new(),
            recovery_uses_world_slots: false,
            client_peers: vec![None; expected],
            client_inputs: vec![InputBuffer::default(); expected],
            local_input: InputBuffer::default(),
            input_phase: None,
            next_seq: 0,
            frame_buf: VecDeque::new(),
            frame_buf_capacity: 60,
            cfgs: vec![None; expected],
            cfgs_dirty: vec![false; expected],
            final_cfgs: vec![false; expected],
            verified_cfgs: vec![false; expected],
            config_proof: None,
            shop_transition: false,
            local_cfg: None,
            config_round: 0,
            presence: vec![Presence::Online; expected],
            rejoin_pending: vec![false; expected],
            online_dirty: false,
            client_addr: vec![None; expected],
            client_identities: vec![None; expected],
            idle_ticks: vec![0; expected],
            silent_since: vec![None; expected],
            reconnect_cooldown: vec![0; expected],
            clients_ready: vec![RoomVote::default(); expected],
            room_ready_tag: None,
            clients_build_done: vec![false; expected],
            ready_packets_seen: 0,
            player_cfg_packets_seen: 0,
            snapshot: None,
            alive_tick: 0,
            superseded: false,
            superseded_by: None,
            takeover_authority: None,
            old_host_notice: None,
            old_host_notice_pkt: Vec::new(),
            old_host_notice_left: 0,
            old_host_notice_tick: 0,
            deserted_ticks: 0,
            local_identity: 0,
            paused: false,
            pause_by: 0,
            pause_resume: 0,
            pause_cooldown: 0,
            pause_budget: Vec::new(),
            pause_budget_default: PAUSE_BUDGET_DEFAULT,
            pause_bcast: 0,
            pause_system: false,
        }
    }

    /// 记下当前整场 World 快照（编码字节 + 接回 seq）。
    /// 语义：`world_bytes` 反映「已处理完 seq-1 帧」的世界状态，重连端应把它重建后**从 seq 开始继续收帧**。
    /// 因此调用方应在「World 已应用完第 seq 帧」后传下一帧号 `host.next_seq()`。
    pub fn set_snapshot(&mut self, world_bytes: Vec<u8>, seq: u64) {
        self.snapshot = Some((world_bytes, seq));
    }

    /// Enter the shop/config handoff. From the cutoff through verification,
    /// `ReconnectReq` must not publish the stale learning snapshot.
    pub fn begin_shop_transition(&mut self) {
        self.shop_transition = true;
    }

    fn recovery_deferred(&self) -> bool {
        self.shop_transition || self.config_proof.is_some()
    }

    /// Commit the verified shop state at the next combat frame. The learning
    /// snapshot can have the same sequence even when its phase or roster differs.
    pub fn commit_combat_snapshot(&mut self, world_bytes: Vec<u8>) {
        self.set_snapshot(world_bytes, self.next_seq);
        self.recovery_uses_world_slots = true;
        self.shop_transition = false;
        // 商店交接有独立的配置超时，战斗从提交后重新判活。
        self.silent_since.fill(None);
        // The first retry can now receive a snapshot even if the previous
        // request only received pause status during verification.
        self.reconnect_cooldown.fill(0);
    }

    /// 读当前快照（若有）。用于测试/断言。
    pub fn current_snapshot(&self) -> Option<&(Vec<u8>, u64)> {
        self.snapshot.as_ref()
    }

    /// 把当前整场 World 快照广播给所有 client（并本地保存），让每个端都持有最新快照、具备「host 掉线时接管」的能力。
    /// 语义同 `set_snapshot`：`world_bytes` 反映「已处理完 seq-1 帧」的世界状态，接任者应重建后从 seq 继续。
    /// 调用方应在「World 已应用完第 seq 帧」后传下一帧号 `host.next_seq()`。
    pub fn broadcast_snapshot(&mut self, world_bytes: Vec<u8>, seq: u64, your_index: u8) {
        self.snapshot = Some((world_bytes.clone(), seq));
        let pkt = Packet::Snapshot { world_bytes, seq, your_index };
        let enc = pkt.encode();
        for peer in self.client_peers.iter().flatten() {
            let _ = self.transport.send_to(&enc, peer);
        }
    }

    /// 周期性广播世界状态哈希（分歧检测）：`hash` = host 应用完 `seq` 帧后世界状态的哈希。
    /// client 推进到同 seq 时比对自身哈希，不一致即判定帧同步分歧（desync）。
    pub fn broadcast_state_hash(&mut self, seq: u64, hash: u64) {
        self.send_hash(Packet::StateHash { seq, hash });
    }

    pub fn broadcast_match_hash(&mut self, match_id: u64, seq: u64, hash: u64) {
        self.send_hash(Packet::MatchStateHash { match_id, seq, hash });
    }

    fn send_hash(&mut self, pkt: Packet) {
        let enc = pkt.encode();
        for peer in self.client_peers.iter().flatten() {
            let _ = self.transport.send_to(&enc, peer);
        }
    }

    /// 广播本局参与玩家的稳定身份（SteamID）列表给所有 client（对局开始、参与集确定后调用一次）。
    /// `ids[i]` = 参与玩家 new index i 的 SteamID。各端据此在 host 掉线时确定性选举新 host。
    pub fn broadcast_participants(&mut self, ids: &[u64]) {
        let pkt = Packet::Participants { ids: ids.to_vec() };
        let enc = pkt.encode();
        for peer in self.client_peers.iter().flatten() {
            let _ = self.transport.send_to(&enc, peer);
        }
    }

    /// host→all：广播**全量参与名单**（含离场占位 id），供各端维护 `steam_participants`。
    pub fn broadcast_participants_all(&mut self, ids: &[u64]) {
        let pkt = Packet::ParticipantsAll { ids: ids.to_vec() };
        let enc = pkt.encode();
        for peer in self.client_peers.iter().flatten() {
            let _ = self.transport.send_to(&enc, peer);
        }
    }

    /// 本局参与玩家的稳定身份（SteamID）按 new index 排列：new index 0 = host，其后按参与 client 槽位序。
    /// 供 host 广播 `Participants`（各端据此在 host 掉线时确定性选举新 host）。
    /// 身份优先取 `client_peers` 里真实连接来源的 SteamID（处理输入时记录），
    /// 而非 `client_identities`（该表来自建厅时的 session，client 加入后可能没刷新而缺 id）。
    pub fn participant_ids(&self, host_id: u64) -> Vec<u64> {
        // ⚠ 必须**按真实 player index 排序**，不能假设“host = index 0 排最前”：
        // 主机迁移后新 host 的 index 可能 ≠ 0（如原 host 掉线、新 host 原为 1），而世界索引不重排
        // ⇒ 若把 host 硬排第一，`steam_participants[i]` 就与世界 index i 错位（归队索引/“已离开”标记/下次选举全错）。
        let mut pairs: Vec<(u8, u64)> = Vec::new();
        if self.local_base > 0 {
            pairs.push((self.host_index, host_id));
        }
        for c in 0..self.expected {
            if self.is_active(c) {
                let id = match &self.client_peers[c] {
                    Some(Peer::Steam { id, .. }) => *id,
                    _ => self.client_identities[c].unwrap_or(0),
                };
                pairs.push((self.client_indices[c], id));
            }
        }
        pairs.sort_by_key(|(i, _)| *i);
        pairs.into_iter().map(|(_, id)| id).collect()
    }

    /// 迁移接管后：向所有在线 client 广播 `Takeover`（声明本端为新 host、基线 seq、更新后的参与集）。
    pub fn broadcast_takeover(&mut self, seq: u64, participants: Vec<u64>) {
        let pkt = Packet::Takeover { seq, participants };
        let enc = pkt.encode();
        for peer in self.client_peers.iter().flatten() {
            let _ = self.transport.send_to(&enc, peer);
        }
    }

    /// S2：新 host 接管时，额外向「被取缔的旧 host」单发 `Takeover`，
    /// 使其 `HostLockstep` 标记 `superseded` 并停止作为权威（防脑裂/孤儿 host 续产帧）。
    /// 因单发可能丢，会暂存并在后续 tick 重发数次（见 `poll` 尾部）。
    pub fn notify_old_host_takeover(&mut self, old_host: Peer, seq: u64, participants: Vec<u64>) {
        let pkt = Packet::Takeover { seq, participants };
        let enc = pkt.encode();
        let _ = self.transport.send_to(&enc, &old_host);
        self.old_host_notice = Some(old_host);
        self.old_host_notice_pkt = enc;
        self.old_host_notice_left = 12; // ~6s @ 每 30 tick 重发一次（促旧 host 尽快退位）
        self.old_host_notice_tick = 0;
    }

    /// S2/S4：本 host 是否已被新 host 的 `Takeover` 取缔（上层据此降级/退回主菜单）。
    pub fn is_superseded(&self) -> bool {
        self.superseded
    }

    /// R6b：被取缔时，发来 `Takeover` 的端（通常即新 host 的 peer）；未记录则为 `None`。
    pub fn superseded_by(&self) -> Option<Peer> {
        self.superseded_by
    }

    /// Refresh/revoke before receiving. Steam callers must use SDK lobby owner
    /// AND the established game participant set; mere lobby membership is insufficient.
    /// Default is None. Authorization does not itself retire the host or trust a seq.
    pub fn set_takeover_authority(&mut self, successor: Option<Peer>) {
        self.takeover_authority = successor.filter(|p| !same_peer(*p, self.transport.local()));
    }

    /// R7：登记本 host 稳定身份（用于暂停额度列表与自暂停）。
    pub fn set_local_identity(&mut self, id: u64) {
        self.local_identity = id;
    }

    /// R7：设置每人默认暂停额度（房间设置；0=禁用）。host 开局时用 `match_cfg.pause_budget` 设置。
    pub fn set_pause_budget_default(&mut self, n: u8) {
        self.pause_budget_default = n;
    }

    /// 仅在统一帧接管时调用。沿用原房主已下发的玩家暂停和额度，不重发请求、
    /// 不重复扣次数。PauseState 没有记录恢复后的冷却时间。
    pub fn inherit_unified_pause(&mut self, view: PauseView, budget: u8) -> bool {
        if self.input_phase.is_none() || self.paused || !self.pause_budget.is_empty() {
            return false;
        }
        // 还没有发生过暂停时，客户端可能一直没有收到 PauseState。
        if view == PauseView::default() {
            self.pause_budget_default = budget;
            return true;
        }
        let roster = self.participant_ids(self.local_identity);
        if view.present != 0 || view.total != 0
            || view.remaining.len() != roster.len()
            || view.remaining.iter().enumerate().any(|(i, &(id, left))| {
                id == 0 || !roster.contains(&id) || left > budget
                    || view.remaining[..i].iter().any(|p| p.0 == id)
            })
            || view.resume_in > RESUME_COUNTDOWN_TICKS
            || (!view.paused && (view.by != 0 || view.resume_in != 0))
            || (view.paused && !view.remaining.iter().any(|&(id, left)| id == view.by && left < budget))
        {
            return false;
        }
        self.pause_budget_default = budget;
        self.pause_budget = view.remaining;
        self.paused = view.paused;
        self.pause_by = view.by;
        self.pause_resume = view.resume_in;
        true
    }

    /// R7：某参与者的剩余暂停次数（未登记则默认额度）。
    pub fn pause_budget_of(&self, id: u64) -> u8 {
        self.pause_budget
            .iter()
            .find(|(i, _)| *i == id)
            .map(|(_, b)| *b)
            .unwrap_or(self.pause_budget_default)
    }

    fn dec_pause_budget(&mut self, id: u64) {
        if let Some(e) = self.pause_budget.iter_mut().find(|(i, _)| *i == id) {
            e.1 = e.1.saturating_sub(1);
        } else {
            self.pause_budget.push((id, self.pause_budget_default.saturating_sub(1)));
        }
    }

    /// R7：当前是否暂停（暂停期间 `try_emit` 不产帧）。
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// R7：当前暂停状态视图（供 host 广播 / UI 显示）。
    pub fn pause_view(&self) -> PauseView {
        let mut remaining: Vec<(u64, u8)> = Vec::new();
        for id in self.client_identities.iter().flatten() {
            remaining.push((*id, self.pause_budget_of(*id)));
        }
        if self.local_identity != 0 && !remaining.iter().any(|(i, _)| *i == self.local_identity) {
            remaining.push((self.local_identity, self.pause_budget_of(self.local_identity)));
        }
        PauseView {
            paused: self.paused,
            by: self.pause_by,
            resume_in: self.pause_resume,
            remaining,
            // 就绪度只在系统暂停（换主机）时有意义；其它时候置 0 以免误导。
            present: if self.paused && self.pause_by == 0 { self.handover_readiness().0 } else { 0 },
            total: if self.paused && self.pause_by == 0 { self.handover_readiness().1 } else { 0 },
        }
    }

    /// 换主机系统暂停期间的“就绪度”：`(已联系上的玩家数, 应到玩家数)`，两者**均含 host 自己**。
    /// “已联系上” = 该 client 槽位既没被丢弃、又有 peer（说明接管后它已经向我们发过包）。
    /// 注：不能用 `present_clients_count()` —— `mark_dropped` 会塞入默认
    /// 输入，掉线者也会计为“在场”（这正是日志里暂停期间一直是 `present=2` 的原因）。
    pub fn handover_readiness(&self) -> (u8, u8) {
        let (mut ready, mut total) = (1u8, 1u8); // host 自己
        for c in 0..self.expected {
            if !self.is_active(c) {
                continue;
            }
            total = total.saturating_add(1);
            if !self.shop_inactive(c) && self.client_peers[c].is_some() {
                ready = ready.saturating_add(1);
            }
        }
        (ready, total)
    }

    /// 换主机**系统暂停**：由新宿主在接管瞬间调用。
    /// - **不**消耗任何人的暂停额度，也**不**进冷却（它不属于任何玩家）；
    /// - 用 `by == 0` 作哨兵（玩家暂停必须 `by != 0`，见 `request_pause`），两端据此区分文案/规则；
    /// - 幂等：若已处于系统暂停，只重播一次状态，不重置任何计数。
    pub fn request_handover_pause(&mut self) {
        self.silent_since.fill(None);
        if self.paused && self.pause_by == 0 {
            self.pause_bcast = 0;
            self.broadcast_pause_state();
            return;
        }
        self.paused = true;
        self.pause_by = 0;
        self.pause_resume = 0; // 取消可能存在的“恢复倒计时”
        self.pause_cooldown = 0;
        self.pause_system = true;
        self.pause_bcast = 0;
        self.broadcast_pause_state();
    }

    /// 本端当前是否处于换主机系统暂停（`paused && by == 0`）。
    pub fn is_handover_paused(&self) -> bool {
        self.paused && self.pause_by == 0
    }

    /// R7：请求暂停（`by`=发起者身份）。被暂停中/冷却中/额度用尽时拒绝并返回 false。
    pub fn request_pause(&mut self, by: u64) -> bool {
        if self.paused || self.pause_cooldown > 0 || by == 0 {
            return false;
        }
        if self.pause_budget_of(by) == 0 {
            return false;
        }
        self.dec_pause_budget(by);
        self.paused = true;
        self.pause_by = by;
        self.pause_resume = 0;
        self.pause_system = false; // 玩家暂停
        self.pause_bcast = 0;
        self.broadcast_pause_state();
        true
    }

    /// R7：请求恢复（任何人都可）。已不在暂停/已在倒计时中时拒绝并返回 false。
    pub fn request_resume(&mut self) -> bool {
        if !self.paused || self.pause_resume > 0 {
            return false;
        }
        self.pause_resume = RESUME_COUNTDOWN_TICKS;
        self.broadcast_pause_state();
        true
    }

    /// R7：每帧推进暂停状态机（倒计时/冷却/周期重播）。host 主循环每 update 调一次。
    pub fn tick_pause(&mut self) {
        if self.pause_cooldown > 0 {
            self.pause_cooldown -= 1;
        }
        self.pause_bcast = self.pause_bcast.wrapping_add(1);
        if !self.paused {
            return;
        }
        if self.pause_resume > 0 {
            self.pause_resume -= 1;
            if self.pause_resume == 0 {
                self.paused = false;
                self.pause_by = 0;
                // 统一帧只限制每人次数和恢复倒计时。额外的冷却仅适用于旧流程的玩家暂停。
                if !self.pause_system && self.input_phase.is_none() {
                    self.pause_cooldown = PAUSE_COOLDOWN_TICKS;
                }
                self.pause_system = false;
            }
            self.broadcast_pause_state();
        } else if self.pause_bcast % 15 == 0 {
            // 暂停中（无倒计时）：周期重播状态，避免初始广播丢失导致 client 不知道被暂停。
            self.broadcast_pause_state();
        }
    }

    fn pause_packet(&self) -> Packet {
        let v = self.pause_view();
        Packet::PauseState {
            paused: v.paused,
            by: v.by,
            resume_in: v.resume_in,
            present: v.present,
            total: v.total,
            remaining: v.remaining,
        }
    }

    /// R7：向所有已知 client 广播当前暂停状态（连发 3 拍增强投递可靠性）。
    fn broadcast_pause_state(&mut self) {
        let enc = self.pause_packet().encode();
        for _ in 0..3 {
            for peer in self.client_peers.iter().flatten() {
                let _ = self.transport.send_to(&enc, peer);
            }
        }
    }

    /// 主机迁移接管：把「原 client lockstep」转换为「新 host lockstep」。
    /// - `client`：本端（新 host）在原对局中的 client lockstep（提供 transport + 缓存快照）。
    /// - `my_index`：本端（新 host）在原对局中的 player index（通常非 0）。
    /// - `total_players`：世界玩家总数（含掉线的原 host）。
    /// - `other_indices`：其余参与端（含掉线的原 host player 0）的 player index，长度应 = total_players - 1。
    /// - `peers`：与 `other_indices` 一一对应的 peer（掉线端给 None）。
    /// - `dropped`：与 `other_indices` 对应的掉线标记（原 host 那槽为 true，输入用默认占位）。
    /// - `identities`：与 `other_indices` 对应的稳定身份。
    /// - `fallback_snapshot`：本端（新 host）没有缓存的 host 快照时（如原 host 在首个 `SNAPSHOT_EVERY` 周期前掉线、
    ///   从未广播过快照）用的接管基线——调用方应传「本端已回放的最新 World 字节 + 当前期望帧 seq」。
    ///   这样即便没有任何缓存快照，新 host 仍能正常广播 Takeover + 快照接管，避免「零 host」（S7）。
    ///
    /// 新 host 优先从 client 缓存的快照续打（next_seq = 快照 seq）；无缓存快照时退回 `fallback_snapshot`，
    /// 并已把掉线端占位。调用方应保证各参数长度一致且符合总人数。
    #[allow(clippy::too_many_arguments)]
    pub fn takeover(
        client: ClientLockstep<T>,
        my_index: u8,
        total_players: usize,
        other_indices: Vec<u8>,
        peers: Vec<Option<Peer>>,
        dropped: Vec<bool>,
        identities: Vec<Option<u64>>,
        fallback_snapshot: Option<(Vec<u8>, u64)>,
    ) -> Self {
        // 优先用 host 周期广播缓存的快照；没有则退回调用方提供的本端基线。
        // 若两者都有，取 **seq 更新** 的一份：低频/无周期广播时，本端自己的 World 可能反而更新，
        // 用 max 可避免接管时无谓地回滚到旧快照（旧逻辑无条件优先 cached）。
        let snapshot = newer_snapshot(client.cached_snapshot(), fallback_snapshot);
        let round = client.config_round;
        let transport = client.into_transport();
        let mut host = HostLockstep::new(transport, total_players, true); // host 参与（占 my_index）
        host.set_config_round(round);
        host.host_index = my_index;
        host.client_indices = other_indices;
        host.client_peers = peers;
        host.client_addr = host.client_peers.clone();
        host.presence = dropped.into_iter().map(|away| if away { Presence::Away } else { Presence::Online }).collect();
        host.client_identities = identities;
        // 掉线的端（如原 host player 0）用默认输入占位，否则产帧会缺输入卡住。
        for c in 0..host.expected {
            if host.presence[c] == Presence::Away {
                host.client_inputs[c].push(default_input_bytes());
            }
        }
        if let Some((wb, seq)) = snapshot {
            host.next_seq = seq;
            host.snapshot = Some((wb, seq));
        }
        host
    }

    /// 累计一帧推进（host 每产一帧调用一次，供上层做超时判活）。
    pub fn bump_alive(&mut self) {
        self.alive_tick += 1;
    }

    /// 广播「全体就绪→进入配置」给所有 client（供房间阶段 host 通知 client 进配置菜单）。
    pub fn broadcast_start_config(&mut self) {
        let pkt = Packet::StartConfig { seq: self.next_seq };
        let enc = pkt.encode();
        // 连发 3 拍增强投递可靠性（Steam P2P 曾实测丢过的小包重发即达）。
        for _ in 0..3 {
            for peer in self.client_peers.iter().flatten() {
                let _ = self.transport.send_to(&enc, peer);
            }
        }
    }

    /// 广播房间「实时就绪状态快照」给所有 client，使其显示所有成员的就绪状态（多人一致界面）。
    /// `host_ready` = host 自身（槽 0）当前是否就绪。
    /// `manual_ms` = host「不满员手动倒计时」的剩余毫秒（host 按回车确认后随心跳下发；0=无手动倒计时）。
    pub fn broadcast_roster_ready(&mut self, host_ready: bool, manual_ms: u16) {
        let mut entries: Vec<(u8, bool)> = Vec::with_capacity(self.expected + 1);
        if self.local_base > 0 {
            entries.push((0, host_ready));
        }
        for (c, r) in self.clients_ready.iter().enumerate() {
            entries.push(((c + self.local_base as usize) as u8, r.active()));
        }
        if entries.is_empty() {
            return;
        }
        let pkt = Packet::RosterReady { entries, manual_ms };
        let enc = pkt.encode();
        for peer in self.client_peers.iter().flatten() {
            let _ = self.transport.send_to(&enc, peer);
        }
    }

    /// 某 client（完整的玩家序号）当前是否已就绪（可撤销）。
    pub fn client_ready(&self, client_seq: u8) -> bool {
        self.slot_of(client_seq).is_some_and(|c| self.clients_ready[c].active())
    }

    /// 所有【参与本局】的 client 是否都已就绪（不含 host 自身；host 自身的就绪由调用方另管）。
    /// 未参与的 vacant 槽位不要求。
    pub fn all_clients_ready(&self) -> bool {
        (0..self.expected).all(|c| !self.is_active(c) || self.clients_ready[c].active())
    }

    /// 某 client（完整的玩家序号）当前是否已配好技能/配置（开局配置阶段）。
    pub fn client_build_done(&self, client_seq: u8) -> bool {
        self.slot_of(client_seq).map(|c| self.clients_build_done[c]).unwrap_or(false)
    }

    /// 所有【参与本局】的 client 是否都已配好技能/配置（不含 host 自身；host 自身是否配好由调用方另管）。
    pub fn all_clients_build_done(&self) -> bool {
        (0..self.expected).all(|c| !self.is_active(c) || self.clients_build_done[c])
    }

    /// 已配好技能/配置（收到 RoomState.build_done=true）的 client 数。
    pub fn build_done_clients_count(&self) -> usize {
        self.clients_build_done.iter().filter(|b| **b).count()
    }

    /// 重置所有 client 的「配好」标志为 false（进入开局配置阶段时调用，重新收集各端 build_done）。
    pub fn reset_clients_build_done(&mut self) {
        for b in self.clients_build_done.iter_mut() {
            *b = false;
        }
    }

    /// 已上行过输入（在场信号）的 client 数。
    pub fn present_clients_count(&self) -> usize {
        self.client_inputs.iter().filter(|input| input.has_pending()).count()
    }

    /// 各 client 槽位当前是否在场（有输入），返回长度=expected 的掩码。供开启一局前 `set_participants` 用。
    pub fn present_mask(&self) -> Vec<bool> {
        self.client_inputs.iter().map(InputBuffer::has_pending).collect()
    }

    /// 已就绪（收到 PlayerReady(true)）的 client 数。
    pub fn ready_clients_count(&self) -> usize {
        self.clients_ready.iter().filter(|r| r.active()).count()
    }

    /// 已建立连接（记录到 client_peers）的 client 数。
    pub fn connected_clients_count(&self) -> usize {
        self.client_peers.iter().filter(|p| p.is_some()).count()
    }

    /// 期望的 client 总数（= 玩家总数减去 host 本地占位，若有参与）。
    pub fn expected_clients(&self) -> usize {
        self.expected
    }

    /// 某 client 槽位（下标）是否参与本局对局（`active=None` 时全部参与）。
    fn is_active(&self, c: usize) -> bool {
        match &self.active {
            None => true,
            Some(v) => v.get(c).copied().unwrap_or(false),
        }
    }

    /// 反查某 player index 对应的 client 槽位（下标）。无则 None。
    fn slot_of(&self, player_index: u8) -> Option<usize> {
        self.client_indices.iter().position(|&x| x == player_index)
    }

    /// 参与玩家【原 index → 本局 new index】：new = 在 `participants_orig` 中的位置；未设参与集时退化为 identity。
    fn orig_to_new(&self, orig: u8) -> u8 {
        if self.participants_orig.is_empty() {
            orig // 未设参与集（满员/局域网）：new = orig
        } else {
            self.participants_orig.iter().position(|&x| x == orig).unwrap() as u8
        }
    }

    /// 设置本局参与对局的 client 槽位集合（“人不满也启动”：只让实际就绪者参与，其余 vacant 槽位排除），
    /// 并据此算出参与玩家【原 player index】有序列表（host=0 恒在首，其余按参与 client 槽升序）。
    /// 长度必须严格等于 `expected`，否则不生效并返回 false。调用时机：host 判定“可开局”时（进配置/开战前）。
    pub fn set_participants(&mut self, active: &[bool]) -> bool {
        if active.len() != self.expected {
            return false;
        }
        self.room_ready_tag = None;
        self.active = Some(active.to_vec());
        // 参与玩家原 index：host 本地 index 在首 + 参与 client 的 player index（槽序升序）。
        let mut orig: Vec<u8> = Vec::with_capacity(self.expected + self.local_base as usize);
        if self.local_base > 0 {
            orig.push(self.host_index);
        }
        for (c, &on) in active.iter().enumerate() {
            if on {
                orig.push(self.client_indices[c]);
            }
        }
        self.participants_orig = orig;
        true
    }

    /// 本局参与玩家总数（host + 参与 client 数）。
    pub fn participants_count(&self) -> usize {
        if self.participants_orig.is_empty() {
            // 未设参与集前：默认全 expected + host。
            self.expected + self.local_base as usize
        } else {
            self.participants_orig.len()
        }
    }

    /// 累计收到过的 `PlayerReady` 包总数（诊断：区分“包没到”与“到了但值是 false”）。
    pub fn ready_packets_seen(&self) -> u64 {
        self.ready_packets_seen
    }

    /// 用可信会话表完整替换 client 槽位身份；缺少的尾部槽位清空，0 视为未知。
    /// Steam 的所有索引请求及重连必须匹配实际 SteamID。改变绑定时清理旧玩家缓存并撤销迁移授权。
    pub fn set_client_identities(&mut self, identities: &[Option<u64>]) {
        for i in 0..self.expected {
            let new = identities.get(i).copied().flatten().filter(|id| *id != 0);
            if self.client_identities[i] != new {
                self.takeover_authority = None;
                // Reassigned slots must not inherit the previous player's data
                // or keep authorizing its old endpoint after a roster refresh.
                self.client_peers[i] = None;
                self.client_addr[i] = None;
                self.client_inputs[i] = InputBuffer::default();
                self.cfgs[i] = None;
                self.cfgs_dirty[i] = false;
                self.clients_ready[i] = RoomVote::default();
                self.clients_build_done[i] = false;
                self.idle_ticks[i] = 0;
                self.silent_since[i] = None;
                self.reconnect_cooldown[i] = 0;
                self.presence[i] = Presence::Online;
                self.rejoin_pending[i] = false;
                self.online_dirty = true;
            }
            self.client_identities[i] = new;
        }
    }

    fn sender_slot(&self, from: Peer, identity: u64) -> Option<usize> {
        let c = match from {
            Peer::Steam { id, .. } => {
                if id == 0 || (identity != 0 && identity != id) { return None; }
                // Steam identities are authenticated by Transport, but the slot
                // assignment must come from the trusted session, not the packet.
                if self.client_identities.iter().filter(|v| **v == Some(id)).count() != 1 { return None; }
                self.client_identities.iter().position(|v| *v == Some(id))?
            }
            Peer::Udp(_) => {
                let c = self.client_addr.iter().position(|p| p.is_some_and(|p| same_peer(p, from)))?;
                if identity != 0 && self.client_identities[c].is_some_and(|known| known != identity) { return None; }
                c
            }
        };
        Some(c)
    }

    fn authorize_index(&mut self, index: u8, from: Peer) -> bool {
        let Some(c) = self.slot_of(index) else { return false; };
        let valid = match from {
            Peer::Steam { .. } => self.sender_slot(from, 0) == Some(c),
            Peer::Udp(_) => {
                // Legacy LAN bootstrap: pin the first endpoint, then refuse
                // replacement. Steam NEVER uses this unauthenticated fallback.
                self.client_addr[c].is_none_or(|p| same_peer(p, from))
            }
        };
        if valid { self.client_addr[c] = Some(from); }
        valid
    }

    /// 把某 client 标记为掉线：之后用“默认输入”占位（玩家原地不动），不再要求其真实输入，其余端照常推进。
    pub fn mark_dropped(&mut self, client_seq: u8) {
        if let Some(c) = self.slot_of(client_seq) {
            self.disconnect(c, Presence::Away);
        }
    }

    fn disconnect(&mut self, c: usize, reason: Presence) {
        if self.room_ready_tag.is_some() {
            self.clients_ready[c].update(false, true);
        }
        self.presence[c] = reason;
        self.rejoin_pending[c] = false;
        self.client_inputs[c] = InputBuffer::default();
        self.client_inputs[c].push(default_input_bytes());
        self.client_peers[c] = None; // 不再向它广播
        self.online_dirty = true;
    }

    /// 重连：把某 client 从掉线恢复为活跃，并清掉默认占位（下次它发输入时 host 会重新记 peer、继续推进）。
    /// True while an authenticated client is waiting for a recovery baseline.
    pub fn is_rejoin_pending(&self, client_seq: u8) -> bool {
        self.slot_of(client_seq).is_some_and(|c| self.rejoin_pending[c])
    }

    pub fn unmark_dropped(&mut self, client_seq: u8) {
        if let Some(c) = self.slot_of(client_seq) {
            self.presence[c] = Presence::Online;
            self.rejoin_pending[c] = false;
            self.idle_ticks[c] = 0;
            self.silent_since[c] = None;
            self.client_inputs[c] = InputBuffer::default(); // 等重连端重新上行
            self.online_dirty = true;
        }
    }

    /// 当前"在线"参与玩家身份（按 new index 排列；排除已掉线/主动离开者）。
    /// 供 host 广播**统一在线集**：各端据此标"已离开"，迁移时据此选举。
    pub fn online_ids(&self, host_id: u64) -> Vec<u64> {
        // 同 `participant_ids`：按真实 player index 排序（迁移后 host 的 index 可能 ≠ 0）。
        let mut pairs: Vec<(u8, u64)> = Vec::new();
        if self.local_base > 0 {
            pairs.push((self.host_index, host_id));
        }
        for c in 0..self.expected {
            if self.is_active(c) && !self.shop_inactive(c) {
                let id = match &self.client_peers[c] {
                    Some(Peer::Steam { id, .. }) => *id,
                    _ => self.client_identities[c].unwrap_or(0),
                };
                pairs.push((self.client_indices[c], id));
            }
        }
        pairs.sort_by_key(|(i, _)| *i);
        pairs.into_iter().map(|(_, id)| id).collect()
    }

    /// 取走每个参与者最新的配置更新，以对局索引标记。
    pub fn drain_new_cfgs(&mut self) -> Vec<(u8, Vec<u8>)> {
        self.drain_cfg_updates(false)
    }

    /// 首轮商店仍使用房间槽位，直到收到最终配置后才重建对局档案。
    pub fn drain_new_room_cfgs(&mut self) -> Vec<(u8, Vec<u8>)> {
        self.drain_cfg_updates(true)
    }

    fn drain_cfg_updates(&mut self, use_room_slots: bool) -> Vec<(u8, Vec<u8>)> {
        let mut out = Vec::new();
        for c in 0..self.expected {
            if !std::mem::take(&mut self.cfgs_dirty[c]) || !self.is_active(c) {
                continue;
            }
            if let Some(b) = &self.cfgs[c] {
                let slot = self.client_indices[c];
                let index = if use_room_slots { slot } else { self.orig_to_new(slot) };
                out.push((index, b.clone()));
            }
        }
        out
    }

    /// 在线集是否自上次取用后发生变化（离开/掉线/重连）→ 上层据此重新广播。
    pub fn take_online_dirty(&mut self) -> bool {
        std::mem::take(&mut self.online_dirty)
    }

    /// 强制置位“在线集已变”，让上层尽快重播一次（如配置同步广播全量后）。
    pub fn mark_online_dirty(&mut self) {
        self.online_dirty = true;
    }

    /// host→all：广播主动离场（房主自己离开前调用，best-effort）。
    pub fn broadcast_leave(&mut self, identity: u64) {
        let enc = Packet::Leave { identity }.encode();
        for peer in self.client_peers.iter().flatten() {
            let _ = self.transport.send_to(&enc, peer);
        }
    }

    /// Steam 学习和战斗均在收包后检查。即使没有消费输入，旧心跳也会过期。
    pub fn auto_drop_silent(&mut self, now: f64, timeout_secs: f64) -> Vec<u8> {
        if self.is_handover_paused() || self.recovery_deferred() {
            return Vec::new();
        }
        let mut dropped = Vec::new();
        for c in 0..self.expected {
            if !self.is_active(c) || self.shop_inactive(c) {
                self.silent_since[c] = None;
                continue;
            }
            let since = *self.silent_since[c].get_or_insert(now);
            if now - since >= timeout_secs {
                let index = self.client_indices[c];
                self.disconnect(c, Presence::Silent { first_unsent: self.next_seq });
                dropped.push(index);
            }
        }
        dropped
    }

    // Called only after authorize_index. The first normal input may itself be
    // a purchase or cast, so restore the slot *before* submitting that input.
    fn resume_silent_input(&mut self, c: usize, phase: InputPhase, from: Peer, bytes: &[u8]) -> bool {
        let Presence::Silent { first_unsent } = self.presence[c] else { return false };
        if !matches!(from, Peer::Steam { .. }) || self.rejoin_pending[c]
            || self.recovery_deferred() || self.is_handover_paused()
        {
            return false;
        }
        let current = match (phase, Action::decode(bytes)) {
            (InputPhase::Finished, _) => false,
            (_, Some(Action::Idle)) => true,
            (InputPhase::Shop(current), Some(Action::Shop { round, .. }))
            | (InputPhase::Battle(current), Some(Action::Battle { round, .. })) => current == round,
            _ => false,
        };
        if !current { return false; }

        // While the peer was silent we deliberately stopped broadcasting to it.
        // Send only that contiguous suffix, before the next tick can evict it.
        // A longer gap still needs ReconnectReq and a fresh baseline.
        let Some(missing) = self.next_seq.checked_sub(first_unsent) else { return false };
        if missing > self.frame_buf.len() as u64 { return false; }
        for (seq, entries) in self.frame_buf.iter().skip(self.frame_buf.len() - missing as usize) {
            let frame = Packet::Frame { seq: *seq, entries: entries.clone() };
            let _ = self.transport.send_to(&frame.encode(), &from);
        }
        self.unmark_dropped(self.client_indices[c]);
        // A pause may have ended without advancing the frame counter.
        let _ = self.transport.send_to(&self.pause_packet().encode(), &from);
        true
    }

    /// 自动化掉线：任何一个未掉线 client 连续空闲 `threshold` 帧即标记为掉线（此后用默认输入占位、不再卡全队）。
    /// 返回本次新标记为掉线的 client 序号列表。
    ///
    /// **F1：换主机“系统暂停”期间（`paused && by == 0`）一律不判空闲**（直接返回空）。
    /// 为什么：系统暂停的语义就是“接管后等还没回来的端”，而迁移中的端**本就不发上行**——
    /// 此时它的静默是预期的；若照常计数，新宿主会把它当成“已离开”而掉掉（真机 2026-10-16 坐实：
    /// 新宿主在 handover 暂停中 `AUTO-DROP` 了正在迁移的那端 → 对端“无法操作 + 被标已离开”）。
    /// 放在函数内部而不是调用点，是为了保证各个调用点（学习期/对局期/局域网）都不会遗漏。
    pub fn auto_drop_idle(&mut self, threshold: u32) -> Vec<u8> {
        if self.paused && self.pause_by == 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        for c in 0..self.expected {
            if !self.shop_inactive(c) && self.idle_ticks[c] >= threshold {
                let idx = self.client_indices[c];
                self.mark_dropped(idx);
                out.push(idx);
            }
        }
        out
    }

    /// 交给 host 自身的玩家配置（学习阶段结束后设定）。
    pub fn set_local_cfg(&mut self, enc: Vec<u8>) {
        self.local_cfg = Some(enc);
    }

    pub fn set_config_round(&mut self, round: u32) {
        if self.config_round != round {
            self.reset_cfgs();
            // 离线者的购买只保留到当轮提交。下一轮必须从已结算的档案补齐，
            // 否则旧 PlayerConfig 会把参与奖等结算收益覆盖掉。
            self.cfgs.fill(None);
            self.cfgs_dirty.fill(false);
            self.config_round = round;
        }
    }

    /// 收 client 上报的配置（`PlayerCfg`），按来源去重保存最新。
    pub fn poll_cfg(&mut self, rcv: &mut [u8]) {
        self.receive_inbox(rcv, false, None);
    }

    /// 轮次边界只丢弃在途旧配置，其余消息仍经过统一分派（尤其 Leave/Takeover）。
    /// 不驱动 poll 的 tick/冷却计数；正常心跳和控制事件不能因清配置而丢失。
    pub fn drain_cfg(&mut self) {
        let mut buf = vec![0u8; 256 * 1024];
        self.receive_inbox(&mut buf, true, None);
    }

    /// 是否已收齐所有【参与本局】的端（host 自身 + 参与 client）的配置（未参与的 vacant 槽位不要求）。
    ///
    /// **掉线的 client 不要求 cfg**：其角色保持掉线前的技能配置，不会再来上报。
    /// 这在「主机迁移」后尤其关键——接管时旧 host 已掉线，若仍等它的 cfg，下一回合的
    /// `HostGather` 会永远卡住（2026-10-08 真机发现：迁移后 `settle_round` → `round 2 HostGather` 一直 waiting）。
    fn shop_inactive(&self, c: usize) -> bool {
        self.presence[c] != Presence::Online || self.rejoin_pending[c]
    }

    pub fn all_cfgs(&self) -> bool {
        if self.local_base > 0 && self.local_cfg.is_none() {
            return false;
        }
        (0..self.expected).all(|c| !self.is_active(c) || self.shop_inactive(c) || self.cfgs[c].is_some())
    }

    pub fn all_final_cfgs(&self) -> bool {
        self.all_cfgs() && self.all_shop_peers(&self.final_cfgs)
    }

    pub fn all_cfgs_verified(&self) -> bool {
        self.config_proof.is_some() && self.all_shop_peers(&self.verified_cfgs)
    }

    fn all_shop_peers(&self, completed: &[bool]) -> bool {
        completed.iter().enumerate().all(|(c, done)| *done || !self.is_active(c) || self.shop_inactive(c))
    }

    /// At the bounded Steam cutoff, exclude peers which did not finish this barrier.
    pub fn drop_shop_waiters(&mut self, verifying: bool) -> Vec<u8> {
        let completed = if verifying { &self.verified_cfgs } else { &self.final_cfgs };
        let slots: Vec<_> = completed.iter().enumerate()
            .filter(|(c, done)| !**done && self.is_active(*c) && !self.shop_inactive(*c))
            .map(|(c, _)| self.client_indices[c]).collect();
        for &slot in &slots {
            self.mark_dropped(slot);
        }
        slots
    }

    /// 合并所有【参与本局】端配置：`(player_index, bytes)`（host=0 在前，参与 client 随后），收齐才 Some。
    pub fn collect_cfgs(&self) -> Option<Vec<(u8, Vec<u8>)>> {
        if !self.all_cfgs() {
            return None;
        }
        let mut out: Vec<(u8, Vec<u8>)> = Vec::new();
        if self.local_base > 0 {
            if let Some(c) = &self.local_cfg {
                out.push((self.orig_to_new(self.host_index), c.clone()));
            }
        }
        for c in 0..self.expected {
            if self.is_active(c) {
                if let Some(b) = &self.cfgs[c] {
                    let orig = self.client_indices[c];
                    let new = self.orig_to_new(orig);
                    out.push((new, b.clone()));
                }
            }
        }
        out.sort_by_key(|(i, _)| *i);
        Some(out)
    }

    /// 广播 `PlayerCfgAll`（所有端完整配置 + 本局参与玩家原 index 列表）给所有 client。
    pub fn config_participant_slots(&self) -> Vec<u8> {
        if self.participants_orig.is_empty() {
            (0..(self.expected + self.local_base as usize)).map(|i| i as u8).collect()
        } else {
            self.participants_orig.clone()
        }
    }

    pub fn broadcast_cfgs(&mut self, entries: &[(u8, Vec<u8>)]) {
        self.send_cfg_all(&self.encode_cfg_all(entries));
    }

    pub fn broadcast_final_cfgs(&mut self, entries: &[(u8, Vec<u8>)]) {
        self.verified_cfgs.fill(false);
        let bytes = self.encode_cfg_all(entries);
        self.send_cfg_all(&bytes);
        self.config_proof = Some((game_core::world_ser::state_hash_bytes(&bytes), bytes));
    }

    pub fn resend_unverified_cfgs(&mut self) {
        let Some((_, bytes)) = &self.config_proof else { return; };
        for (c, peer) in self.client_peers.iter().enumerate() {
            if !self.verified_cfgs[c] && !self.shop_inactive(c) && self.is_active(c) {
                if let Some(peer) = peer {
                    let _ = self.transport.send_to(bytes, peer);
                }
            }
        }
    }

    fn encode_cfg_all(&self, entries: &[(u8, Vec<u8>)]) -> Vec<u8> {
        Packet::PlayerCfgAll {
            round: self.config_round,
            entries: entries.to_vec(),
            participants: self.config_participant_slots(),
        }.encode()
    }

    fn send_cfg_all(&mut self, bytes: &[u8]) {
        for peer in self.client_peers.iter().flatten() {
            let _ = self.transport.send_to(bytes, peer);
        }
    }

    /// 清空已收集的配置（本局同步完成后调用，供下一局复用）。
    pub fn reset_cfgs(&mut self) {
        // 只清**未掉线**端的 cfg：
        // - 活跃端会在配置同步（ClientWait）里**重发**，清了无妨；
        // - 掉线端（如学习期离开者）**无法重发** → 必须保留最后一次 cfg，否则配置同步会把它当默认
        //   （这就是“学习期买过技能、退出再归队丢技能”的根因）。
        for c in 0..self.expected {
            if !self.shop_inactive(c) {
                self.cfgs[c] = None;
            }
        }
        self.local_cfg = None;
        self.final_cfgs.fill(false);
        self.verified_cfgs.fill(false);
        self.config_proof = None;
    }

    /// host 自身（player 0）的配置是否已就绪（host 按 Space 开始后即置）。
    pub fn local_cfg_ready(&self) -> bool {
        self.local_base == 0 || self.local_cfg.is_some()
    }

    /// 某一 client 槽位的配置是否已收到（即该 client 已就绪上报）。`client_seq` 是完整玩家序号。
    pub fn client_cfg_ready(&self, client_seq: u8) -> bool {
        self.slot_of(client_seq).map(|c| self.cfgs[c].is_some()).unwrap_or(false)
    }

    /// 诊断：累计被 `poll`/`poll_cfg` 处理并记进 `cfgs` 的 PlayerCfg 包数（用于判断 PlayerCfg 是否真的到达并解码）。
    pub fn player_cfg_packets_seen(&self) -> u64 {
        self.player_cfg_packets_seen
    }

    /// 已就绪的玩家数（含 host 自身，若参与）。供 host 开局界面显示“已就绪 X / 总 N”。
    pub fn cfg_ready_count(&self) -> usize {
        let mut n = 0;
        if self.local_cfg_ready() {
            n += 1;
        }
        n += self.cfgs.iter().filter(|c| c.is_some()).count();
        n
    }

    /// 交给 host 自身的本地输入（参与对局时）。`None` 表示本 tick 不提供。
    pub fn set_local_input(&mut self, enc: Option<Vec<u8>>) {
        if let Some(bytes) = enc {
            self.local_input.submit(self.input_phase, bytes);
        } else {
            self.local_input.latest = None;
        }
    }

    /// Called when starting a new round. Keep connections and frame history;
    /// the new World must start with fresh actions and movement.
    pub fn reset_round_inputs(&mut self) {
        self.local_input = InputBuffer::default();
        for input in &mut self.client_inputs {
            *input = InputBuffer::default();
        }
    }

    /// host 是否已见过所有【参与本局】的 client 的输入至少一次（未参与的 vacant 槽位不要求）。
    pub fn saw_all_clients(&self) -> bool {
        (0..self.expected).all(|c| !self.is_active(c) || self.client_inputs[c].has_pending())
    }

    /// 统一处理配置、心跳、输入、补帧和控制消息，然后驱动一次 host tick 计数。
    pub fn poll(&mut self, rcv: &mut [u8]) {
        self.poll_inbox(rcv, None);
    }

    /// Only before participant selection. Clear stale votes even if no packet
    /// arrived this tick, then filter queued and subsequent votes in the same inbox.
    pub fn poll_ready_room(&mut self, rcv: &mut [u8], rules: &str) {
        self.poll_ready_room_at(rcv, rules, std::time::Instant::now());
    }

    /// Use a monotonic clock only in the room. Expiry revokes the vote, not the
    /// seat, transport or gameplay input. A new heartbeat cannot revive a timer.
    pub fn poll_ready_room_at(&mut self, rcv: &mut [u8], rules: &str, now: std::time::Instant) {
        let tag = room_ready_tag(rules);
        if self.room_ready_tag != Some(tag) {
            self.clients_ready.fill(RoomVote::default());
            self.room_ready_tag = Some(tag);
        }
        for vote in &mut self.clients_ready {
            vote.begin_poll(now);
        }
        self.poll(rcv);
        for vote in &mut self.clients_ready {
            if vote.ready {
                vote.last_ready.get_or_insert(now);
            }
        }
    }

    /// Supply the game state at `next_seq()` on demand so a reconnecting
    /// client can start with the live frame stream or at the frozen baseline.
    pub fn poll_with_recovery_snapshot(&mut self, rcv: &mut [u8], mut snapshot: impl FnMut() -> Vec<u8>) {
        self.poll_inbox(rcv, Some((0, &mut snapshot)));
    }

    /// Only a running match with a fixed Steam roster can answer fresh returns.
    pub fn poll_with_match_snapshot(&mut self, rcv: &mut [u8], match_id: u64, mut snapshot: impl FnMut() -> Vec<u8>) {
        self.poll_inbox(rcv, Some((match_id, &mut snapshot)));
    }

    fn poll_inbox(&mut self, rcv: &mut [u8], snapshot: Option<SnapshotSource<'_>>) {
        self.receive_inbox(rcv, false, snapshot);
        // 玩家暂停时不消费帧。缓存中的旧输入不能证明对端仍在线；新输入和 RoomState 仍清零空闲计数。
        let player_paused = self.paused && !self.pause_system;
        for c in 0..self.expected {
            if self.reconnect_cooldown[c] > 0 {
                self.reconnect_cooldown[c] -= 1; // S5：重连应答限速冷却递减。
            }
            if !self.shop_inactive(c) && (player_paused || !self.client_inputs[c].has_pending()) {
                self.idle_ticks[c] += 1;
            }
        }
        // M5+：重发「旧 host 已被取缔」的 `Takeover` 通知：一次性单发可能丢，重发数次促其尽快退位。
        if self.old_host_notice_left > 0 {
            self.old_host_notice_tick = self.old_host_notice_tick.wrapping_add(1);
            if self.old_host_notice_tick % 30 == 0 {
                if let Some(p) = self.old_host_notice {
                    let pkt = self.old_host_notice_pkt.clone();
                    let _ = self.transport.send_to(&pkt, &p);
                }
                self.old_host_notice_left -= 1;
            }
        }
        // “被遗弃 host”自检：应到客户端≥1 且全部已掉线 → 累计；否则清零。
        if self.all_clients_dropped() {
            self.deserted_ticks = self.deserted_ticks.saturating_add(1);
        } else {
            self.deserted_ticks = 0;
        }
    }

    /// Host 唯一底层接收入口。配置等待与正常轮询使用相同分派，不重复驱动 tick。
    fn receive_inbox(
        &mut self,
        rcv: &mut [u8],
        discard_cfg: bool,
        mut recovery_snapshot: Option<SnapshotSource<'_>>,
    ) {
        loop {
            match self.transport.recv_from(rcv) {
                Ok(Some((n, from))) => {
                    if let Some(pkt) = Packet::decode(&rcv[..n]) {
                        if let Packet::Input { index, .. } | Packet::RoomState { index, .. }
                            | Packet::PlayerReady { index, .. } | Packet::PlayerCfg { index, .. }
                            | Packet::PlayerCfgFinal { index, .. } | Packet::PlayerCfgVerified { index, .. } = &pkt
                        {
                            if !self.authorize_index(*index, from) { continue; }
                        }
                        if discard_cfg && matches!(pkt, Packet::PlayerCfg { .. }) {
                            continue;
                        }
                        match pkt {
                            Packet::Input { index, bytes } => {
                                if let Some(c) = self.slot_of(index) {
                                    if let Some(phase) = self.input_phase {
                                        if !self.is_active(c) { continue; }
                                        if self.shop_inactive(c) && !self.resume_silent_input(c, phase, from, &bytes) {
                                            continue;
                                        }
                                    }
                                    // 始终记下端点（即使已掉线重连），用于广播/补发；也更新稳定端点映射。
                                    self.client_peers[c] = Some(from);
                                    self.client_addr[c] = Some(from);
                                    self.client_inputs[c].submit(self.input_phase, bytes);
                                    self.idle_ticks[c] = 0; // 收到输入 → 清零空闲计数
                                    self.silent_since[c] = None;
                                }
                            }
                            Packet::RoomState { index, ready, build_done, input_bytes } => {
                                // Unified play sends Input (including idle) after frame zero.
                                // A delayed waiting-room vote cannot restore a departed player.
                                if self.input_phase.is_some() { continue; }
                                if let Some(c) = self.slot_of(index) {
                                    if self.shop_inactive(c) && self.recovery_deferred() {
                                        // A heartbeat cannot complete recovery during the shop handoff.
                                        self.client_addr[c] = Some(from);
                                        continue;
                                    }
                                    // F2：收到该槽位的**正常心跳**（`RoomState`）＝“他还活着” → 解除掉线。
                                    // 此前只有 `ReconnectReq` 能解除掉线，导致“被 drop 但仍在每帧上行的端”永久卡在
                                    // 「已离开（不在在线集）+ 输入被默认值替代」——真机表现为：能看到别人动、自己无法操作。
                                    // 恢复在线会先清空旧输入，再写入当前样本。
                                    if self.shop_inactive(c) {
                                        let idx = self.client_indices[c];
                                        self.unmark_dropped(idx);
                                    }
                                    // 房间阶段合包：一次更新「在场 + 就绪 + 配好 + 端点 + 空闲」。可靠的输入在场通道。
                                    self.client_peers[c] = Some(from);
                                    self.client_addr[c] = Some(from);
                                    // Keep presence even on a rules mismatch. A ready tag is
                                    // never a gameplay input, including in the old countdown UI.
                                    let ready = ready && self.room_ready_tag.is_none_or(|tag| input_bytes == tag);
                                    if self.input_phase.is_none() {
                                        self.client_inputs[c].push(if self.room_ready_tag.is_some() {
                                            default_input_bytes()
                                        } else {
                                            input_bytes
                                        });
                                    }
                                    self.clients_ready[c].update(ready, self.room_ready_tag.is_some());
                                    self.clients_build_done[c] = build_done;
                                    self.idle_ticks[c] = 0;
                                    self.silent_since[c] = None;
                                }
                            }
                            Packet::PlayerReady { index, ready } => {
                                if let Some(c) = self.slot_of(index) {
                                    // A standalone positive vote carries no rules. Unready is always safe.
                                    if ready && self.room_ready_tag.is_some() { continue; }
                                    self.ready_packets_seen += 1;
                                    // 更新该 client 的就绪状态（可撤销，反复 toggle）；同时记下它的端点，便于广播（如 StartConfig）。
                                    self.client_peers[c] = Some(from);
                                    self.client_addr[c] = Some(from);
                                    self.clients_ready[c].update(ready, self.room_ready_tag.is_some());
                                }
                            }
                            Packet::PlayerCfg { index, round, bytes } if round == self.config_round => {
                                // 配置同步（HostGather/ClientWait）期间，client 会把 PlayerCfg 与心跳（RoomState）混在同一
                                // 批次上行；这里若把 PlayerCfg 当无关包丢弃，随后调用的 `poll_cfg` 就什么都收不到 → host 永远
                                // 收不齐配置 → 卡在配置同步。故 poll 也必须把 PlayerCfg 记进 `cfgs`（与 `poll_cfg` 语义一致）。
                                self.player_cfg_packets_seen += 1;
                                if let Some(c) = self.slot_of(index) {
                                    if self.final_cfgs[c] || self.config_proof.is_some() { continue; }
                                    if self.client_peers[c].is_none() {
                                        self.client_peers[c] = Some(from);
                                    }
                                    self.client_addr[c] = Some(from);
                                    self.cfgs[c] = Some(bytes);
                                    self.cfgs_dirty[c] = true;
                                }
                            }
                            Packet::PlayerCfgFinal { index, round, bytes } if round != 0 && round == self.config_round => {
                                let Some(c) = self.slot_of(index) else { continue; };
                                if self.final_cfgs[c] || self.config_proof.is_some() || !self.is_active(c)
                                    || game_core::progress::PlayerConfig::decode(&bytes).is_none() { continue; }
                                self.cfgs[c] = Some(bytes);
                                self.cfgs_dirty[c] = true;
                                self.final_cfgs[c] = true;
                            }
                            Packet::PlayerCfgVerified { index, round, digest }
                                if round == self.config_round && self.config_proof.as_ref().is_some_and(|(expected, _)| *expected == digest) => {
                                if let Some(c) = self.slot_of(index) {
                                    self.verified_cfgs[c] = true;
                                }
                            }
                            Packet::ReqFrame { seq } => {
                                if self.sender_slot(from, 0).is_none() { continue; }
                                // 补发缺失帧。
                                if let Some((_, entries)) = self.frame_buf.iter().find(|(s, _)| *s == seq) {
                                    let pkt = Packet::Frame { seq, entries: entries.clone() };
                                    let _ = self.transport.send_to(&pkt.encode(), &from);
                                }
                            }
                            Packet::Leave { identity } => {
                                // 只允许真实发送者退出自己的槽位；Steam 不回退到包体身份/旧端点。
                                let c = self.sender_slot(from, identity);
                                if let Some(c) = c {
                                    let idx = self.client_indices[c];
                                    self.mark_dropped(idx);
                                    eprintln!("[lockstep] accepted Leave from player {idx} (identity={identity})");
                                }
                            }
                            Packet::ReturnRequest { identity, match_id, request_id } => {
                                let Some((active_match, snapshot)) = recovery_snapshot.as_mut() else { continue; };
                                if match_id != *active_match || self.next_seq == 0 || self.recovery_deferred()
                                    || !matches!(from, Peer::Steam { id, .. } if id == identity)
                                {
                                    continue;
                                }
                                let Some(c) = self.sender_slot(from, identity).filter(|&c| self.is_active(c)) else {
                                    continue;
                                };
                                if self.reconnect_cooldown[c] != 0 { continue; }
                                self.reconnect_cooldown[c] = RECONNECT_RESP_INTERVAL;
                                // No claimed slot, old progress or cached World. The same
                                // reliable packet is both the snapshot and the frame barrier.
                                let idx = self.client_indices[c];
                                let reply = Packet::ReturnState {
                                    request_id, seq: self.next_seq, your_index: idx, world_bytes: snapshot(),
                                };
                                if self.transport.send_to(&reply.encode(), &from).is_err() { continue; }
                                self.client_addr[c] = Some(from);
                                self.rejoin_pending[c] = false;
                                self.unmark_dropped(idx);
                                self.client_peers[c] = Some(from);
                                let _ = self.transport.send_to(&self.pause_packet().encode(), &from);
                            }
                            Packet::ReconnectReq { identity, last_known_seq } => {
                                let Some(c) = self.sender_slot(from, identity).filter(|&c| self.is_active(c)) else {
                                    continue;
                                };
                                let idx = self.client_indices[c];
                                let deferred_recovery = self.recovery_deferred();
                                self.client_addr[c] = Some(from);
                                if deferred_recovery {
                                    // The recovering client needs the commit before it can play.
                                    // Do not count it as a shop verifier while it waits, but
                                    // do not erase its connection/input state as if it left.
                                    if !self.rejoin_pending[c] {
                                        self.rejoin_pending[c] = true;
                                        self.online_dirty = true;
                                    }
                                } else {
                                    self.rejoin_pending[c] = false;
                                    self.unmark_dropped(idx);
                                    self.client_peers[c] = Some(from);
                                }
                                if self.reconnect_cooldown[c] != 0 {
                                    continue;
                                }
                                self.reconnect_cooldown[c] = RECONNECT_RESP_INTERVAL;
                                if !deferred_recovery {
                                    // A fresh client may report zero. An older snapshot would force it
                                    // to request past frames individually while the host keeps advancing.
                                    if last_known_seq <= self.next_seq
                                        && self.snapshot.as_ref().is_none_or(|(_, seq)| *seq < self.next_seq)
                                    {
                                        if let Some((_, snapshot)) = recovery_snapshot.as_mut() {
                                            self.set_snapshot(snapshot(), self.next_seq);
                                        }
                                    }
                                    if let Some((wb, seq)) = self.snapshot.as_ref() {
                                        let yi = idx;
                                        let world_slot = if self.recovery_uses_world_slots { self.orig_to_new(yi) } else { yi };
                                        let snap_pkt = if world_slot == yi {
                                            Packet::Snapshot { world_bytes: wb.clone(), seq: *seq, your_index: yi }
                                        } else {
                                            Packet::SplitSlotSnapshot { world_bytes: wb.clone(), seq: *seq, uplink_slot: yi, world_slot }
                                        };
                                        let _ = self.transport.send_to(&snap_pkt.encode(), &from);
                                    }
                                    let rseq = self.snapshot.as_ref().map(|(_, s)| *s);
                                    if let Some(seq) = rseq {
                                        let resync_pkt = Packet::Resync { seq };
                                        let _ = self.transport.send_to(&resync_pkt.encode(), &from);
                                    }
                                }
                                // Recovery still needs pause status while waiting for a baseline.
                                let _ = self.transport.send_to(&self.pause_packet().encode(), &from);
                            }
                            Packet::Takeover { seq, participants } => {
                                // Only the successor authorized by trusted session state can
                                // retire this host. Packet participants/seq cannot grant authority.
                                //
                                // 防御（真机 2026-10-17 坐实）：**忽略“来自本端自己”的 Takeover**。
                                // 一旦自会话（如误将 supersede 通知发给自己）把本端围回环，会被当成“我被取缔了”→ 自我退位
                                // → 退回主菜单并**退出大厅** → 直接摧毁本局（还会连带 Steam 把 owner 移给别人）。
                                let from_is_me = matches!(
                                    from,
                                    Peer::Steam { id, .. } if self.local_identity != 0 && id == self.local_identity
                                );
                                if from_is_me {
                                    eprintln!("[lockstep] 忽略来自本端自己的 Takeover（自会话/回环）");
                                } else if !self.superseded
                                    && self.takeover_authority.is_some_and(|p| same_peer(p, from))
                                    && takeover_payload_valid(from, seq, &participants)
                                {
                                    self.superseded = true;
                                    self.superseded_by = Some(from);
                                    self.takeover_authority = None;
                                }
                            }
                            Packet::PauseReq { identity, resume } => {
                                let Some(c) = self.sender_slot(from, identity) else { continue; };
                                let actor = self.client_identities[c].unwrap_or(identity);
                                // R7：host 仲裁暂停/恢复。恢复任何人都可；暂停需额度且不在冷却。
                                if resume {
                                    self.request_resume();
                                } else {
                                    self.request_pause(actor);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Ok(None) => break,
                Err(_) => break,
            }
        }
    }

    /// 应到客户端≥1 且**全部已掉线**（主动离开 / 空闲超时 / 被取代）。
    /// 供上层判定“被遗弃的 host”（此时它可能已与全体 P2P 隔离、且收不到新 host 的 `Takeover`）。
    pub fn all_clients_dropped(&self) -> bool {
        !self.client_indices.is_empty() && self.presence.iter().all(|p| *p != Presence::Online)
    }

    /// “被遗弃 host”连续 tick 数（详见 `all_clients_dropped`）。
    pub fn deserted_ticks(&self) -> u64 {
        self.deserted_ticks
    }

    fn can_emit(&self) -> bool {
        !self.superseded && !self.paused
            && self.input_phase != Some(InputPhase::Finished)
            && (self.config_proof.is_none() || self.all_cfgs_verified())
    }

    /// Unified matches only. Before compacting any slots, require the same
    /// ordered Steam identities in the lobby, slot bindings and actual senders.
    /// A default input left by mark_dropped is not evidence of presence.
    pub fn ready_for_opening(&self, players: &[u64]) -> bool {
        if self.next_seq != 0 || self.active.is_some() || self.host_index != 0
            || self.local_base != 1 || players.len() < 2 || players.len() > self.expected + 1
            || !matches!(self.transport.local(), Peer::Steam { id, .. } if id != 0 && id == players[0])
        {
            return false;
        }
        (0..self.expected).all(|c| {
            let Some(&id) = players.get(c + 1) else {
                return self.client_identities[c].is_none() && self.client_peers[c].is_none();
            };
            id != 0 && !players[..=c].contains(&id)
                && self.client_indices[c] as usize == c + 1
                && self.client_identities[c] == Some(id)
                && matches!(self.client_peers[c], Some(Peer::Steam { id: actual, .. }) if actual == id)
                && !self.shop_inactive(c) && self.clients_ready[c].active() && self.client_inputs[c].has_pending()
        })
    }

    /// Only the unified timeline calls this. Frame zero is a host-authored
    /// opening record, never assembled from potentially stale lobby inputs.
    /// Subsequent frames and retransmission use the ordinary frame history.
    pub fn try_emit_opening(&mut self, players: &[u64], payload: Vec<u8>) -> Option<(u64, FrameData)> {
        if payload.is_empty() || payload.len() > u16::MAX as usize
            || !self.can_emit() || !self.ready_for_opening(players)
        {
            return None;
        }
        let mask: Vec<_> = (0..self.expected).map(|c| c + 1 < players.len()).collect();
        if !self.set_participants(&mask) {
            return None;
        }
        self.set_unified_input_phase(InputPhase::Shop(1));
        Some(self.commit_frame(vec![(0, payload)]))
    }

    /// Call after applying an authoritative frame, before polling for the next.
    /// Phase changes discard uncommitted inputs only, never the frame history.
    pub fn set_unified_input_phase(&mut self, phase: InputPhase) {
        if self.input_phase != Some(phase) {
            self.reset_round_inputs();
            self.input_phase = Some(phase);
        }
    }

    /// **固定节拍**：每个 tick 必定产一帧（除非已被取缔），**不再要求“收齐全部输入”**。
    /// 某端本 tick 没有新输入时：用其**上一条输入的连续量**（held，丢弃离散动作）或默认占位，
    /// 从而 host 不会被“最慢那端”拖住停摆（消除 sim 频率被输入到达牵着走的问题）。
    pub fn try_emit(&mut self) -> Option<(u64, crate::proto::FrameData)> {
        if !self.can_emit() {
            return None;
        }
        let mut entries: FrameData = Vec::new();
        // host local = 本局 new index（host_index 在 participants_orig 中的位置，通常 0）。
        if self.local_base > 0 {
            let b = self.local_input.take_slot(self.input_phase);
            entries.push((self.orig_to_new(self.host_index), b));
        }
        for c in 0..self.expected {
            if !self.is_active(c) {
                continue;
            }
            let bytes = if self.shop_inactive(c) {
                // 掉线或等待归队基线：持续用默认输入推进（原语义）。
                default_input_bytes()
            } else {
                self.client_inputs[c].take_slot(self.input_phase)
            };
            // 参与玩家收缩为本局连续 index：new index = 在 participants_orig 中该 orig index 的位置。
            let orig = self.client_indices[c];
            let new = self.orig_to_new(orig);
            entries.push((new, bytes));
        }
        entries.sort_by_key(|(i, _)| *i);
        Some(self.commit_frame(entries))
    }

    fn commit_frame(&mut self, entries: FrameData) -> (u64, FrameData) {
        let seq = self.next_seq;
        self.next_seq += 1;
        // 广播给所有已知 client。
        let pkt = Packet::Frame { seq, entries: entries.clone() };
        let enc = pkt.encode();
        for peer in self.client_peers.iter().flatten() {
            let _ = self.transport.send_to(&enc, peer);
        }
        // 入缓冲（供补发）。
        self.frame_buf.push_back((seq, entries.clone()));
        while self.frame_buf.len() > self.frame_buf_capacity {
            self.frame_buf.pop_front();
        }
        self.bump_alive();
        (seq, entries)
    }

    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// 只读访问底层传输（诊断用，如取 `send_stats()`）。
    pub fn transport_ref(&self) -> &T {
        &self.transport
    }

    /// 取出底层 transport（R6a：被取代/自栅栏的 host 转 client 时，把 transport 移交给 ClientLockstep）。
    pub fn into_transport(self) -> T {
        self.transport
    }
}

/// client 侧帧同步状态机。
pub struct ClientLockstep<T: Transport> {
    transport: T,
    /// 本机玩家序号（session 握手后分配）。
    my_index: u8,
    /// 下一帧应推进的 seq。
    expect_seq: u64,
    /// 已收、等按序推进的帧。
    pending: VecDeque<(u64, FrameData, u64)>,
    /// host peer。
    host: Peer,
    /// host 主动广播的最新媒体快照（`(world_bytes, seq)`，seq=应重建后继续的下一帧号）。
    /// 供「host 掉线时接管」使用（阶段 3）；在正常收帧循环里顺带缓存、不应用、不推进。
    latest_snapshot: Option<(Vec<u8>, u64)>,
    /// 最近收到的 `Takeover`（主机迁移接管信号，`(来源, 基线 seq, 更新后的参与集)`）。
    /// 新 host 可能在 client 尚未进入迁移时（fighting 阶段）广播；此处先缓存，迁移时取用，避免错过。
    latest_takeover: Option<(Peer, u64, Vec<u64>)>,
    /// 周期收到的世界状态哈希（`(seq, host_hash)`），按 seq 缓存供 client 推进到该帧时比对。
    /// 有界（只保留最近若干条），避免长期运行/落后时无界增长。
    state_hashes: VecDeque<(u64, u64)>,
    /// R7：host 广播的暂停状态（权威视图）。
    pause: PauseView,
    /// 缓存的「房主主动离开」通知（`identity`）；供上层立即进入迁移。
    host_left: Option<u64>,
    /// 最近收到的 host 静态快照里的 `(round, meta.learn_remaining)`（学习期倒计时）。
    /// 带 `round` 是为了让上层能判断这条快照**是否已过期**（跨轮次时不应拿旧值去对齐倒数）。
    host_learn: Option<(u64, u32, f64)>,
    /// 缓存的最近一次 host 广播的**在线集**（`Participants`）；供上层更新"已离开"标记。
    latest_participants: Option<Vec<u64>>,
    /// 缓存的 host 广播的**全量参与名单**（`ParticipantsAll`）：按 player index 排列（含离场占位 id）。
    /// 学习期就下发，供各端维护 `steam_participants`（迁移选举/索引），不靠大厅 roster 兜底。
    latest_all_participants: Option<Vec<u64>>,
    /// All entries below belong to `host`; retarget invalidates them together.
    inbox: ClientInbox,
    config_round: u32,
    arrival: u64,
    /// Fix1：补帧请求的节流状态——上一次已请求的 `expect_seq`（`None` = 无进行中的缺口）。
    /// 同一缺口每 `REQ_FRAME_EVERY` 次 `try_advance` 最多请求一次（原为每次 step 都发 → ~60/s）。
    req_frame_seq: Option<u64>,
    /// Fix1：距上次发 `ReqFrame` 已过的 `try_advance` 调用次数。
    req_frame_wait: u32,
    /// Fix1：累计发出的 `ReqFrame` 包数（诊断/单测用）。
    frame_requests: u64,
}

/// 待比对状态哈希的最大缓存条数（超出丢弃最旧的）。
const STATE_HASH_BUF: usize = 32;

/// client 待按序推进帧的最大缓存条数（防「缺口长期不补 + 持续收新帧」时无界增长）。
/// 通常远达不到（缺口超时会触发上层重连）；超出时显式返回错误，要求上层恢复，不静默丢包。
const PENDING_MAX: usize = 512;

/// Latest-value inboxes are bounded independently; no catch-all packet history.
type SnapshotSource<'a> = (u64, &'a mut dyn FnMut() -> Vec<u8>);

#[derive(Default)]
struct ClientInbox {
    returning: Option<(u64, u64, u64)>, // identity, match, per-attempt request
    return_reply: Option<(u64, u64, Vec<u8>)>, // next seq, arrival barrier, payload
    // (match, applied frame, World hash, arrival). Separate from unscoped hashes.
    match_hashes: VecDeque<(u64, u64, u64, u64)>,
    // Observation only. The former owner can already be asking us to
    // rejoin while we are still a client and cannot serve snapshots.
    early_rejoins: u32,
    cfg: BTreeMap<u32, (Vec<(u8, Vec<u8>)>, Vec<u8>)>,
    start: bool,
    roster: Option<(Vec<(u8, bool)>, u16)>,
    // Keep the newest roster, plus one edge if an earlier snapshot cancelled
    // a full-room countdown before the GUI consumed it.
    roster_interrupted: bool,
    broadcast_snapshot: Option<ReceivedSnapshot>,
    targeted_snapshot: Option<ReceivedSnapshot>,
    // (baseline, arrival barrier). Frames preceding the barrier are invalid on recovery.
    resync: VecDeque<(u64, u64)>,
    // Snapshot handed to caller; decoding/applying the World remains caller responsibility.
    selected_snapshot: Option<u64>,
}

struct ReceivedSnapshot {
    from: Peer,
    bytes: Vec<u8>,
    seq: u64,
    index: u8,
    uplink_slot: u8,
}

pub struct RejoinedWorld {
    pub world: game_core::world::World,
    pub meta: game_core::meta::MatchState,
    pub seq: u64,
    pub index: u8,
}

impl<T: Transport> ClientLockstep<T> {
    pub fn new(transport: T, my_index: u8, host: Peer) -> Self {
        ClientLockstep {
            transport,
            my_index,
            expect_seq: 0,
            pending: VecDeque::new(),
            host,
            latest_snapshot: None,
            latest_takeover: None,
            state_hashes: VecDeque::new(),
            pause: PauseView::default(),
            host_left: None,
            host_learn: None,
            latest_participants: None,
            latest_all_participants: None,
            inbox: ClientInbox::default(),
            config_round: 0,
            arrival: 0,
            req_frame_seq: None,
            req_frame_wait: 0,
            frame_requests: 0,
        }
    }

    /// 取走当前帧基线及更新的学习期快照中的 `(round, learn_remaining)`。
    /// 倒计时样本只应用一次。没有新快照时，本地倒数继续运行。
    /// 首局配置和第一小局结算后的商店都可能标为 round 1，单独比较轮次会套用旧倒计时。
    pub fn take_host_learn(&mut self) -> Option<(u32, f64)> {
        self.host_learn
            .take()
            .filter(|(seq, _, _)| *seq >= self.expect_seq)
            .map(|(_, round, remaining)| (round, remaining))
    }

    /// R7：当前 host 广播的暂停状态视图。
    pub fn pause_view(&self) -> &PauseView {
        &self.pause
    }

    /// 校正上行消息使用的槽位。它可能与本机控制的 World 槽位不同。
    pub fn set_my_index(&mut self, idx: u8) {
        self.my_index = idx;
    }

    /// R7：向 host 发送暂停/恢复请求（`resume`=true 为请求恢复）。
    pub fn send_pause_req(&mut self, identity: u64, resume: bool) -> io::Result<()> {
        let pkt = Packet::PauseReq { identity, resume };
        self.transport.send_to(&pkt.encode(), &self.host)
            .map(|_| ())
    }

    /// 缓存 host 广播的状态哈希（按 seq 排序插入，保持有界）。
    fn record_state_hash(&mut self, seq: u64, hash: u64) {
        if let Some((_, old)) = self.state_hashes.iter_mut().find(|(s, _)| *s == seq) {
            *old = hash;
            return;
        }
        if self.state_hashes.len() >= STATE_HASH_BUF {
            self.state_hashes.pop_front();
        }
        let pos = self.state_hashes.iter().position(|(s, _)| *s >= seq).unwrap_or(self.state_hashes.len());
        self.state_hashes.insert(pos, (seq, hash));
    }

    /// 取走某 seq 对应的状态哈希（有则返回并移除）。client 应用完该帧后调用，与自身哈希比对。
    pub fn take_state_hash_for(&mut self, seq: u64) -> Option<u64> {
        let pos = self.state_hashes.iter().position(|(s, _)| *s == seq)?;
        self.state_hashes.remove(pos).map(|(_, h)| h)
    }

    /// No transport reads. Early samples remain available while the client catches up.
    pub fn take_match_hash(&mut self, match_id: u64, seq: u64) -> Option<u64> {
        let q = &mut self.inbox.match_hashes;
        let pos = q.iter().position(|&(m, s, _, _)| (m, s) == (match_id, seq))?;
        q.remove(pos).map(|(_, _, hash, _)| hash)
    }

    /// 丢弃所有 `seq <= upto` 的旧状态哈希（防止落后追赶时缓存被旧值占满）。
    pub fn drop_state_hashes_up_to(&mut self, upto: u64) {
        self.state_hashes.retain(|(s, _)| *s > upto);
    }

    /// 取走缓存的 `Takeover`（`(来源, 基线 seq, 更新后的参与集)`）。无则 None。
    pub fn take_latest_takeover(&mut self) -> Option<(Peer, u64, Vec<u64>)> {
        self.latest_takeover.take()
    }

    /// 缓存最新一条交接提案（含来源）；不代表授权或执行换主机。
    /// 保留此公开入口兼容旧调用者；类型化接收入口已自动分派，无需手工回投。
    pub fn cache_takeover(&mut self, from: Peer, seq: u64, participants: Vec<u64>) {
        self.latest_takeover = Some((from, seq, participants));
    }

    /// 取走缓存的「房主主动离开」通知（`identity`）。无则 None。
    pub fn take_host_left(&mut self) -> Option<u64> {
        self.host_left.take()
    }

    /// 取走缓存的**在线集**（host 广播的 `Participants`）。无则 None。
    pub fn take_online_participants(&mut self) -> Option<Vec<u64>> {
        self.latest_participants.take()
    }

    /// 取走缓存的**全量参与名单**（host 广播的 `ParticipantsAll`）。无则 None。
    pub fn take_all_participants(&mut self) -> Option<Vec<u64>> {
        self.latest_all_participants.take()
    }

    /// 向 host 发送主动离开广播（本端离开本局前调用，best-effort）。
    pub fn send_leave(&mut self, identity: u64) -> io::Result<()> {
        self.transport
            .send_to(&Packet::Leave { identity }.encode(), &self.host)
            .map(|_| ())
    }

    /// 观察下一条通过来源校验的运行期消息；返回前已统一分派到类型化缓存。
    /// 观察结果不是第二条可再次应用的消息；正式等待逻辑应使用类型化 recv 方法。
    pub fn recv_packet(&mut self, rcv: &mut [u8]) -> io::Result<Option<(Peer, Packet)>> {
        // Compatibility observation API: dispatch first, so a caller ignoring the
        // returned packet cannot destroy another phase's message.
        self.receive_one(rcv, &mut 1024)
    }

    /// Client's sole transport reader. Decode and authenticate before dispatch,
    /// including when used through the legacy packet-observation API.
    fn receive_one(&mut self, rcv: &mut [u8], budget: &mut usize) -> io::Result<Option<(Peer, Packet)>> {
        while *budget > 0 {
            *budget -= 1;
            let (n, from) = match self.transport.recv_from(rcv) {
                Ok(Some(message)) => message,
                Ok(None) => return Ok(None),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(e) => return Err(e),
            };
            let Some(packet) = Packet::decode(&rcv[..n]) else { continue; };
            // Takeover is a proposal with provenance, never an authorization.
            // All other accepted client-bound messages require the current host.
            if from != self.host && !matches!(packet, Packet::Takeover { .. }) {
                continue;
            }
            self.arrival = self.arrival.saturating_add(1);
            if self.dispatch_packet(from, packet.clone())? {
                return Ok(Some((from, packet)));
            }
        }
        Ok(None)
    }

    /// Bounded per call, so even an active sender cannot monopolize the client.
    /// Returns whether valid current-host traffic was received during this pump.
    fn pump_inbox(&mut self, rcv: &mut [u8]) -> io::Result<bool> {
        let mut any = false;
        let mut budget = 1024;
        while budget > 0 {
            match self.receive_one(rcv, &mut budget)? {
                Some((from, _)) => any |= from == self.host,
                None => break,
            }
        }
        Ok(any)
    }

    fn dispatch_packet(&mut self, from: Peer, packet: Packet) -> io::Result<bool> {
        if let Packet::ReturnState { request_id, seq, your_index, world_bytes } = packet {
            // receive_one already checked the installed host. A late response
            // cannot install a second baseline, even at exactly the same seq.
            if self.inbox.returning.is_some_and(|(_, _, id)| id == request_id)
                && self.my_index == your_index && self.inbox.return_reply.is_none()
            {
                self.inbox.return_reply = Some((seq, self.arrival, world_bytes));
                return Ok(true);
            }
            return Ok(false);
        }
        // This fresh client has no playable state before its private barrier.
        // Do not mix earlier frames or a previous Snapshot/Resync into it.
        if self.inbox.returning.is_some() && self.inbox.return_reply.is_none() {
            return Ok(false);
        }
        match packet {
            Packet::Frame { seq, entries } => {
                let floor = self.inbox.selected_snapshot.unwrap_or(self.expect_seq);
                if seq < floor { return Ok(true); }
                let pos = self.pending.iter().position(|(s, _, _)| *s >= seq)
                    .unwrap_or(self.pending.len());
                if pos < self.pending.len() && self.pending[pos].0 == seq {
                    if self.inbox.resync.back().is_some_and(|(_, barrier)| self.pending[pos].2 <= *barrier) {
                        // The same sequence may be reissued after a recovery
                        // barrier. Do not preserve the old chain's payload/tag.
                        self.pending[pos] = (seq, entries, self.arrival);
                        return Ok(true);
                    }
                    // Retransmission: one authoritative frame per sequence.
                    if self.pending[pos].1 != entries {
                        return Err(io::Error::new(io::ErrorKind::InvalidData,
                            "conflicting authoritative frames for the same sequence"));
                    }
                    return Ok(true);
                }
                if self.pending.len() >= PENDING_MAX {
                    return Err(io::Error::new(io::ErrorKind::InvalidData,
                        "lockstep frame inbox capacity exceeded; recovery required"));
                }
                self.pending.insert(pos, (seq, entries, self.arrival));
            }
            Packet::Snapshot { world_bytes, seq, your_index } => {
                self.dispatch_snapshot(from, world_bytes, seq, your_index, your_index);
            }
            Packet::SplitSlotSnapshot { world_bytes, seq, uplink_slot, world_slot } => {
                self.dispatch_snapshot(from, world_bytes, seq, world_slot, uplink_slot);
            }
            Packet::Resync { seq } => {
                // Repeated markers for the same baseline do not erase frames
                // already received after the first marker.
                if !self.inbox.resync.iter().any(|(old, _)| *old == seq) {
                    if self.inbox.resync.len() >= 16 {
                        return Err(io::Error::new(io::ErrorKind::InvalidData,
                            "lockstep Resync inbox capacity exceeded; recovery required"));
                    }
                    self.inbox.resync.push_back((seq, self.arrival));
                }
            }
            Packet::PlayerCfgAll { round, entries, participants } if round >= self.config_round => {
                // A legitimate next-round broadcast can arrive before a restored
                // client applies its snapshot. Retain a bounded set of rounds.
                self.inbox.cfg.insert(round, (entries, participants));
                if self.inbox.cfg.len() > 4 {
                    self.inbox.cfg.pop_last();
                }
            }
            Packet::StartConfig { .. } => self.inbox.start = true,
            Packet::RosterReady { entries, manual_ms } => {
                if let Some((prev, _)) = self.inbox.roster.replace((entries, manual_ms)) {
                    self.inbox.roster_interrupted |= prev.iter().any(|(_, ready)| !ready);
                } else {
                    self.inbox.roster_interrupted = false;
                }
            }
            Packet::Leave { identity } => {
                // This tag means the current host itself is leaving. Other
                // players' departure is represented by Participants, not a
                // forwarded Leave that would accidentally trigger migration.
                if let Peer::Steam { id, .. } = from {
                    if identity != 0 && identity != id { return Ok(false); }
                    self.host_left = Some(id);
                } else {
                    self.host_left = Some(identity);
                }
            }
            Packet::Takeover { seq, participants } => self.cache_takeover(from, seq, participants),
            Packet::StateHash { seq, hash } => self.record_state_hash(seq, hash),
            Packet::MatchStateHash { match_id, seq, hash } => {
                let q = &mut self.inbox.match_hashes;
                q.retain(|&(m, s, _, _)| (m, s) != (match_id, seq));
                if q.len() >= STATE_HASH_BUF {
                    q.pop_front();
                }
                q.push_back((match_id, seq, hash, self.arrival));
                // A diagnostic alone cannot prove that the host is still advancing.
                return Ok(false);
            }
            Packet::Participants { ids } => self.latest_participants = Some(ids),
            Packet::ParticipantsAll { ids } => self.latest_all_participants = Some(ids),
            Packet::PauseState { paused, by, resume_in, present, total, remaining } => {
                self.pause = PauseView { paused, by, resume_in, present, total, remaining };
            }
            Packet::ReconnectReq { identity, .. } | Packet::ReturnRequest { identity, .. }
                if matches!(from, Peer::Steam { id, .. } if id == identity && id != 0) =>
            {
                // receive_one already checked the installed host. Do not
                // authorize migration, count as host liveness or enqueue it.
                self.inbox.early_rejoins = self.inbox.early_rejoins.saturating_add(1);
                return Ok(false);
            }
            // Join/Ack/Ready/Go belong to Handshake; client-to-host messages
            // are invalid in this role. No catch-all backlog or second decoder.
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn dispatch_snapshot(&mut self, from: Peer, bytes: Vec<u8>, seq: u64, index: u8, uplink_slot: u8) {
        if self.latest_snapshot.as_ref().is_none_or(|(_, old)| seq >= *old) {
            self.host_learn = game_core::world_ser::snapshot_meta_from_bytes(&bytes)
                .filter(|meta| meta.phase == game_core::meta::MatchPhase::Learning)
                .map(|meta| (seq, meta.round, meta.learn_remaining));
            self.latest_snapshot = Some((bytes.clone(), seq));
        }
        let slot = if index == 0xff { &mut self.inbox.broadcast_snapshot }
            else { &mut self.inbox.targeted_snapshot };
        if slot.as_ref().is_none_or(|old| seq >= old.seq) {
            *slot = Some(ReceivedSnapshot { from, bytes, seq, index, uplink_slot });
        }
    }

    /// 读缓存的最新媒体快照（不消费，迁移接管用）。
    pub fn cached_snapshot(&self) -> Option<(Vec<u8>, u64)> {
        self.latest_snapshot.clone()
    }

    /// Select and consume a cached takeover baseline. The caller's already
    /// applied World is the fallback when this snapshot cannot be installed.
    pub fn take_takeover_world(&mut self) -> Option<RejoinedWorld> {
        self.take_takeover_world_for_slot(self.my_index)
    }

    pub fn take_takeover_world_for_slot(&mut self, index: u8) -> Option<RejoinedWorld> {
        let (bytes, seq) = self.latest_snapshot.take()?;
        if seq < self.expect_seq || seq == u64::MAX {
            return None;
        }
        let (world, meta) = game_core::world_ser::snapshot_from_bytes(&bytes)?;
        if usize::from(index) >= world.players.len() {
            return None;
        }
        Some(RejoinedWorld { world, meta, seq, index })
    }

    /// 取出底层 transport（迁移：原 client 转新 host 时把 transport 移交给 HostLockstep）。
    /// 消耗 self，保持唯一读者；未读取的包仍属于 transport。旧角色的权威缓存不转入新角色，
    /// 接管基线由 HostLockstep::takeover 在转移前显式选择。
    pub fn into_transport(self) -> T {
        self.transport
    }

    /// 当前 host peer（原 host；迁移后需 `retarget_host` 到新 host）。
    pub fn host_peer(&self) -> Peer {
        self.host
    }

    /// 迁移：把 host peer 重定向到新 host。
    /// 同时**丢弃旧 host 的 host-scoped 缓存**（尤其 `host_left`）：否则旧 host 迁移前发来的 `Leave`
    /// 会在重定向后被当成“当前 host 离开”而误触发一次多余迁移（真机 M1 已坐实）。
    pub fn retarget_host(&mut self, new_host: Peer) {
        if self.host == new_host { return; }
        self.host = new_host;
        self.pending.clear();
        self.latest_snapshot = None;
        self.latest_takeover = None;
        self.state_hashes.clear();
        self.pause = PauseView::default();
        self.host_left = None;
        self.host_learn = None;
        self.latest_participants = None;
        self.latest_all_participants = None;
        self.inbox = ClientInbox::default();
        self.req_frame_seq = None;
        self.req_frame_wait = 0;
    }

    /// 尝试收新 host 广播的 `Takeover`（主机迁移接管信号）：返回 `Some((来源, seq, 更新后的参与集))`；当前没有则 None。
    /// 只缓存交接提案；此处不选举、不改 host。调用方仍须验证来源是选出的宿主。
    pub fn recv_takeover(&mut self, rcv: &mut [u8]) -> io::Result<Option<(Peer, u64, Vec<u64>)>> {
        self.pump_inbox(rcv)?;
        Ok(self.take_latest_takeover())
    }

    /// 尝试收 host 广播的 `Participants`（本局参与玩家稳定身份 SteamID 列表，选举新 host 用）。
    pub fn recv_participants(&mut self, rcv: &mut [u8]) -> io::Result<Option<Vec<u64>>> {
        self.pump_inbox(rcv)?;
        Ok(self.take_online_participants())
    }

    /// 收到 GO 后设置起点 seq。
    pub fn set_start_seq(&mut self, seq: u64) {
        // An explicit baseline change must not replay the previous chain.
        self.pending.clear();
        self.state_hashes.clear();
        self.inbox.match_hashes.clear();
        self.expect_seq = seq;
        self.inbox.selected_snapshot = None;
        self.inbox.resync.clear();
        self.req_frame_seq = None;
        self.req_frame_wait = 0;
    }

    /// 把本机输入上行给 host。
    pub fn send_input(&mut self, encoded: &[u8]) -> io::Result<()> {
        let pkt = Packet::Input { index: self.my_index, bytes: encoded.to_vec() };
        self.transport.send_to(&pkt.encode(), &self.host)?;
        Ok(())
    }

    /// 向 host 上报本机的就绪状态（可反复 toggle 以取消就绪）。`ready` = 当前是否就绪。
    pub fn send_ready_state(&mut self, ready: bool) -> io::Result<()> {
        let pkt = Packet::PlayerReady { index: self.my_index, ready };
        self.transport.send_to(&pkt.encode(), &self.host)?;
        Ok(())
    }

    /// The lobby preview fallback is not a received rule set. Continue sending
    /// presence while waiting for the first valid room_cfg, without voting ready.
    pub fn send_room_ready(&mut self, ready: bool, applied: Option<&str>) -> io::Result<()> {
        match applied.filter(|s| ready && !s.is_empty()) {
            Some(rules) => self.send_room_state(true, false, &room_ready_tag(rules)),
            None => self.send_room_state(false, false, &[]),
        }
    }

    /// 房间阶段：把「就绪 + 配好 + 输入在场信号」合成单包持续上行给 host。
    /// （P2P 下独立的 PlayerReady 包曾实测常丢，而输入在场包可靠；故把就绪/配好折进同一在场包。）
    /// `build_done` 表示本端是否已在开局配置阶段配好技能/配置（host 收齐所有端才统一开战）。
    pub fn send_room_state(&mut self, ready: bool, build_done: bool, input_bytes: &[u8]) -> io::Result<()> {
        let pkt = Packet::RoomState {
            index: self.my_index,
            ready,
            build_done,
            input_bytes: input_bytes.to_vec(),
        };
        self.transport.send_to(&pkt.encode(), &self.host)?;
        Ok(())
    }

    /// 尝试收 host 的 `StartConfig`（全体就绪，进入配置菜单）；无则 None。
    pub fn recv_start_config(&mut self, rcv: &mut [u8]) -> io::Result<bool> {
        self.pump_inbox(rcv)?;
        Ok(std::mem::take(&mut self.inbox.start))
    }

    /// 尝试收 host 的房间就绪状态快照（多人一致界面）；无则 None。
    /// 返回 `(entries, manual_ms)`：`manual_ms` = host 不满员手动倒计时剩余毫秒（0=未激活）。
    pub fn recv_roster_ready(&mut self, rcv: &mut [u8]) -> io::Result<Option<(Vec<(u8, bool)>, u16)>> {
        self.pump_inbox(rcv)?;
        Ok(self.inbox.roster.take())
    }

    /// 房间等待移交时只探测当前房主的有效房间消息。保留所有结果给正常路径消费。
    pub fn poll_room_activity(&mut self, rcv: &mut [u8]) -> io::Result<bool> {
        self.pump_inbox(rcv)?;
        Ok(self.inbox.roster.is_some() || self.inbox.start || !self.pending.is_empty())
    }

    /// 一次性读 host 房间阶段的入包，并分类返回：`(是否收到 StartConfig, 最新 RosterReady 快照)`。
    /// 返回的 RosterReady 快照为 `(entries, manual_ms)`（`manual_ms` = host 不满员手动倒计时剩余毫秒，0=未激活）。
    /// 与分开的入口共用统一分派；取房间结果时保留其他阶段的消息。
    pub fn recv_room_inbox(&mut self, rcv: &mut [u8]) -> io::Result<(bool, Option<(Vec<(u8, bool)>, u16)>)> {
        self.pump_inbox(rcv)?;
        Ok((std::mem::take(&mut self.inbox.start), self.inbox.roster.take()))
    }

    /// Read alongside a returned roster. A newer all-ready snapshot starts a
    /// fresh local countdown if it superseded a cancellation in the same batch.
    pub fn take_roster_interruption(&mut self) -> bool {
        std::mem::take(&mut self.inbox.roster_interrupted)
    }

    /// 向 host 上报本玩家最终配置（`PlayerCfg`，载荷为 `PlayerConfig::encode()` 字节）。
    pub fn send_cfg(&mut self, bytes: &[u8]) -> io::Result<()> {
        let pkt = Packet::PlayerCfg { index: self.my_index, round: self.config_round, bytes: bytes.to_vec() };
        self.transport.send_to(&pkt.encode(), &self.host)?;
        Ok(())
    }

    pub fn send_final_cfg(&mut self, bytes: &[u8]) -> io::Result<()> {
        let pkt = Packet::PlayerCfgFinal { index: self.my_index, round: self.config_round, bytes: bytes.to_vec() };
        self.transport.send_to(&pkt.encode(), &self.host).map(|_| ())
    }

    pub fn send_cfg_verified(&mut self, digest: u64) -> io::Result<()> {
        let pkt = Packet::PlayerCfgVerified { index: self.my_index, round: self.config_round, digest };
        self.transport.send_to(&pkt.encode(), &self.host).map(|_| ())
    }

    /// 尝试收 host 广播的 `PlayerCfgAll`（所有玩家完整配置 + 参与列表）；当前没有则返回 None。
    /// 返回 `(entries, participants)`。
    pub fn recv_cfg_all(&mut self, rcv: &mut [u8]) -> io::Result<Option<(Vec<(u8, Vec<u8>)>, Vec<u8>)>> {
        self.pump_inbox(rcv)?;
        Ok(self.inbox.cfg.remove(&self.config_round))
    }

    /// Select the round for this client's configuration upload and wait.
    pub fn set_config_round(&mut self, round: u32) -> bool {
        let changed = self.config_round != round;
        if changed {
            self.config_round = round;
            self.inbox.cfg.retain(|&cached, _| cached >= round);
        }
        changed
    }


    /// 请求补发 `missing_seq`。
    pub fn request_frame(&mut self, missing_seq: u64) -> io::Result<()> {
        self.frame_requests = self.frame_requests.saturating_add(1);
        let pkt = Packet::ReqFrame { seq: missing_seq };
        self.transport.send_to(&pkt.encode(), &self.host)?;
        Ok(())
    }

    /// Fix1 诊断：累计发出的 `ReqFrame` 包数（供 `[stat]` / 单测校验节流）。
    pub fn frame_requests_sent(&self) -> u64 {
        self.frame_requests
    }

    /// 向 host 发送重连请求（附本端稳定身份 + 最后已知 seq，供 host 按身份找回槽位/选快照）。
    pub fn send_reconnect_req(&mut self, identity: u64) -> io::Result<()> {
        let pkt = Packet::ReconnectReq { identity, last_known_seq: self.expect_seq };
        self.transport.send_to(&pkt.encode(), &self.host)?;
        Ok(())
    }

    /// For a new seat on a fresh connection, never a live migration.
    pub fn begin_return(&mut self, slot: u8, identity: u64, match_id: u64, request_id: u64) -> io::Result<()> {
        if request_id == 0 || match_id == 0 || identity == 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.set_my_index(slot);
        self.set_start_seq(0);
        self.inbox = ClientInbox::default();
        self.inbox.returning = Some((identity, match_id, request_id));
        self.repeat_return()
    }

    pub fn repeat_return(&mut self) -> io::Result<()> {
        let (identity, match_id, request_id) = self.inbox.returning.ok_or(io::ErrorKind::InvalidInput)?;
        let pkt = Packet::ReturnRequest { identity, match_id, request_id };
        self.transport.send_to(&pkt.encode(), &self.host)?;
        Ok(())
    }

    pub fn recv_return_with<R>(&mut self, rcv: &mut [u8], decode: impl FnOnce(&[u8], u64) -> Option<R>) -> io::Result<Option<R>> {
        if self.inbox.returning.is_none() { return Ok(None); }
        self.pump_inbox(rcv)?;
        let Some((seq, barrier, bytes)) = self.inbox.return_reply.take() else { return Ok(None); };
        let Some(state) = decode(&bytes, seq) else {
            self.pending.clear();
            self.inbox.match_hashes.clear();
            return Ok(None);
        };
        self.inbox.returning = None;
        self.commit_resync(seq, barrier);
        Ok(Some(state))
    }

    /// C1/R5b：归队握手的一步（重连/归队共用）。按 `interval` 节流重发 `ReconnectReq{identity}`；
    /// 收到 host 的 `Snapshot` 时返回 `(world_bytes, seq)`（调用方据此重建 world+meta 并 `apply_resync`）。
    /// `interval` 传 0 时按 1 处理（避免取模 0）。返回 `Ok(None)` = 本 tick 还没拿到，继续下一帧。
    pub fn rejoin_step(
        &mut self,
        rcv: &mut [u8],
        identity: u64,
        tick: u32,
        interval: u32,
    ) -> io::Result<Option<(Vec<u8>, u64, u8)>> {
        if tick % interval.max(1) == 0 {
            self.send_reconnect_req(identity)?;
        }
        self.recv_snapshot(rcv)
    }

    /// Steam recovery step. The game can install the returned World without a
    /// second fallible decode. Until it is ready, keep polling on the old baseline.
    pub fn rejoin_world_step(
        &mut self,
        rcv: &mut [u8],
        identity: u64,
        tick: u32,
        interval: u32,
    ) -> io::Result<Option<RejoinedWorld>> {
        if tick % interval.max(1) == 0 {
            self.send_reconnect_req(identity)?;
        }
        self.recv_rejoined_world(rcv, true)
    }

    pub fn recv_rejoined_world(
        &mut self,
        rcv: &mut [u8],
        allow_learning: bool,
    ) -> io::Result<Option<RejoinedWorld>> {
        let previous_seq = self.expect_seq;
        self.recv_rejoined_world_if(rcv, |_, meta, seq| {
            seq >= previous_seq && (allow_learning || meta.phase != game_core::meta::MatchPhase::Learning)
        })
    }

    /// Apply the caller's baseline and phase policy before committing the frame baseline or slot.
    pub fn recv_rejoined_world_if(
        &mut self,
        rcv: &mut [u8],
        accepts: impl FnOnce(&game_core::world::World, &game_core::meta::MatchState, u64) -> bool,
    ) -> io::Result<Option<RejoinedWorld>> {
        self.recv_rejoined_with(rcv, |bytes, seq, index, _| {
            let (world, meta) = game_core::world_ser::snapshot_from_bytes(bytes)?;
            (usize::from(index) < world.players.len() && accepts(&world, &meta, seq))
                .then_some(RejoinedWorld { world, meta, seq, index })
        })
    }

    /// Decode a targeted baseline only once its matching Resync is present.
    /// Validate the payload, sequence, world slot and uplink slot together.
    /// A rejected candidate must not move the cursor or rebind our identity.
    pub fn recv_rejoined_with<R>(
        &mut self,
        rcv: &mut [u8],
        decode: impl FnOnce(&[u8], u64, u8, u8) -> Option<R>,
    ) -> io::Result<Option<R>> {
        self.pump_inbox(rcv)?;
        let Some(snapshot) = self.inbox.targeted_snapshot.as_ref() else { return Ok(None); };
        let seq = snapshot.seq;
        let index = snapshot.index;
        let uplink_slot = snapshot.uplink_slot;
        let Some(&(_, barrier)) = self.inbox.resync.iter().find(|(baseline, _)| *baseline == seq) else {
            return Ok(None);
        };
        let decoded = decode(&snapshot.bytes, seq, index, uplink_slot);
        self.inbox.targeted_snapshot = None;
        let Some(restored) = decoded else {
            // A corrected reply at the same sequence needs a new barrier.
            self.inbox.resync.retain(|(baseline, _)| *baseline != seq);
            return Ok(None);
        };
        self.commit_resync(seq, barrier);
        self.set_my_index(uplink_slot);
        Ok(Some(restored))
    }

    /// 尝试收 host 回给重连者的整场快照：返回 `Some((world_bytes, seq))`；当前没有则 None。
    pub fn recv_snapshot(&mut self, rcv: &mut [u8]) -> io::Result<Option<(Vec<u8>, u64, u8)>> {
        self.pump_inbox(rcv)?;
        // A periodic broadcast must not overwrite a directed reconnect reply.
        let snapshot = self.inbox.targeted_snapshot.take()
            .or_else(|| self.inbox.broadcast_snapshot.take());
        Ok(snapshot.map(|snapshot| {
            debug_assert_eq!(snapshot.from, self.host);
            if self.inbox.broadcast_snapshot.as_ref().is_some_and(|s| s.seq <= snapshot.seq) {
                self.inbox.broadcast_snapshot = None;
            }
            self.inbox.selected_snapshot = Some(snapshot.seq);
            (snapshot.bytes, snapshot.seq, snapshot.index)
        }))
    }

    /// 配置/等待期专用：只 pump 回调并缓存 host 广播的 FRAME 到 `pending`，但**不推进 `expect_seq`**、不步进世界。
    /// 返回 `Ok(true)` 表示收到了 ≥ expect 的新帧（即 host 已开始产帧，本端可据此进入对局）。
    /// 与 `step_frame` 的区别：`step_frame` 收帧后还会 `try_advance` 更新 `expect_seq`（配合步进 world）；
    /// 而配置期我们只想让连接保活、且不把 `expect_seq` 前冲（否则进入对局后 start 锚点错位 → world 与 host 分叉）。
    pub fn pump_frames(&mut self, rcv: &mut [u8]) -> io::Result<bool> {
        self.pump_inbox(rcv)?;
        Ok(self.pending.iter().any(|(seq, _, _)| *seq >= self.expect_seq))
    }

    /// 从 transport 收一个 FRAME：入 pending 并尝试消费连续帧。
    /// 返回 `Ok(Some(entries))` 表示推进了一帧；`Ok(None)` 表示当前无可用帧（未推进）。
    pub fn step_frame(&mut self, rcv: &mut [u8]) -> io::Result<Option<FrameData>> {
        self.step_frame_with_host_activity(rcv).map(|(frame, _)| frame)
    }

    /// Reports fresh, accepted traffic from the current host even when there is no frame to apply.
    pub fn step_frame_with_host_activity(&mut self, rcv: &mut [u8]) -> io::Result<(Option<FrameData>, bool)> {
        let host_activity = self.pump_inbox(rcv)?;
        // A handed-out snapshot must be paired with Resync before frames advance.
        if self.inbox.selected_snapshot.is_some() { return Ok((None, host_activity)); }
        Ok((self.try_advance(), host_activity))
    }

    /// 学习期专用：排空 transport 收包（缓存快照/在线集/暂停视图/状态哈希/Takeover），**不推进帧、不 step 世界**；
    /// 返回是否收到了来自 host 的**任意**包（学习期存活判定——学习期没有帧可数，只能用“是否还在收 host 包”；
    /// 星形拓扑下 client 只与 host 直连，故“收不到 host 包”≈“host 真掉线”）。
    pub fn pump_learning(&mut self, rcv: &mut [u8]) -> io::Result<bool> {
        self.pump_inbox(rcv)
    }

    /// 处理 host 广播的 `Resync`：把本端起点 seq 对齐到该 seq（配合快照重建后使用）。
    /// 返回是否收到并应用了 Resync。
    pub fn apply_resync(&mut self, rcv: &mut [u8]) -> io::Result<bool> {
        self.pump_inbox(rcv)?;
        if self.inbox.resync.is_empty() { return Ok(false); }
        let Some(snapshot_seq) = self.inbox.selected_snapshot else {
            // A broadcast caused by another client's rejoin cannot move our World.
            return Ok(false);
        };
        let Some(&(seq, barrier)) = self.inbox.resync.iter().find(|(seq, _)| *seq == snapshot_seq) else {
            return Err(io::Error::new(io::ErrorKind::InvalidData,
                "Resync baseline does not match the delivered snapshot"));
        };
        self.commit_resync(seq, barrier);
        Ok(true)
    }

    fn commit_resync(&mut self, seq: u64, barrier: u64) {
        // Only post-barrier frames belong to the recovery chain, even if an old
        // frame has the same seq. The transport carries no explicit epoch.
        self.pending.retain(|(s, _, arrival)| *s >= seq && *arrival > barrier);
        self.inbox.match_hashes.retain(|&(_, s, _, at)| s >= seq && at > barrier);
        self.state_hashes.clear();
        self.expect_seq = seq;
        self.req_frame_seq = None;
        self.req_frame_wait = 0;
        self.inbox.resync.retain(|(_, arrival)| *arrival > barrier);
        self.inbox.selected_snapshot = None;
        if !self.pending.iter().any(|(s, _, _)| *s == seq) {
            // No successor is required to reveal a missing final frame.
            self.req_frame_seq = Some(seq);
            // The baseline is committed. A failed send must not prevent the
            // caller from installing the matching World. step_frame retries.
            let _ = self.request_frame(seq);
        }
    }

    fn try_advance(&mut self) -> Option<FrameData> {
        // 若 pending 里的最小 seq == expect → 推进它 + 后续连续帧。
        while !self.pending.is_empty() {
            let min_seq = self.pending[0].0;
            if min_seq == self.expect_seq {
                let (_, entries, _) = self.pending.pop_front().unwrap();
                let ret = Some(entries);
                // 期望下一帧。
                self.expect_seq += 1;
                // Fix1：推进成功 → 清掉“当前缺口”记录，下一个新缺口可**立即**发请求。
                self.req_frame_seq = None;
                self.req_frame_wait = 0;
                // 若缓冲里现在是连续的下一帧，循环继续消费（一帧步进只返回一帧？见下）。
                // 设计：step_frame 每调用推进一帧；但缓冲里的连续帧可由后续 step_frame 继续消费。
                // 这里我们返回最新推进的一帧。为简单，只在 expect==min 时推一帧。
                return ret;
            } else if min_seq < self.expect_seq {
                // 过时帧，丢弃。
                self.pending.pop_front();
            } else {
                // min_seq > expect_seq：有缺口，需补发。
                // 此时不应推进（保证严格按序）。如果缺口缓存里已有 >expect 的帧，说明丢了 expect 那帧。
                //
                // Fix1（**节流**）：原先每次 `step_frame` 都发一条 `ReqFrame`（~60 条/秒），链路拥塞时
                // 会反过来加压（host 每收一条就回一帧）。现改为：
                //   - **新缺口**（`expect_seq` 变化）→ **立即**请求一次（不牺牲首次恢复延迟）；
                //   - 同一缺口 → 每 `REQ_FRAME_EVERY` 次调用（≈0.25s）最多一次；
                //   - **不放弃**：持续低频重试（UDP 不可靠，靠重试补包；Steam 侧真补不到时由上层 3s 静默→探测/Resync 兜底）。
                if self.req_frame_seq != Some(self.expect_seq) {
                    self.req_frame_seq = Some(self.expect_seq);
                    self.req_frame_wait = 0;
                    let _ = self.request_frame(self.expect_seq);
                } else {
                    self.req_frame_wait = self.req_frame_wait.saturating_add(1);
                    if self.req_frame_wait >= REQ_FRAME_EVERY {
                        self.req_frame_wait = 0;
                        let _ = self.request_frame(self.expect_seq);
                    }
                }
                return None;
            }
        }
        // Recovery can have an empty inbox with no successor to reveal a gap.
        // Preserve the existing bounded ReqFrame cadence even if that first
        // request or its reply was lost (notably on UDP).
        if self.req_frame_seq == Some(self.expect_seq) {
            self.req_frame_wait = self.req_frame_wait.saturating_add(1);
            if self.req_frame_wait >= REQ_FRAME_EVERY {
                self.req_frame_wait = 0;
                let _ = self.request_frame(self.expect_seq);
            }
        }
        None
    }

    pub fn expect_seq(&self) -> u64 {
        self.expect_seq
    }

    pub fn early_rejoin_count(&self) -> u32 {
        self.inbox.early_rejoins
    }

    /// 已收但尚未按序推进的帧数（诊断：区分“帧根本未到”与“本地落后/追赶快进”）。
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// 只读访问底层传输（诊断用，如取 `send_stats()`）。
    pub fn transport_ref(&self) -> &T {
        &self.transport
    }

    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }
}

#[cfg(test)]
#[path = "lockstep/dispatch_tests.rs"]
mod dispatch_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::net::SocketAddr;
    use std::rc::Rc;

    /// 内存双端 transport：两端各自有 inbox，send 投到对端 inbox，模拟本机 UDP 即时投递。
    /// `drop_seqs` 表示「首次广播该 seq 帧时丢弃」，用于模拟丢包（补发时不再丢）。
    struct FakeTransport {
        inbox: Rc<RefCell<std::collections::VecDeque<Vec<u8>>>>,
        peer_inbox: Rc<RefCell<std::collections::VecDeque<Vec<u8>>>>,
        peer_addr: SocketAddr,
        drop_seqs: Vec<u64>,
    }

    impl Transport for FakeTransport {
        fn send_to(&mut self, buf: &[u8], _peer: &Peer) -> io::Result<usize> {
            if let Some(pkt) = Packet::decode(buf) {
                if let Packet::Frame { seq, .. } = pkt {
                    let drop = self.drop_seqs.iter().any(|s| *s == seq);
                    // 只丢第一次；后续（补发）放行。
                    self.drop_seqs.retain(|s| *s != seq);
                    if drop {
                        return Ok(buf.len());
                    }
                }
            }
            self.peer_inbox.borrow_mut().push_back(buf.to_vec());
            Ok(buf.len())
        }
        fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<Option<(usize, Peer)>> {
            match self.inbox.borrow_mut().pop_front() {
                Some(bytes) if bytes.len() <= buf.len() => {
                    buf[..bytes.len()].copy_from_slice(&bytes);
                    Ok(Some((bytes.len(), Peer::Udp(self.peer_addr))))
                }
                Some(_) => Ok(None),
                None => Ok(None),
            }
        }
        fn local(&self) -> Peer {
            Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
        }
    }

    /// 建一对 host(client_seq_base=1) 与 client 的假 transport。
    fn pair() -> (FakeTransport, FakeTransport) {
        let host_inbox = Rc::new(RefCell::new(std::collections::VecDeque::new()));
        let client_inbox = Rc::new(RefCell::new(std::collections::VecDeque::new()));
        let host_peer = SocketAddr::from(([127, 0, 0, 1], 4000));
        let client_peer = SocketAddr::from(([127, 0, 0, 1], 4001));
        let ht = FakeTransport {
            inbox: host_inbox.clone(),
            peer_inbox: client_inbox.clone(),
            peer_addr: client_peer,
            drop_seqs: Vec::new(),
        };
        let ct = FakeTransport {
            inbox: client_inbox.clone(),
            peer_inbox: host_inbox.clone(),
            peer_addr: host_peer,
            drop_seqs: Vec::new(),
        };
        (ht, ct)
    }

    /// host 收齐 client 输入 + 自身输入后应产帧；client 按序推进。
    #[test]
    fn host_emit_and_client_advance_in_order() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true); // host=0 + client1
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 4096];

        for i in 0..5u8 {
            // client 上行 → host 收 → host 产帧 → client 收帧推进。
            cli.send_input(&[i]).unwrap();
            host.poll(&mut rcv);
            host.set_local_input(Some(vec![i + 100]));
            let (seq, _) = host.try_emit().expect("host 应收齐后逐帧产 seq");
            assert_eq!(seq, i as u64, "host 应逐帧产 seq");
            let advanced = cli.step_frame(&mut rcv).unwrap();
            assert!(advanced.is_some(), "client 应收帧推进");
        }
        assert_eq!(cli.expect_seq(), 5, "client 应已按序推进 5 帧");
    }

    /// 固定节拍 + held：某端本 tick 无新输入时，host 用其**上一条输入的连续量**，
    /// **丢弃离散动作**（避免重复施法）；且 host 不会因缺输入返回 None（不停摆）。
    #[test]
    fn host_holds_continuous_input_when_client_silent() {
        use game_core::fix::{Fix64, Vec2};
        use game_core::skill::SkillId;
        use game_core::world::PlayerInput;
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true); // host=0 + client1
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 4096];
        let target = Vec2::new(Fix64::from_num(7.0), Fix64::ZERO);
        let fresh = game_core::netcode::encode_player_input(&PlayerInput {
            set_target: Some(target),
            cast: Some((SkillId::Rock, None)),
            ..Default::default()
        });
        cli.send_input(&fresh).unwrap();
        host.poll(&mut rcv);
        host.set_local_input(Some(vec![1]));
        let (seq0, e0) = host.try_emit().expect("固定节拍：应产帧");
        assert_eq!(seq0, 0);
        let c0 = e0.iter().find(|(i, _)| *i == 1).map(|(_, b)| b.clone()).unwrap();
        let pi0 = game_core::netcode::decode_player_input(&c0).unwrap();
        assert_eq!(pi0.cast, Some((SkillId::Rock, None)), "新输入应带上施法");

        // 不再发输入：held → 保留移动目标、丢弃施法。
        host.set_local_input(Some(vec![2]));
        let (seq1, e1) = host.try_emit().expect("缺输入也应产帧（held/default，不停摆）");
        assert_eq!(seq1, 1);
        let c1 = e1.iter().find(|(i, _)| *i == 1).map(|(_, b)| b.clone()).unwrap();
        let pi1 = game_core::netcode::decode_player_input(&c1).unwrap();
        assert_eq!(pi1.set_target, Some(target), "held 应保留移动目标（连续量）");
        assert_eq!(pi1.cast, None, "held 应丢弃离散施法（避免重复施法）");
    }

    #[test]
    fn room_state_keeps_one_chain_action_before_new_movement() {
        use game_core::{fix::{Fix64, Vec2}, netcode::{decode_player_input, encode_player_input}, skill::SkillId, world::PlayerInput};
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true);
        let peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut client = ClientLockstep::new(ct, 1, peer);
        let target = Vec2::new(Fix64::from_num(9), Fix64::ZERO);
        let chain_action = Some((SkillId::S031, None));
        for input in [
            PlayerInput { cast: chain_action, clear_queue: true, ..Default::default() },
            PlayerInput { set_target: Some(target), ..Default::default() },
        ] {
            client.send_room_state(true, false, &encode_player_input(&input)).unwrap();
        }
        host.poll(&mut [0; 4096]);
        for (cast, move_to, clear) in [(chain_action, None, true), (None, Some(target), false), (None, Some(target), false)] {
            let (_, frame) = host.try_emit().unwrap();
            let input = decode_player_input(&frame[1].1).unwrap();
            assert_eq!((input.cast, input.set_target, input.clear_queue), (cast, move_to, clear));
        }
    }

    #[test]
    fn room_state_preserves_action_before_new_movement() {
        use game_core::{fix::{Fix64, Vec2}, netcode::{decode_player_input, encode_player_input}, world::PlayerInput};
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true);
        let peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut client = ClientLockstep::new(ct, 1, peer);
        let click = Vec2::new(Fix64::from_num(7), Fix64::ZERO);
        let newer = Vec2::new(Fix64::from_num(9), Fix64::ZERO);
        for input in [
            PlayerInput { set_target: Some(click), phoenix_order: true, ..Default::default() },
            PlayerInput { set_target: Some(newer), ..Default::default() },
        ] {
            client.send_room_state(true, false, &encode_player_input(&input)).unwrap();
        }
        host.poll(&mut [0; 4096]);
        for (target, phoenix) in [(click, true), (newer, false), (newer, false)] {
            let (_, frame) = host.try_emit().unwrap();
            let input = decode_player_input(&frame[1].1).unwrap();
            assert_eq!((input.set_target, input.phoenix_order), (Some(target), phoenix));
        }
    }

    #[test]
    fn room_state_actions_keep_order_and_local_actions_are_not_held() {
        use game_core::{fix::{Fix64, Vec2}, netcode::{decode_player_input, encode_player_input}, player::Cmd, world::PlayerInput};
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true);
        let peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut client = ClientLockstep::new(ct, 1, peer);
        let point = Vec2::new(Fix64::from_num(7), Fix64::ZERO);
        let stop = PlayerInput { clear_queue: true, stop_move: true, ..Default::default() };
        let queue = PlayerInput { queued: vec![Cmd::Move(point)], ..Default::default() };
        host.set_local_input(Some(encode_player_input(&stop)));
        for input in [&stop, &queue, &queue] {
            client.send_room_state(true, false, &encode_player_input(input)).unwrap();
        }
        host.poll(&mut [0; 4096]);
        for (seq, expected) in [&stop, &queue, &queue, &PlayerInput::default()].into_iter().enumerate() {
            let (_, frame) = host.try_emit().unwrap();
            assert_eq!(frame[1].1, encode_player_input(expected));
            let local = decode_player_input(&frame[0].1).unwrap();
            assert_eq!((local.clear_queue, local.stop_move), (seq == 0, seq == 0));
            let mut rcv = [0; 4096];
            assert_eq!(client.step_frame(&mut rcv).unwrap(), Some(frame));
            assert_eq!(client.expect_seq(), seq as u64 + 1);
        }
    }

    #[test]
    fn buffered_actions_do_not_carry_into_a_new_round_or_rejoin() {
        use game_core::{netcode::encode_player_input, world::PlayerInput};
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true);
        let peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut client = ClientLockstep::new(ct, 1, peer);
        let stop = encode_player_input(&PlayerInput { stop_move: true, ..Default::default() });
        client.send_room_state(true, false, &stop).unwrap();
        host.poll(&mut [0; 4096]);
        host.mark_dropped(1);
        client.send_room_state(true, false, &default_input_bytes()).unwrap();
        host.poll(&mut [0; 4096]);
        assert_eq!(host.try_emit().unwrap().1[1].1, default_input_bytes());

        host.set_local_input(Some(stop.clone()));
        client.send_room_state(true, false, &stop).unwrap();
        host.poll(&mut [0; 4096]);
        host.reset_round_inputs();
        assert_eq!(host.try_emit().unwrap().1, vec![(0, default_input_bytes()), (1, default_input_bytes())]);
    }

    #[test]
    fn audit_held_input_does_not_repeat_phoenix_order() {
        use game_core::fix::{Fix64, Vec2};
        use game_core::world::PlayerInput;
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true);
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 4096];
        let target = Vec2::new(Fix64::from_num(7), Fix64::ZERO);
        let input = game_core::netcode::encode_player_input(&PlayerInput {
            set_target: Some(target), phoenix_order: true, ..Default::default()
        });
        cli.send_input(&input).unwrap();
        host.poll(&mut rcv);
        let (_, first) = host.try_emit().unwrap();
        let fresh = game_core::netcode::decode_player_input(&first.iter().find(|(i, _)| *i == 1).unwrap().1).unwrap();
        assert!(fresh.phoenix_order);
        let (_, second) = host.try_emit().unwrap();
        let held = game_core::netcode::decode_player_input(&second.iter().find(|(i, _)| *i == 1).unwrap().1).unwrap();
        assert_eq!(held.set_target, Some(target));
        assert!(!held.phoenix_order, "AUDIT_PHOENIX_EDGE_REPEAT: held 输入不应重复新点地指令");
    }

    #[test]
    fn timeshift_ignores_a_held_lockstep_target_until_a_new_click() {
        use game_core::fix::{Fix64, Vec2};
        use game_core::netcode::{decode_player_input, encode_player_input};
        use game_core::skill::SkillId;
        use game_core::world::{PlayerInput, World};
        use game_core::world_ser::world_to_bytes;

        let (ht, ct) = pair();
        let host_peer = Peer::Udp(ct.peer_addr);
        let mut host = HostLockstep::new(ht, 2, true);
        let mut client = ClientLockstep::new(ct, 1, host_peer);
        let mut buf = [0; 4096];
        let dt = Fix64::from_num(1.0 / 64.0);
        let mut world = World::new(2, 956);
        world.sandbox = true;
        world.obstacles.clear();
        world.ice.clear();
        world.players[0].pos = Vec2::new(Fix64::ZERO, Fix64::from_num(500));
        world.players[1].pos = Vec2::ZERO;
        let mut replica = world.clone();

        let mut tick = |world: &mut World, input: Option<PlayerInput>| {
            if let Some(input) = input {
                client.send_room_state(true, false, &encode_player_input(&input)).unwrap();
            }
            host.poll(&mut buf);
            let (_, frame) = host.try_emit().unwrap();
            let received = client.step_frame(&mut buf).unwrap().unwrap();
            assert_eq!(frame, received);
            for (world, entries) in [(world, frame), (&mut replica, received)] {
                let mut inputs = vec![PlayerInput::default(); 2];
                for (slot, bytes) in entries {
                    inputs[usize::from(slot)] = decode_player_input(&bytes).unwrap();
                }
                world.step(inputs, dt);
            }
        };

        tick(&mut world, Some(PlayerInput { cast: Some((SkillId::S006, None)), ..Default::default() }));
        let anchor = world.players[1].rewind.expect("client cast must arm TimeShift").pos;
        for _ in 0..30 {
            tick(&mut world, None);
        }
        let target = Vec2::new(Fix64::from_num(2500), Fix64::ZERO);
        let click = PlayerInput { set_target: Some(target), phoenix_order: true, ..Default::default() };
        tick(&mut world, Some(click.clone()));
        assert_eq!(world.players[1].move_target, Some(target));
        for _ in 0..240 {
            if world.players[1].rewind.is_none() {
                break;
            }
            tick(&mut world, None);
        }
        assert!(world.players[1].rewind.is_none());
        for _ in 0..6 {
            tick(&mut world, None);
        }
        assert_eq!(world.players[1].pos, anchor);
        assert!(world.players[1].move_target.is_none());

        tick(&mut world, Some(click));
        assert_eq!(world.players[1].move_target, Some(target));
        assert!(world.players[1].pos.x > anchor.x);
        assert_eq!(world_to_bytes(&world), world_to_bytes(&replica));
    }

    #[test]
    fn audit_host_rejects_other_players_input_index() {
        struct SteamPeerTransport(FakeTransport);
        impl Transport for SteamPeerTransport {
            fn send_to(&mut self, buf: &[u8], peer: &Peer) -> io::Result<usize> { self.0.send_to(buf, peer) }
            fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<Option<(usize, Peer)>> {
                Ok(self.0.recv_from(buf)?.map(|(n, _)| (n, Peer::Steam { id: 100, conn: None })))
            }
            fn local(&self) -> Peer { Peer::Steam { id: 300, conn: None } }
        }
        let (ht, mut ct) = pair();
        let mut host = HostLockstep::new(SteamPeerTransport(ht), 3, true);
        host.set_client_identities(&[Some(100), Some(200)]);
        let mut rcv = [0u8; 4096];
        ct.send_to(&Packet::Input { index: 1, bytes: vec![1] }.encode(), &Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)))).unwrap();
        host.poll(&mut rcv);
        ct.send_to(&Packet::Input { index: 2, bytes: vec![2] }.encode(), &Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)))).unwrap();
        host.poll(&mut rcv);
        assert!(host.client_peers[1].is_none(), "同一来源不应占用另一玩家的槽位");
    }

    #[test]
    fn audit_host_rejects_leave_for_another_identity() {
        struct SteamPeerTransport(FakeTransport);
        impl Transport for SteamPeerTransport {
            fn send_to(&mut self, buf: &[u8], peer: &Peer) -> io::Result<usize> { self.0.send_to(buf, peer) }
            fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<Option<(usize, Peer)>> {
                Ok(self.0.recv_from(buf)?.map(|(n, _)| (n, Peer::Steam { id: 100, conn: None })))
            }
            fn local(&self) -> Peer { Peer::Steam { id: 300, conn: None } }
        }
        let (ht, mut ct) = pair();
        let mut host = HostLockstep::new(SteamPeerTransport(ht), 3, true);
        host.set_client_identities(&[Some(100), Some(200)]);
        let mut rcv = [0u8; 4096];
        ct.send_to(&Packet::Leave { identity: 200 }.encode(), &Peer::Steam { id: 300, conn: None }).unwrap();
        host.poll(&mut rcv);
        assert_eq!(host.presence[1], Presence::Online, "SteamID 100 must not mark SteamID 200 as departed");
    }

    /// 丢帧自愈：host 首次广播 seq=1 时被丢，client 应收齐逐帧推进（请求补发）。
    #[test]
    fn client_recovers_missing_frame_via_request() {
        let (mut ht, ct) = pair();
        ht.drop_seqs = vec![1]; // host 首次广播 seq1 丢包
        let mut host = HostLockstep::new(ht, 2, true);
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 4096];

        // 驱动多轮，让 client 请求缺失帧、host 补发，直到 client 追平 5 帧。
        for round in 0..40 {
            // 每轮：client 发输入 → host 收 → host 产帧 → client 尽量消费缓冲。
            cli.send_input(&[round as u8]).unwrap();
            host.poll(&mut rcv);
            host.set_local_input(Some(vec![round as u8 + 100]));
            let _ = host.try_emit();
            // client 反复 step，直到本次缓冲耗尽（step_frame 返回 None 表示本轮无新推进）。
            while cli.step_frame(&mut rcv).unwrap().is_some() {
                // host 需要处理 client 可能发出的 REQ_FRAME。
                // 注意：这里 client 推进时可能触发 request；下一轮 host.poll 会收到并补发。
            }
            if cli.expect_seq() >= 5 {
                break;
            }
        }
        assert!(cli.expect_seq() >= 5, "丢帧后 client 应依靠请求补发追平（实际推进 seq {}", cli.expect_seq());
    }

    /// 就绪往返（可撤销）：client 发 PlayerReady(true) → host 收到 → client_ready/all_clients_ready；
    /// 再发 PlayerReady(false) → 取消就绪 → all_clients_ready 反悔。
    #[test]
    fn ready_state_roundtrip_toggles_withdrawable() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true); // host=0 + client1
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 4096];

        // 默认未就绪。
        assert!(!host.client_ready(1));
        assert!(!host.all_clients_ready());
        // client 就绪 → host 收到。
        cli.send_ready_state(true).unwrap();
        host.poll(&mut rcv);
        assert!(host.client_ready(1));
        assert!(host.all_clients_ready());
        // 取消就绪（可撤销）→ host 收到 → 全体不再就绪。
        cli.send_ready_state(false).unwrap();
        host.poll(&mut rcv);
        assert!(!host.client_ready(1));
        assert!(!host.all_clients_ready());
    }

    /// 房间「在场 + 就绪」流程（每帧持续上行）：client 每帧发输入（在场信号）+ 就绪状态；
    /// host 要求「所有 client 在场（saw_all_clients）&& 全体就绪」才判定 ready；每帧广播 RosterReady 供各端显示。
    #[test]
    fn room_flow_presence_and_ready_and_roster() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true); // host=0 + client1
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 4096];

        // 初始：client 未在场未就绪 → host 不能判 ready。
        assert!(!host.saw_all_clients());
        assert!(!host.all_clients_ready());

        // 模拟客户端房间阶段每帧：上行输入（在场）+ 上报就绪。
        cli.send_input(&[7]).unwrap();
        cli.send_ready_state(true).unwrap();
        host.poll(&mut rcv);

        // 客户端已在场且就绪；host 自身就绪时即可判定全体 ready。
        assert!(host.saw_all_clients(), "client 每帧上行输入后 host 应看到其在场");
        assert!(host.all_clients_ready());
        assert!(host.client_ready(1));

        // host 每帧广播 RosterReady 供 client 显示 → client 应收包含槽 0(host)+槽1(client) 的就绪快照。
        host.broadcast_roster_ready(true, 0);
        let (entries, manual_ms) = cli.recv_roster_ready(&mut rcv).unwrap().expect("client 应收 RosterReady");
        assert_eq!(entries, vec![(0, true), (1, true)]);
        assert_eq!(manual_ms, 0, "未手动倒计时时 manual_ms=0");

        // 不满员手动倒计时：host 按回车后随心跳广播剩余毫秒，client 应收同一数值（跨端同步）。
        host.broadcast_roster_ready(true, 3200);
        let (_, manual_ms) = cli.recv_roster_ready(&mut rcv).unwrap().expect("client 应收 RosterReady");
        assert_eq!(manual_ms, 3200, "client 应收 host 广播的手动倒计时剩余毫秒");

        // 取消就绪（可撤销）：client 发 PlayerReady(false) → host 不再判全体 ready。
        cli.send_ready_state(false).unwrap();
        host.poll(&mut rcv);
        assert!(!host.all_clients_ready());

        // 广播再发时，client 应看到槽 0 就绪、槽 1 取消；取消后手动倒计时重置为 0。
        host.broadcast_roster_ready(true, 0);
        let (entries, manual_ms) = cli.recv_roster_ready(&mut rcv).unwrap().expect("client 应收 RosterReady");
        assert_eq!(entries, vec![(0, true), (1, false)]);
        assert_eq!(manual_ms, 0);
    }

    /// 房间「合包」：client 用 `send_room_state(ready, input)` 单包上行，host 一次更新「在场 + 就绪」。
    #[test]
    fn room_state_bundle_sets_both_presence_and_ready() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true);
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 4096];

        assert!(!host.saw_all_clients());
        assert!(!host.all_clients_ready());

        // client 房间阶段单包上行：就绪 + 在场。
        cli.send_room_state(true, false, &[7, 8, 9]).unwrap();
        host.poll(&mut rcv);

        assert!(host.saw_all_clients(), "RoomState 应同时标记在场");
        assert!(host.all_clients_ready(), "RoomState 应同时标记就绪");
        assert!(host.client_ready(1));
        assert!(!host.client_build_done(1), "未上报 build_done 应为 false");

        // 取消就绪（可撤销）：再发 ready=false。
        cli.send_room_state(false, false, &[7, 8, 9]).unwrap();
        host.poll(&mut rcv);
        assert!(!host.all_clients_ready());
        assert!(host.saw_all_clients(), "在场信号应保持");
    }

    /// 房间「合包」的 build_done：client 上报 build_done=true → host 判定该端已配完；也可重置收集。
    #[test]
    fn room_state_build_done_gates_config_gather() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true);
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 4096];

        assert!(!host.all_clients_build_done());
        cli.send_room_state(true, true, &[7, 8, 9]).unwrap();
        host.poll(&mut rcv);
        assert!(host.client_build_done(1), "上报 build_done=true 后应置位");
        assert!(host.all_clients_build_done(), "全部 client 配完");
        assert_eq!(host.build_done_clients_count(), 1);

        // 重置（进入下一阶段重新收集）。
        host.reset_clients_build_done();
        assert!(!host.all_clients_build_done());
    }

    /// 配置期 keepalive：`pump_frames` 只缓存不推进 expect_seq（host 已产帧时能感知开始，但锚点不错位）。
    #[test]
    fn client_pump_frames_caches_without_advancing_expect() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true); // host=0 + client1
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 4096];

        // host 产一帧（需要 local + 全部 client 输入）。
        host.set_local_input(Some(vec![1, 2, 3]));
        cli.send_room_state(true, true, &[9, 9, 9]).unwrap();
        host.poll(&mut rcv);
        let emitted = host.try_emit().expect("应能产第一帧");
        let seq0 = emitted.0;
        assert_eq!(seq0, 0);

        // 配置期 client 用 pump_frames：应感知到 host 已开始（返回 true），但 expect_seq 仍为 0。
        let mut prcv = [0u8; 4096];
        let got = cli.pump_frames(&mut prcv).expect("pump 不应出错");
        assert!(got, "pump_frames 应感知到 host 开始产帧");
        assert_eq!(cli.expect_seq(), 0, "pump_frames 不得推进 expect_seq");

        // 进入对局后 step_frame 才消费 seq=0，且 expect_seq 推进到 1。
        let frame = cli.step_frame(&mut prcv).expect("step 不应出错").expect("应从 pending 消费 seq=0");
        assert_eq!(cli.expect_seq(), 1);
        let n_ents = frame.len();
        assert_eq!(n_ents, 2, "首帧应含两端输入");
    }

    /// 房间入包单次排空分类：StartConfig 与 RosterReady 混在队列里也不会互吞，都能被正确识别。
    #[test]
    fn room_inbox_classifies_start_config_and_roster_together() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true);
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 4096];

        // host 广播：先 roster，再 StartConfig（模拟同一帧到件、且 roster 先到）。
        let roster_pkt = Packet::RosterReady { entries: vec![(0, true), (1, true)], manual_ms: 4200 };
        let start_pkt = Packet::StartConfig { seq: 0 };
        // 直接把两个包一次性投递给 client（借用 pair 的 transport 投递方向：cli 发→host；host 发需从 host 端投）。
        // 这里我们用 host 的 transport.send_to 会投到 client 的 peer_inbox。
        host.transport.send_to(&roster_pkt.encode(), &Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4001)))).unwrap();
        host.transport.send_to(&start_pkt.encode(), &Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4001)))).unwrap();

        let (got_cfg, roster) = cli.recv_room_inbox(&mut rcv).unwrap();
        assert!(got_cfg, "StartConfig 应被识别");
        let (entries, manual_ms) = roster.expect("RosterReady 也应被识别");
        assert_eq!(entries, vec![(0, true), (1, true)]);
        assert_eq!(manual_ms, 4200, "manual_ms 应随 RosterReady 一起分类返回");
    }

    /// 审计：配置等待期间房主离开通知应能交给迁移流程，不能被配置接收器吞掉。
    #[test]
    fn audit_cfg_wait_preserves_host_leave() {
        // 对照：相同的房主广播交给正常收帧流程时，离开通知可被取到。
        let (control_ht, control_ct) = pair();
        let mut control_host = HostLockstep::new(control_ht, 2, true);
        let host_peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut control_cli = ClientLockstep::new(control_ct, 1, host_peer);
        let mut rcv = [0u8; 4096];
        control_cli.send_room_state(true, false, &[0]).unwrap();
        control_host.poll(&mut rcv);
        control_host.broadcast_leave(42);
        control_cli.step_frame(&mut rcv).unwrap();
        assert_eq!(control_cli.take_host_left(), Some(42));

        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true);
        let mut cli = ClientLockstep::new(ct, 1, host_peer);

        cli.send_room_state(true, false, &[0]).unwrap();
        host.poll(&mut rcv); // 让 host 登记实际 client peer，复用主动离开的广播路径。
        host.broadcast_leave(42);
        assert!(cli.recv_cfg_all(&mut rcv).unwrap().is_none());
        cli.step_frame(&mut rcv).unwrap();
        assert_eq!(cli.take_host_left(), Some(42), "AUDIT_CFG_LEAVE_LOST: 配置等待不应丢失房主离开通知");
    }

    /// 审计：归队扫描快照时，先到的一次性配置广播不应丢失。
    #[test]
    fn audit_rejoin_preserves_config_broadcast_before_snapshot() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true);
        host.set_client_identities(&[Some(42)]);
        let host_peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut cli = ClientLockstep::new(ct, 1, host_peer);
        let mut rcv = [0u8; 256 * 1024];
        cli.send_room_state(true, false, &[0]).unwrap();
        host.poll(&mut rcv); // host 已知道这个 peer
        let world = game_core::world::World::new(2, 42);
        let mut meta = game_core::meta::MatchState::new(game_core::meta::MatchConfig::default(), &[0, 1], 8);
        meta.phase = game_core::meta::MatchPhase::Learning;
        meta.learn_remaining = 0.01;
        let snapshot = game_core::world_ser::pack_snapshot(&game_core::world_ser::world_to_bytes(&world), &meta);
        host.set_snapshot(snapshot, 0);

        let configs = vec![(0, vec![1]), (1, vec![2])];
        host.set_config_round(2);
        host.broadcast_cfgs(&configs);
        // 归队端先扫到配置，重连请求随后由 host 处理并应答快照。
        assert!(cli.rejoin_step(&mut rcv, 42, 0, 15).unwrap().is_none());
        host.poll(&mut rcv);
        let (snapshot, _, _) = cli.rejoin_step(&mut rcv, 42, 1, 15).unwrap().expect("应收到 host 快照");
        cli.apply_resync(&mut rcv).unwrap();
        let mut restored = game_core::world_ser::snapshot_meta_from_bytes(&snapshot).expect("快照包含有效 meta");
        assert_eq!(restored.phase, game_core::meta::MatchPhase::Learning);
        assert!(restored.tick_learning(0.02), "恢复的学习状态可进入战斗阶段");
        assert_eq!(restored.phase, game_core::meta::MatchPhase::Fighting);
        cli.set_config_round(restored.round);
        assert_eq!(cli.recv_cfg_all(&mut rcv).unwrap().map(|v| v.0), Some(configs), "AUDIT_REJOIN_CFG_LOST: 归队扫描不应丢弃配置广播");
    }

    /// 配置收集/广播：client 上报 PlayerCfg → host 收齐(含自身) → 广播 PlayerCfgAll → client 收到完整配置。
    #[test]
    fn host_gathers_cfgs_and_broadcasts_all() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true); // host=0 + client1
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 4096];

        // host 自己的配置（player 0）
        let host_cfg = vec![1, 0, 0, 2, 5]; // 任意字节（PlayerConfig 编码）
        host.set_local_cfg(host_cfg.clone());
        // client 上报配置（player 1）
        let client_cfg = vec![1, 0, 0, 3, 9];
        cli.send_cfg(&client_cfg).unwrap();
        host.poll_cfg(&mut rcv);

        // 未收齐时 collect_cfgs 应为 None（已设 host + client，这里应收齐）。
        let all = host.collect_cfgs().expect("host 与 client 配置应收齐");
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].0, 0);
        assert_eq!(all[0].1, host_cfg);
        assert_eq!(all[1].0, 1);
        assert_eq!(all[1].1, client_cfg);

        // host 广播 → client 收到完整配置
        host.broadcast_cfgs(&all);
        let (got, parts) = cli.recv_cfg_all(&mut rcv).unwrap().expect("client 应收 PlayerCfgAll");
        assert_eq!(parts, vec![0, 1], "参与列表应含 host 与 client 原 index");
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].0, 0);
        assert_eq!(got[0].1, host_cfg);
        assert_eq!(got[1].0, 1);
        assert_eq!(got[1].1, client_cfg);
    }

    /// Steam 配置→统一开战综合链路（修 1 的 net 侧）：
    /// client 上报 RoomState(build_done=true)+PlayerCfg，host 认齐 build_done → 收集 cfg + 广播 PlayerCfgAll →
    /// client 收到并应用 → host 产 seq=0 首帧 → client 收帧推进且 expect_seq 由 0 起（开战锚点一致）。
    /// 这锁死“所有端配完 → 统一开始”，消除“各端分别按 o 进对局不同步”。
    #[test]
    fn steam_config_gather_then_unified_start_identical() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true); // host=0 + client1
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 4096];

        // —— 配置阶段：client 每帧 RoomState(build_done=true, 在场输入) + send_cfg ——
        cli.send_room_state(true, true, &[7, 8, 9]).unwrap();
        host.poll(&mut rcv);
        assert!(host.all_clients_build_done(), "host 看到该 client 已配完");

        // host 进入配置同步：收 client cfg + 设自身 cfg → 收齐 → 广播。
        let host_cfg = vec![1, 0, 0, 2, 5];
        let client_cfg = vec![1, 0, 0, 3, 9];
        host.set_local_cfg(host_cfg.clone());
        cli.send_cfg(&client_cfg).unwrap();
        host.poll_cfg(&mut rcv);
        let all = host.collect_cfgs().expect("配置应收齐");
        assert_eq!(all.len(), 2);
        host.broadcast_cfgs(&all);
        let (got, _parts) = cli.recv_cfg_all(&mut rcv).unwrap().expect("client 应收 PlayerCfgAll");
        assert_eq!(got.len(), 2);

        // —— 开战：host 产 seq=0 首帧（统一开始信号），client 严格从 expect_seq=0 推进 ——
        assert_eq!(cli.expect_seq(), 0, "开战前 client 锚点应为 0");
        host.set_local_input(Some(vec![1, 2, 3]));
        let emitted = host.try_emit().expect("host 应能产首帧");
        assert_eq!(emitted.0, 0, "首帧 seq 应为 0");
        assert_eq!(emitted.1.len(), 2, "首帧应含两端输入");

        // client 用 pump（不推进）+ step_frame（推进）：首帧入 pending 后按序消费 seq=0。
        let got_frame = cli.pump_frames(&mut rcv).expect("pump 不应出错");
        assert!(got_frame, "应该收到 host 首帧");
        assert_eq!(cli.expect_seq(), 0, "pump 不得推进 expect_seq");
        let frame = cli.step_frame(&mut rcv).expect("step 不应出错").expect("应从 pending 消费 seq=0");
        assert_eq!(cli.expect_seq(), 1, "开战后推进到 seq=1");
        assert_eq!(frame.len(), 2);
    }

    /// Steam host 在 HostGather 阶段把“心跳收包”与“配置收集”同一批次处理时不吞 PlayerCfg：
    /// client 每帧 RoomState(心跳) + PlayerCfg(配置) 混批上行，host 先 `poll`（保活/收心跳）再 `poll_cfg`（收配置）；
    /// 若 `poll` 把 PlayerCfg 当无关包丢弃，则 poll_cfg 收不到、host 永远收不齐配置 → 卡在配置同步。
    /// 锁死 `poll` 必须把 PlayerCfg 一并记进 `cfgs`（与 poll_cfg 同语义）。
    #[test]
    fn host_poll_does_not_swallow_player_cfg_from_heartbeat_batch() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true); // host=0 + client1
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 8192];

        // 模拟 ClientWait 阶段 client 每帧：RoomState(心跳, build_done=true) + PlayerCfg(我的配置)。
        let client_cfg = vec![1, 0, 0, 3, 9];
        let host_cfg = vec![1, 0, 0, 2, 5];
        host.set_local_cfg(host_cfg);
        for _ in 0..3 {
            // 同帧先心跳后配置（P2P 下二者可能混在同一批次到达）。
            cli.send_room_state(true, true, &[7, 8, 9]).unwrap();
            cli.send_cfg(&client_cfg).unwrap();
            // host 的 HostGather：先 poll（收心跳保活 + 不应吞 cfg），再 poll_cfg（收集配置）。
            host.poll(&mut rcv);
            host.poll_cfg(&mut rcv);
        }
        // 配置必须被完整收进 cfgs（即便 host 每帧先 poll 再 poll_cfg）。
        assert!(host.all_cfgs(), "poll 不吞 PlayerCfg 时 host 应收齐配置");
        let all = host.collect_cfgs().expect("配置应收齐");
        assert_eq!(all.len(), 2);
        assert!(all.iter().any(|(i, b)| *i == 1 && *b == client_cfg), "client 的 PlayerCfg 应被记录");
    }

    /// 掉线离场（切片1）：client 掉线后，host 用默认输入占位照常产帧（不再等它），不卡全队。
    #[test]
    fn host_continues_after_client_dropped() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true); // host=0 + client1
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 4096];

        // 掉线前：client 参与，host 应收齐产帧。
        for i in 0..3u8 {
            let inp = game_core::netcode::encode_player_input(&game_core::world::PlayerInput {
                set_target: Some(game_core::fix::Vec2::new(i.into(), 0.into())),
                ..Default::default()
            });
            cli.send_input(&inp).unwrap();
            host.poll(&mut rcv);
            host.set_local_input(Some(vec![i + 100]));
            assert!(host.try_emit().is_some(), "掉线前应收齐产帧");
        }

        // 标记 client1 掉线：此后 host 不再等它，用默认输入占位照常产帧。
        host.mark_dropped(1);
        let before = host.next_seq();
        for _ in 0..10 {
            host.set_local_input(Some(vec![7]));
            assert!(host.try_emit().is_some(), "掉线后 host 应继续产帧（不因缺 client 卡死）");
        }
        assert!(host.next_seq() > before, "掉线后 host 应持续前进");
    }

    /// 回归（2026-10-08 真机）：主机迁移后旧 host 掉线，回合间 `HostGather` 不应再等它的 cfg。
    #[test]
    fn host_all_cfgs_ignores_dropped_client() {
        let (ht, _ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true); // host=0 + client1
        host.set_local_cfg(vec![1, 2, 3]);
        assert!(!host.all_cfgs(), "client 未掉线时缺 cfg 不应满足");
        host.mark_dropped(1);
        assert!(host.all_cfgs(), "client 掉线后不应再要求其 cfg");
        let cfgs = host.collect_cfgs().expect("掉线端不要求后应可收齐");
        assert_eq!(cfgs.len(), 1, "只应包含 host 自己的 cfg（掉线端不提供）");
        assert_eq!(cfgs[0].0, 0, "host cfg 的 new index 为 0");
    }

    #[test]
    fn audit_host_gather_preserves_leave_at_learning_boundary() {
        fn run(process_before_boundary: bool) -> (bool, bool, bool) {
            let (ht, mut sender) = pair();
            let peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
            let mut host = HostLockstep::new(ht, 3, true);
            host.set_client_identities(&[Some(101), Some(202)]);
            let mut rcv = [0u8; 4096];
            // Player B's normal exit sends its config followed by Leave.
            sender.send_to(&Packet::PlayerCfg { index: 1, round: 0, bytes: vec![11] }.encode(), &peer).unwrap();
            sender.send_to(&Packet::Leave { identity: 101 }.encode(), &peer).unwrap();
            if process_before_boundary { host.poll(&mut rcv); }
            // The Steam HostGather entry does these before polling for fresh packets.
            host.reset_cfgs();
            host.drain_cfg();
            host.set_local_cfg(vec![10]);
            // Player C remains active and supplies its current config after the drain.
            sender.send_to(&Packet::PlayerCfg { index: 2, round: 0, bytes: vec![12] }.encode(), &peer).unwrap();
            host.poll(&mut rcv);
            (host.all_cfgs(), host.client_cfg_ready(1), host.client_cfg_ready(2))
        }
        let before = run(true);
        assert_eq!(before, (true, true, true), "Leave handled before the boundary preserves B's final config and does not block gathering");
        let during = run(false);
        assert_eq!((during.1, during.2), (false, true), "the drain discards B's queued config while C can still report");
        assert!(during.0, "AUDIT_HOST_GATHER_LEAVE_DRAIN: a queued leave must not leave host waiting for the departed player");
    }

    /// R5b：归队握手 `rejoin_step`：按 interval 重发 ReconnectReq，并在收到 host 的 Snapshot 时返回它。
    #[test]
    fn client_rejoin_step_throttles_and_returns_snapshot() {
        let (mut ht, ct) = pair();
        let host_peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut cli = ClientLockstep::new(ct, 1, host_peer);
        let mut rcv = [0u8; 16384];
        // tick=0：应发一次 ReconnectReq（host 收到），暂无快照 → None。
        assert!(cli.rejoin_step(&mut rcv, 555, 0, 15).unwrap().is_none());
        let mut hrcv = [0u8; 4096];
        let (n, _from) = ht
            .recv_from(&mut hrcv)
            .unwrap()
            .expect("host 应收到 ReconnectReq");
        assert!(
            matches!(Packet::decode(&hrcv[..n]), Some(Packet::ReconnectReq { identity: 555, .. })),
            "应发 ReconnectReq(identity=555)"
        );
        // tick=1（非 interval 倍数）：不应重发。
        assert!(cli.rejoin_step(&mut rcv, 555, 1, 15).unwrap().is_none());
        assert!(ht.recv_from(&mut hrcv).unwrap().is_none(), "未到 interval 不应重发");
        // host 发 Snapshot → rejoin_step 返回它。
        let snap = Packet::Snapshot { world_bytes: vec![9, 8, 7], seq: 42, your_index: 1 };
        ht.send_to(&snap.encode(), &host_peer).unwrap();
        assert_eq!(cli.rejoin_step(&mut rcv, 555, 2, 15).unwrap(), Some((vec![9, 8, 7], 42, 1)));
    }

    /// R6a：HostLockstep 可取出底层 transport，并据此重建 ClientLockstep（host→client 归队用）。
    #[test]
    fn host_into_transport_rebuilds_client() {
        let (ht, _ct) = pair();
        let host_peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let host = HostLockstep::new(ht, 2, true);
        let cli = ClientLockstep::new(host.into_transport(), 1, host_peer);
        assert_eq!(cli.expect_seq(), 0, "取出的 transport 应能重建 client");
    }

    /// R6b：host 收到 `Takeover` 应记录来源（新 host），供上层转 client 归队。
    #[test]
    fn host_records_superseded_by_on_takeover() {
        let (ht, mut ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true);
        host.set_takeover_authority(Some(Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4001)))));
        let pkt = Packet::Takeover { seq: 5, participants: vec![1, 2] };
        let from = ct.local();
        ct.send_to(&pkt.encode(), &from).unwrap();
        let mut rcv = [0u8; 4096];
        host.poll(&mut rcv);
        assert!(host.is_superseded(), "收到 Takeover 应标记 superseded");
        // FakeTransport 的 recv_from 固定回对端地址（client_peer=4001）。
        assert_eq!(host.superseded_by(), Some(Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4001)))), "应记录来源端为新 host");
        assert!(host.try_emit().is_none(), "被取缔后不再产帧");
    }

    /// M5+：旧 host 退位通知（`notify_old_host_takeover`）在单发丢失时应被重发。
    #[test]
    fn notify_old_host_takeover_is_resent() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true);
        let old = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4001)));
        let mut rcv = [0u8; 4096];
        host.notify_old_host_takeover(old, 7, vec![1, 2]);
        for _ in 0..31 {
            host.poll(&mut rcv);
        }
        let mut takeovers = 0;
        while let Some(bytes) = ct.inbox.borrow_mut().pop_front() {
            if matches!(Packet::decode(&bytes), Some(Packet::Takeover { .. })) {
                takeovers += 1;
            }
        }
        assert!(takeovers >= 2, "旧 host 退位通知应被重发，实际 {takeovers}");
    }

    /// M5+：“被遗弃 host”自检 —— 应到客户端全掉线时 `deserted_ticks` 递增。
    #[test]
    fn deserted_host_detects_all_clients_dropped() {
        let (ht, _ct) = pair();
        let mut host = HostLockstep::new(ht, 3, true); // host + 2 clients
        let mut rcv = [0u8; 4096];
        assert!(!host.all_clients_dropped(), "初始无掉线");
        host.poll(&mut rcv);
        assert_eq!(host.deserted_ticks(), 0);
        host.mark_dropped(1);
        assert!(!host.all_clients_dropped(), "仅一个掉线不算被遗弃");
        host.mark_dropped(2);
        assert!(host.all_clients_dropped(), "全部掉线");
        host.poll(&mut rcv);
        assert_eq!(host.deserted_ticks(), 1, "全掉线 → 累计 deserted tick");
    }

    #[test]
    fn unified_pause_has_no_extra_delay_after_resume_but_keeps_individual_limits() {
        let (t, _) = pair();
        let mut h = HostLockstep::new(t, 2, true);
        h.set_local_identity(1000);
        h.set_client_identities(&[Some(2000)]);
        h.set_pause_budget_default(1);
        h.set_unified_input_phase(InputPhase::Battle(1));
        assert!(h.request_pause(1000));
        assert!(h.request_resume());
        for _ in 0..RESUME_COUNTDOWN_TICKS {
            assert!(!h.request_pause(2000));
            assert_eq!(h.pause_budget_of(2000), 1);
            h.tick_pause();
        }
        assert!(!h.request_pause(1000));
        assert!(h.request_pause(2000));
        assert_eq!(h.pause_budget_of(2000), 0);
    }

    #[test]
    fn unified_pause_handoff_validates_roster_and_budget_before_mutation() {
        let (t, _) = pair();
        let mut h = HostLockstep::new(t, 2, true);
        h.set_local_identity(1000);
        h.set_client_identities(&[Some(2000)]);
        let valid = PauseView {
            paused: true, by: 2000, remaining: vec![(2000, 0), (1000, 1)], ..Default::default()
        };
        assert!(!h.inherit_unified_pause(valid.clone(), 1));
        h.set_unified_input_phase(InputPhase::Battle(1));
        let before = h.pause_view();
        for invalid in [
            PauseView { remaining: vec![(2000, 0)], ..valid.clone() },
            PauseView { remaining: vec![(2000, 0), (2000, 1)], ..valid.clone() },
            PauseView { remaining: vec![(2000, 0), (9000, 1)], ..valid.clone() },
            PauseView { remaining: vec![(2000, 0), (1000, 2)], ..valid.clone() },
            PauseView { by: 9000, ..valid.clone() },
            PauseView { by: 1000, ..valid.clone() },
            PauseView { by: 0, ..valid.clone() },
            PauseView { resume_in: RESUME_COUNTDOWN_TICKS + 1, ..valid.clone() },
            PauseView { paused: false, ..valid.clone() },
        ] {
            assert!(!h.inherit_unified_pause(invalid, 1));
            assert_eq!(h.pause_view(), before);
        }
        assert!(h.inherit_unified_pause(valid.clone(), 1));
        assert_eq!(h.pause_view(), valid);
        assert!(!h.inherit_unified_pause(PauseView::default(), 1));
        assert!(h.request_resume());
        for _ in 0..RESUME_COUNTDOWN_TICKS {
            h.tick_pause();
        }
        assert!(!h.request_pause(2000));
        assert!(h.request_pause(1000));
    }

    /// R7：暂停仲裁 + 恢复倒计时 + 额度扣减 + client 收到状态。
    #[test]
    fn pause_arbitration_and_resume_countdown() {
        let (ht, ct) = pair();
        let host_peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut host = HostLockstep::new(ht, 2, true);
        host.set_local_identity(1000);
        host.set_client_identities(&[Some(2000)]);
        let mut cli = ClientLockstep::new(ct, 1, host_peer);
        let mut hrcv = [0u8; 4096];
        // 先发一帧上行登记 host 侧的 client peer（否则广播暂停状态无接收方）。
        cli.send_room_state(false, false, &[0]).unwrap();
        host.poll(&mut hrcv);
        // client 请求暂停。
        cli.send_pause_req(2000, false).unwrap();
        host.poll_cfg(&mut hrcv);
        assert!(host.is_paused(), "host 应进入暂停");
        assert_eq!(host.pause_budget_of(2000), PAUSE_BUDGET_DEFAULT - 1, "应扣减发起者额度");
        assert!(host.try_emit().is_none(), "暂停中不产帧");
        // 暂停期间，只有新收到的 PauseState 才能续房主判活。
        let mut crcv = [0u8; 4096];
        assert_eq!(cli.step_frame_with_host_activity(&mut crcv).unwrap(), (None, true));
        assert_eq!(cli.step_frame_with_host_activity(&mut crcv).unwrap(), (None, false));
        assert!(cli.pause_view().paused);
        assert_eq!(cli.pause_view().by, 2000);
        for _ in 0..15 {
            host.tick_pause();
        }
        assert_eq!(cli.step_frame_with_host_activity(&mut crcv).unwrap(), (None, true));
        assert_eq!(cli.step_frame_with_host_activity(&mut crcv).unwrap(), (None, false));
        // client 请求恢复（任何人可）。
        cli.send_pause_req(2000, true).unwrap();
        host.poll_cfg(&mut hrcv);
        assert!(host.is_paused(), "恢复倒计时中仍暂停");
        assert_eq!(host.pause_view().resume_in, RESUME_COUNTDOWN_TICKS);
        for _ in 0..RESUME_COUNTDOWN_TICKS {
            host.tick_pause();
        }
        assert!(!host.is_paused(), "倒计时结束应恢复");
        // 恢复后冷却期内不能再次暂停。
        assert!(!host.request_pause(1000), "冷却期内应拒绝暂停");
        // R7c：默认额度可被房间设置覆盖；0=禁用。
        host.set_pause_budget_default(5);
        assert_eq!(host.pause_budget_of(9999), 5);
        host.set_pause_budget_default(0);
        assert_eq!(host.pause_budget_of(9999), 0);
        assert!(!host.request_pause(9999), "额度为 0 应拒绝暂停");
    }

    /// C2'：换主机系统暂停——不消耗任何人额度、恢复后不进冷却、幂等；就绪度只数“已联系上且未掉”的槽位。
    #[test]
    fn handover_pause_does_not_consume_budget_nor_cooldown() {
        let (ht, _ct) = pair();
        let mut host = HostLockstep::new(ht, 3, true);
        host.set_local_identity(1000);
        host.set_client_identities(&[Some(2000), Some(3000)]);
        host.set_pause_budget_default(3);

        host.request_handover_pause();
        assert!(host.is_paused(), "系统暂停应生效");
        assert!(host.is_handover_paused(), "by==0 表示系统暂停");
        assert!(host.try_emit().is_none(), "系统暂停也不产帧");
        assert_eq!(host.pause_budget_of(2000), 3, "系统暂停不消耗额度");
        assert_eq!(host.pause_budget_of(3000), 3);
        // 就绪度：刚接管时两个 client 都还没联系我们 → 1/3
        let v = host.pause_view();
        assert_eq!((v.present, v.total), (1, 3), "刚接管：只有 host 自己就绪");

        // 幂等：重复调用不重置/不报错
        host.request_handover_pause();
        assert!(host.is_handover_paused());

        // 恢复：走现有“任何人请求 + 倒计时”路径
        assert!(host.request_resume());
        for _ in 0..RESUME_COUNTDOWN_TICKS {
            host.tick_pause();
        }
        assert!(!host.is_paused(), "倒计时结束应恢复");
        // 系统暂停恢复后**不进冷却**：玩家立刻就能暂停（而非等 PAUSE_COOLDOWN_TICKS）
        assert!(host.request_pause(1000), "系统暂停恢复后不应有冷却");
        assert_eq!(host.pause_budget_of(1000), 2, "玩家暂停才扣额度");
        // 非系统暂停时不再上报就绪度（避免误导）
        let v2 = host.pause_view();
        assert_eq!((v2.present, v2.total), (0, 0), "玩家暂停不填就绪度");
    }

    /// R7d：重连请求的应答里也会带当前暂停状态（暂停中归队者能立即知道被暂停）。
    #[test]
    fn reconnect_req_replies_with_pause_state() {
        let (ht, ct) = pair();
        let host_peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut host = HostLockstep::new(ht, 2, true);
        host.set_local_identity(1000);
        host.set_client_identities(&[Some(2000)]);
        host.client_addr[0] = Some(Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4001)))); // trusted prior endpoint
        assert!(host.request_pause(1000), "host 暂停应成功");
        let mut cli = ClientLockstep::new(ct, 1, host_peer);
        let mut hrcv = [0u8; 4096];
        let mut crcv = [0u8; 4096];
        // client 发 ReconnectReq（host 无快照，仍应回 PauseState）。
        assert!(cli.rejoin_step(&mut crcv, 2000, 0, 15).unwrap().is_none());
        host.poll(&mut hrcv);
        // client 读应答（step_frame 缓存 PauseState）。
        assert!(cli.step_frame(&mut crcv).unwrap().is_none());
        assert!(cli.pause_view().paused, "重连应答应包含暂停状态");
        assert_eq!(cli.pause_view().by, 1000);
    }

    /// R4①：客户端应忽略来自非当前 host 的权威帧（防“僵尸 host”污染）。
    #[test]
    fn client_ignores_frames_from_non_host() {
        let (mut ht, ct) = pair();
        // 客户端认为 host 是 5999，但帧实际来自 pair 的 host（4000）→ 应被忽略。
        let bogus_host = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 5999)));
        let mut cli = ClientLockstep::new(ct, 1, bogus_host);
        let mut rcv = [0u8; 4096];
        let pkt = Packet::Frame { seq: 0, entries: vec![(0, vec![1, 2, 3])] };
        ht.send_to(&pkt.encode(), &Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4001)))).unwrap();
        assert!(cli.step_frame(&mut rcv).unwrap().is_none(), "非 host 的帧应被忽略");
        assert_eq!(cli.expect_seq(), 0, "忽略后不应推进");
    }

    #[test]
    fn audit_client_ignores_resync_from_non_host() {
        struct SteamPeerTransport(FakeTransport);
        impl Transport for SteamPeerTransport {
            fn send_to(&mut self, buf: &[u8], peer: &Peer) -> io::Result<usize> { self.0.send_to(buf, peer) }
            fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<Option<(usize, Peer)>> {
                Ok(self.0.recv_from(buf)?.map(|(n, _)| (n, Peer::Steam { id: 100, conn: None })))
            }
            fn local(&self) -> Peer { Peer::Steam { id: 300, conn: None } }
        }
        let (mut old_host, ct) = pair();
        let expected_host = Peer::Steam { id: 200, conn: None };
        let mut client = ClientLockstep::new(SteamPeerTransport(ct), 1, expected_host);
        let mut rcv = [0u8; 4096];
        old_host.send_to(&Packet::Resync { seq: 77 }.encode(), &expected_host).unwrap();
        let applied = client.apply_resync(&mut rcv).unwrap();
        assert!(!applied, "non-host resync must not be applied");
        assert_eq!(client.expect_seq(), 0);
    }

    #[test]
    fn reconnect_during_shop_verification_waits_for_commit_without_blocking_it() {
        use game_core::item::ItemId;
        use game_core::meta::{MatchConfig, MatchPhase, MatchState};
        use game_core::progress::PlayerConfig;
        use game_core::world::World;
        use game_core::world_ser::{pack_snapshot, world_to_bytes};

        for verified in [false, true] {
            let (ht, ct) = pair();
            let peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
            let mut host = HostLockstep::new(ht, 2, true);
            host.set_client_identities(&[Some(2000)]);
            host.set_config_round(1);
            let mut client = ClientLockstep::new(ct, 1, peer);
            client.set_config_round(1);
            let mut rcv = vec![0; 256 * 1024];
            client.send_room_state(true, false, &default_input_bytes()).unwrap();
            host.poll(&mut rcv);

            let world = world_to_bytes(&World::new(2, 42));
            let mut meta = MatchState::new(MatchConfig::default(), &[0, 1], 42);
            meta.begin_first_round_config();
            host.set_snapshot(pack_snapshot(&world, &meta), 0);
            assert!(meta.profiles[1].buy_item(ItemId::Boots1));
            meta.finish_first_round_config();
            let entries: Vec<_> = meta.profiles.iter().map(|p| {
                (p.player_id as u8, PlayerConfig::from_profile(p).encode())
            }).collect();
            host.broadcast_final_cfgs(&entries);
            if verified {
                let digest = host.config_proof.as_ref().unwrap().0;
                client.send_cfg_verified(digest).unwrap();
                host.poll(&mut rcv);
            }
            assert_eq!(host.all_cfgs_verified(), verified);

            client.send_reconnect_req(2000).unwrap();
            client.send_room_state(true, false, &default_input_bytes()).unwrap();
            host.poll(&mut rcv);
            assert!(host.is_rejoin_pending(1), "the rejoin wait must be explicit");
            assert!(!host.all_clients_dropped(), "waiting to rejoin is not leaving");
            assert!(host.all_cfgs_verified(), "the host must be free to commit");
            assert!(client.pump_learning(&mut rcv).unwrap(), "pause status remains available");
            assert!(client.inbox.resync.is_empty());
            assert!(client.recv_snapshot(&mut rcv).unwrap().is_none(), "old shop snapshot was sent");

            host.reset_cfgs();
            host.reset_round_inputs();
            host.commit_combat_snapshot(pack_snapshot(&world, &meta));
            client.send_reconnect_req(2000).unwrap();
            host.poll(&mut rcv);
            let recovered = client.recv_rejoined_world(&mut rcv, true).unwrap().expect("first retry after commit");
            assert_eq!((recovered.seq, recovered.meta.phase, recovered.index), (0, MatchPhase::Fighting, 1));
            assert_eq!(recovered.meta.profiles[1].items, vec![ItemId::Boots1]);
            assert!(!host.is_rejoin_pending(1));
            assert!(!host.all_clients_dropped());
            let input = encode_input(37);
            client.send_input(&input).unwrap();
            host.poll(&mut rcv);
            let (_, frame) = host.try_emit().unwrap();
            assert_eq!(frame[1], (1, input));
        }
    }

    #[test]
    fn reconnect_during_shop_gather_waits_for_commit_without_blocking_it() {
        use game_core::item::ItemId;
        use game_core::meta::{MatchConfig, MatchPhase, MatchState};
        use game_core::world::World;
        use game_core::world_ser::{pack_snapshot, world_to_bytes};

        let (ht, ct) = pair();
        let peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut host = HostLockstep::new(ht, 2, true);
        host.set_client_identities(&[Some(2000)]);
        host.set_config_round(1);
        let mut client = ClientLockstep::new(ct, 1, peer);
        client.set_config_round(1);
        let mut rcv = vec![0; 256 * 1024];
        client.send_room_state(true, false, &default_input_bytes()).unwrap();
        host.poll(&mut rcv);

        let world = world_to_bytes(&World::new(2, 42));
        let mut meta = MatchState::new(MatchConfig::default(), &[0, 1], 42);
        meta.begin_first_round_config();
        host.set_snapshot(pack_snapshot(&world, &meta), 0);
        assert!(meta.profiles[1].buy_item(ItemId::Boots1));
        meta.finish_first_round_config();
        host.begin_shop_transition();

        client.send_reconnect_req(2000).unwrap();
        client.send_room_state(true, false, &default_input_bytes()).unwrap();
        host.poll(&mut rcv);
        assert!(host.is_rejoin_pending(1), "the rejoin wait must be explicit");
        assert!(!host.all_clients_dropped(), "waiting to rejoin is not leaving");
        assert!(host.client_peers[0].is_some(), "pending wait must keep the endpoint");
        assert!(!host.online_ids(1000).contains(&2000), "pending is not an online participant");
        assert!(client.pump_learning(&mut rcv).unwrap(), "pause status remains available");
        assert!(client.inbox.resync.is_empty());
        assert!(client.recv_snapshot(&mut rcv).unwrap().is_none(), "old learning snapshot was sent during gather");

        host.reset_cfgs();
        host.reset_round_inputs();
        host.commit_combat_snapshot(pack_snapshot(&world, &meta));
        client.send_reconnect_req(2000).unwrap();
        host.poll(&mut rcv);
        let recovered = client.recv_rejoined_world(&mut rcv, true).unwrap().expect("first retry after gather commit");
        assert_eq!((recovered.seq, recovered.meta.phase, recovered.index), (0, MatchPhase::Fighting, 1));
        assert_eq!(recovered.meta.profiles[1].items, vec![ItemId::Boots1]);
        assert!(!host.is_rejoin_pending(1));
        assert!(!host.all_clients_dropped());
        assert!(host.online_ids(1000).contains(&2000), "stable rejoin returns to the online set");
    }

    #[test]
    fn leave_while_waiting_for_shop_commit_requires_a_fresh_rejoin() {
        use game_core::meta::{MatchConfig, MatchState};
        use game_core::world::World;
        use game_core::world_ser::{pack_snapshot, world_to_bytes};

        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true);
        host.set_client_identities(&[Some(2000)]);
        let peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut client = ClientLockstep::new(ct, 1, peer);
        let mut buf = vec![0; 256 * 1024];
        client.send_room_state(true, false, &default_input_bytes()).unwrap();
        host.poll(&mut buf);
        host.begin_shop_transition();
        client.send_reconnect_req(2000).unwrap();
        host.poll(&mut buf);
        assert!(host.is_rejoin_pending(1));
        client.send_leave(2000).unwrap();
        host.poll(&mut buf);
        assert!(!host.is_rejoin_pending(1));
        assert!(host.all_clients_dropped());

        let mut meta = MatchState::new(MatchConfig::default(), &[0, 1], 42);
        meta.enter_first_round();
        host.commit_combat_snapshot(pack_snapshot(&world_to_bytes(&World::new(2, 42)), &meta));
        assert_eq!(host.online_ids(1000), vec![1000]);
        assert!(client.recv_rejoined_world(&mut buf, true).unwrap().is_none());
        client.send_reconnect_req(2000).unwrap();
        host.poll(&mut buf);
        let restored = client.recv_rejoined_world(&mut buf, true).unwrap().unwrap();
        assert_eq!((restored.index, restored.seq), (1, 0));
        assert_eq!(host.online_ids(1000), vec![1000, 2000]);
    }

    #[test]
    fn reconnect_at_shop_commit_uses_combat_snapshot_at_the_same_sequence() {
        use game_core::item::ItemId;
        use game_core::meta::{MatchConfig, MatchPhase, MatchState};
        use game_core::world::World;
        use game_core::world_ser::{pack_snapshot, world_to_bytes};

        let (ht, ct) = pair();
        let peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut host = HostLockstep::new(ht, 2, true);
        host.set_client_identities(&[Some(2000)]);
        let mut client = ClientLockstep::new(ct, 1, peer);
        let mut rcv = vec![0; 256 * 1024];
        let mut shop = MatchState::new(MatchConfig::default(), &[0, 1], 42);
        shop.begin_first_round_config();
        let world = world_to_bytes(&World::new(2, 42));

        for first_round in [true, false] {
            let seq = host.next_seq();
            assert_eq!(shop.phase, MatchPhase::Learning);
            host.set_snapshot(pack_snapshot(&world, &shop), seq);

            assert!(shop.profiles[1].buy_item(ItemId::Boots1));
            if first_round {
                shop.finish_first_round_config();
            } else {
                shop.start_next_round();
            }
            let combat = pack_snapshot(&world, &shop);
            host.reset_cfgs();
            host.reset_round_inputs();
            host.commit_combat_snapshot(combat.clone());
            client.send_room_state(true, false, &default_input_bytes()).unwrap();
            client.send_reconnect_req(2000).unwrap();
            host.poll_with_recovery_snapshot(&mut rcv, || combat.clone());

            let restored = client.recv_rejoined_world(&mut rcv, true).unwrap().expect("recovery reply");
            assert_eq!((restored.seq, restored.meta.phase), (seq, MatchPhase::Fighting));
            assert_eq!(restored.index, 1);
            assert_eq!(restored.meta.profiles[1].gold, shop.profiles[1].gold);
            assert_eq!(restored.meta.profiles[1].items, vec![ItemId::Boots1]);
            if first_round {
                assert!(shop.profiles[1].sell_item(ItemId::Boots1));
                shop.finish_round(vec![0, 1]);
                host.try_emit().unwrap();
                for _ in 0..RECONNECT_RESP_INTERVAL {
                    host.poll(&mut rcv);
                }
            }
        }
    }

    #[test]
    fn audit_sparse_reconnect_snapshot_uses_world_index() {
        use game_core::meta::{MatchConfig, MatchState};
        use game_core::world::World;
        use game_core::world_ser::{pack_snapshot, world_to_bytes};

        struct SteamPeerTransport(FakeTransport, u64);
        impl Transport for SteamPeerTransport {
            fn send_to(&mut self, buf: &[u8], peer: &Peer) -> io::Result<usize> { self.0.send_to(buf, peer) }
            fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<Option<(usize, Peer)>> {
                Ok(self.0.recv_from(buf)?.map(|(n, _)| (n, Peer::Steam { id: self.1, conn: None })))
            }
            fn local(&self) -> Peer { Peer::Steam { id: 0, conn: None } }
        }
        let (ht, ct) = pair();
        let ct = SteamPeerTransport(ct, 300);
        let host_peer = Peer::Steam { id: 300, conn: None };
        let mut host = HostLockstep::new(SteamPeerTransport(ht, 202), 3, true);
        host.set_client_identities(&[Some(101), Some(202)]);
        assert!(host.set_participants(&[false, true]));
        let snapshot = |ids: &[u32], first_shop: bool| {
            let mut meta = MatchState::new(MatchConfig::default(), ids, 8);
            if first_shop { meta.begin_first_round_config(); }
            pack_snapshot(&world_to_bytes(&World::new(ids.len() as u32, 21)), &meta)
        };
        host.set_snapshot(snapshot(&[0, 1, 2], true), 0);
        let mut client = ClientLockstep::new(ct, 0, host_peer);
        let mut rcv = vec![0u8; 256 * 1024];
        client.send_reconnect_req(101).unwrap();
        host.poll(&mut rcv);
        assert!(client.recv_rejoined_world(&mut rcv, true).unwrap().is_none(), "forged identity");
        client.send_reconnect_req(202).unwrap();
        host.poll(&mut rcv);
        let first_shop = client.recv_rejoined_world(&mut rcv, true).unwrap().expect("first shop snapshot");
        assert!(first_shop.meta.is_first_config());
        assert_eq!(first_shop.index, 2, "first shop uses room slots");

        host.commit_combat_snapshot(snapshot(&[0, 1], false));
        host.reconnect_cooldown.fill(0);
        // A restarted client has no trustworthy copy of either slot.
        let mut client = ClientLockstep::new(client.into_transport(), 0, host_peer);
        client.send_reconnect_req(202).unwrap();
        host.poll(&mut rcv);
        let recovery = client.recv_rejoined_world(&mut rcv, true).unwrap().expect("compacted snapshot");
        assert_eq!(recovery.index, 1, "original slot 2 is world index 1 after compaction");
        assert_eq!(recovery.world.players.len(), 2);

        let input = encode_input(37);
        client.send_input(&input).unwrap();
        host.poll(&mut rcv);
        let (_, frame) = host.try_emit().unwrap();
        assert_eq!(frame[1], (1, input), "authorized uplink at room slot 2 feeds World slot 1");
    }

    #[test]
    fn audit_sparse_learning_cfg_uses_world_index() {
        let (ht, ct) = pair();
        let host_peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut host = HostLockstep::new(ht, 3, true);
        assert!(host.set_participants(&[false, true]));
        let mut cli = ClientLockstep::new(ct, 2, host_peer);
        let mut rcv = [0u8; 4096];
        cli.send_cfg(&[6, 5, 4]).unwrap();
        host.poll(&mut rcv);
        assert_eq!(host.drain_new_room_cfgs(), vec![(2, vec![6, 5, 4])],
            "first shop still addresses profiles by room slot");
        assert!(host.drain_new_cfgs().is_empty(), "both paths drain the same updates");
        cli.send_cfg(&[9, 8, 7]).unwrap();
        host.poll(&mut rcv);
        let updates = host.drain_new_cfgs();
        assert_eq!(updates, vec![(1, vec![9, 8, 7])], "learning updates must address the compact world profile");
    }

    #[test]
    #[ignore = "audit: snapshot sequence is not applied when resync is delayed"]
    fn audit_rejoin_snapshot_without_immediate_resync_stays_unaligned() {
        let (mut host, ct) = pair();
        let host_peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut cli = ClientLockstep::new(ct, 1, host_peer);
        let mut rcv = [0u8; 4096];
        host.send_to(&Packet::Snapshot { world_bytes: vec![1, 2], seq: 77, your_index: 1 }.encode(), &host_peer).unwrap();
        let (_, snapshot_seq, _) = cli.rejoin_step(&mut rcv, 100, 1, 15).unwrap().expect("snapshot received");
        assert!(!cli.apply_resync(&mut rcv).unwrap(), "resync is delayed");
        assert_eq!(cli.expect_seq(), snapshot_seq, "caller must anchor frames to the received snapshot");
    }

    fn valid_and_truncated_snapshot_pair() -> ((Vec<u8>, u64), (Vec<u8>, u64)) {
        use game_core::meta::{MatchConfig, MatchState};
        use game_core::world::World;
        use game_core::world_ser::{pack_snapshot, snapshot_from_bytes, snapshot_meta_from_bytes, world_to_bytes};

        let meta = MatchState::new(MatchConfig { game_mode: 2, ..Default::default() }, &[0, 1, 2], 8);
        let mut world = World::new(3, 992);
        world.configure_mode(2);
        let mut world_bytes = world_to_bytes(&world);
        let good = pack_snapshot(&world_bytes, &meta);
        assert!(snapshot_from_bytes(&good).is_some());

        // Keep the snapshot envelope and Meta valid, and truncate only the World.
        world_bytes.pop();
        let bad = pack_snapshot(&world_bytes, &meta);
        assert!(snapshot_meta_from_bytes(&bad).is_some());
        assert!(snapshot_from_bytes(&bad).is_none());
        ((good, 150), (bad, 300))
    }

    #[test]
    fn audit_rejoin_invalid_world_does_not_advance_frame_baseline() {
        let (_, (bad_snapshot, source_seq)) = valid_and_truncated_snapshot_pair();
        let (mut host, ct) = pair();
        let host_peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut cli = ClientLockstep::new(ct, 1, host_peer);
        let mut rcv = vec![0u8; 256 * 1024];
        host.send_to(&Packet::Snapshot { world_bytes: bad_snapshot, seq: source_seq, your_index: 2 }.encode(), &host_peer).unwrap();
        host.send_to(&Packet::Resync { seq: source_seq }.encode(), &host_peer).unwrap();
        assert!(cli.rejoin_world_step(&mut rcv, 100, 1, 15).unwrap().is_none());
        assert_eq!(cli.expect_seq(), 0, "AUDIT_REJOIN_INVALID_WORLD_BASELINE: a rejected world should not commit a new frame baseline");
        assert_eq!(cli.my_index, 1, "a rejected world should not change the outgoing input index");
    }

    #[test]
    fn audit_takeover_rejects_undecodable_cached_snapshot() {
        use game_core::world_ser::snapshot_from_bytes;
        let (own, cached) = valid_and_truncated_snapshot_pair();
        assert!(cached.1 > own.1);
        let (mut old_host, ct) = pair();
        let host_peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut cli = ClientLockstep::new(ct, 1, host_peer);
        cli.set_start_seq(own.1);
        let mut rcv = vec![0u8; 256 * 1024];
        old_host.send_to(&Packet::Snapshot { world_bytes: cached.0.clone(), seq: cached.1, your_index: 0xff }.encode(), &host_peer).unwrap();
        cli.pump_frames(&mut rcv).unwrap();
        assert_eq!(cli.cached_snapshot(), Some(cached.clone()));
        assert!(cli.take_takeover_world().is_none());
        let host = HostLockstep::takeover(cli, 1, 3, vec![0, 2], vec![None, None], vec![true, true], vec![None, None], Some(own.clone()));
        assert_eq!(host.next_seq(), own.1);
        assert_eq!(host.current_snapshot(), Some(&own));
        assert!(snapshot_from_bytes(&host.current_snapshot().unwrap().0).is_some(), "AUDIT_TAKEOVER_INVALID_SNAPSHOT: takeover must not adopt an undecodable baseline");
    }

    #[test]
    fn audit_rejoin_rejects_resync_for_different_snapshot() {
        let (mut host, ct) = pair();
        let host_peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut cli = ClientLockstep::new(ct, 1, host_peer);
        let mut rcv = [0u8; 4096];
        host.send_to(&Packet::Snapshot { world_bytes: vec![1, 2], seq: 150, your_index: 0xff }.encode(), &host_peer).unwrap();
        host.send_to(&Packet::Snapshot { world_bytes: vec![3, 4], seq: 180, your_index: 1 }.encode(), &host_peer).unwrap();
        host.send_to(&Packet::Resync { seq: 180 }.encode(), &host_peer).unwrap();
        let (_, snapshot_seq, _) = cli.rejoin_step(&mut rcv, 100, 1, 15).unwrap().expect("snapshot received");
        assert!(cli.apply_resync(&mut rcv).unwrap());
        assert_eq!(cli.expect_seq(), snapshot_seq, "world and frame sequence must share the same baseline");
    }

    #[test]
    fn audit_rejoin_mismatched_baseline_diverges_with_real_world() {
        use game_core::fix::Fix64;
        use game_core::meta::{MatchConfig, MatchState};
        use game_core::world::{PlayerInput, World};
        use game_core::world_ser::{pack_snapshot, snapshot_from_bytes, state_hash, world_to_bytes};
        let dt = Fix64::from_num(1.0 / 60.0);
        let input = PlayerInput::default();
        let mut authoritative = World::new(2, 55);
        authoritative.sandbox = true;
        for _ in 0..150 { authoritative.step(vec![input.clone(); 2], dt); }
        let meta = MatchState::new(MatchConfig::default(), &[0, 1], 8);
        let snapshot = pack_snapshot(&world_to_bytes(&authoritative), &meta);
        for _ in 150..180 { authoritative.step(vec![input.clone(); 2], dt); }
        let targeted_snapshot = pack_snapshot(&world_to_bytes(&authoritative), &meta);

        let (mut host, ct) = pair();
        let host_peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut cli = ClientLockstep::new(ct, 1, host_peer);
        let mut rcv = vec![0u8; 256 * 1024];
        host.send_to(&Packet::Snapshot { world_bytes: snapshot, seq: 150, your_index: 0xff }.encode(), &host_peer).unwrap();
        host.send_to(&Packet::Snapshot { world_bytes: targeted_snapshot, seq: 180, your_index: 1 }.encode(), &host_peer).unwrap();
        host.send_to(&Packet::Resync { seq: 180 }.encode(), &host_peer).unwrap();
        let (bytes, _, _) = cli.rejoin_step(&mut rcv, 100, 1, 15).unwrap().unwrap();
        assert!(cli.apply_resync(&mut rcv).unwrap());
        let (mut restored, _) = snapshot_from_bytes(&bytes).unwrap();
        let encoded = game_core::netcode::encode_player_input(&input);
        host.send_to(&Packet::Frame { seq: 180, entries: vec![(0, encoded.clone()), (1, encoded)] }.encode(), &host_peer).unwrap();
        let entries = cli.step_frame(&mut rcv).unwrap().unwrap();
        let mut inputs = vec![PlayerInput::default(); 2];
        for (idx, bytes) in entries { inputs[idx as usize] = game_core::netcode::decode_player_input(&bytes).unwrap(); }
        restored.step(inputs.clone(), dt);
        authoritative.step(inputs, dt);
        assert_eq!(state_hash(&restored), state_hash(&authoritative), "AUDIT_REJOIN_BASELINE_MISMATCH: same numbered frame must start from the same world baseline");
    }

    #[test]
    #[ignore = "audit: rejoin accepts broadcast snapshot without authoritative player index"]
    fn audit_rejoin_waits_for_targeted_snapshot() {
        let (mut host, ct) = pair();
        let host_peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut cli = ClientLockstep::new(ct, 1, host_peer);
        let mut rcv = [0u8; 4096];
        host.send_to(&Packet::Snapshot { world_bytes: vec![1, 2], seq: 77, your_index: 0xff }.encode(), &host_peer).unwrap();
        let result = cli.rejoin_step(&mut rcv, 100, 1, 15).unwrap();
        assert!(result.is_none(), "rejoin must wait for an index-bearing targeted snapshot");
    }

    #[test]
    fn audit_learning_ignores_non_host_snapshot() {
        let (mut other, ct) = pair();
        let host = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 5000)));
        let mut cli = ClientLockstep::new(ct, 1, host);
        let mut rcv = [0u8; 4096];
        other.send_to(&Packet::Snapshot { world_bytes: vec![9, 9], seq: 99, your_index: 0xff }.encode(), &host).unwrap();
        cli.pump_learning(&mut rcv).unwrap();
        assert!(cli.cached_snapshot().is_none(), "non-host snapshot must not become a takeover baseline");
    }

    #[test]
    fn audit_learning_ignores_non_host_state_hash() {
        let (mut other, ct) = pair();
        let host = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 5000)));
        let mut cli = ClientLockstep::new(ct, 1, host);
        let mut rcv = [0u8; 4096];
        other.send_to(&Packet::StateHash { seq: 77, hash: 123 }.encode(), &host).unwrap();
        cli.pump_learning(&mut rcv).unwrap();
        assert_eq!(cli.take_state_hash_for(77), None, "non-host hash must not enter the authority cache");
    }

    #[test]
    fn audit_learning_non_host_snapshot_not_used_for_takeover() {
        let (mut other, ct) = pair();
        let host = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 5000)));
        let mut cli = ClientLockstep::new(ct, 1, host);
        let mut rcv = vec![0u8; 256 * 1024];
        let current = game_core::world::World::new(2, 42);
        let mut stale = current.clone();
        stale.players[0].hp = game_core::fix::Fix64::from_num(10);
        let meta = game_core::meta::MatchState::new(game_core::meta::MatchConfig::default(), &[0, 1], 8);
        let pack = |w: &game_core::world::World| game_core::world_ser::pack_snapshot(&game_core::world_ser::world_to_bytes(w), &meta);
        let local_baseline = (pack(&current), 42);
        other.send_to(&Packet::Snapshot { world_bytes: pack(&stale), seq: 42, your_index: 0xff }.encode(), &host).unwrap();
        cli.pump_learning(&mut rcv).unwrap();
        let new_host = HostLockstep::takeover(cli, 1, 2, vec![0], vec![None], vec![true], vec![None], Some(local_baseline));
        let (world, _) = game_core::world_ser::snapshot_from_bytes(&new_host.current_snapshot().unwrap().0).unwrap();
        assert_eq!(world.players[0].hp, current.players[0].hp, "takeover must not adopt a non-host baseline");
    }

    #[test]
    #[ignore = "audit: same-sequence learning snapshot can roll back a local purchase during takeover"]
    fn audit_learning_takeover_preserves_local_purchase_at_same_seq() {
        use game_core::item::ItemId;
        use game_core::meta::{MatchConfig, MatchPhase, MatchState};
        use game_core::progress::PlayerConfig;
        use game_core::world::World;
        use game_core::world_ser::{pack_snapshot, snapshot_from_bytes, world_to_bytes};
        let mut local_meta = MatchState::new(MatchConfig { starting_gold: 100, ..Default::default() }, &[0, 1, 2], 8);
        local_meta.begin_first_round_config();
        assert_eq!(local_meta.phase, MatchPhase::Learning);
        let world = World::new(3, 42);
        let bytes = world_to_bytes(&world);
        let seq = 42;
        let old_gold = local_meta.profiles[1].gold;
        let old_host_snapshot = pack_snapshot(&bytes, &local_meta);
        let (mut old_host, ct) = pair();
        let host_peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut cli = ClientLockstep::new(ct, 1, host_peer);
        cli.set_start_seq(seq);
        let mut rcv = vec![0u8; 256 * 1024];
        old_host.send_to(&Packet::Snapshot { world_bytes: old_host_snapshot.clone(), seq, your_index: 0xff }.encode(), &host_peer).unwrap();
        assert!(cli.pump_learning(&mut rcv).unwrap(), "cache comes from the current host");
        assert!(local_meta.profiles[1].buy_item(ItemId::Boots1));
        let purchased = PlayerConfig::from_profile(&local_meta.profiles[1]);
        assert!(purchased.items.contains(&ItemId::Boots1));
        assert!(local_meta.profiles[1].gold < old_gold);
        let own = (pack_snapshot(&bytes, &local_meta), seq);
        let (_, control_meta) = snapshot_from_bytes(&newer_snapshot(None, Some(own.clone())).unwrap().0).unwrap();
        assert_eq!(PlayerConfig::from_profile(&control_meta.profiles[1]), purchased, "the local snapshot contains the purchase");
        // Mimic host loss before the host has incorporated or rebroadcast this purchase.
        let effective = newer_snapshot(cli.cached_snapshot(), Some(own)).unwrap();
        assert_eq!(effective.0, old_host_snapshot, "equal seq currently prefers the cached host snapshot");
        let (_, restored_meta) = snapshot_from_bytes(&effective.0).unwrap();
        let new_host = HostLockstep::takeover(cli, 1, 3, vec![0, 2], vec![None, None], vec![true, true], vec![None, None], Some(effective));
        assert_eq!(new_host.next_seq(), seq);
        assert_eq!(new_host.current_snapshot().unwrap().0, old_host_snapshot);
        assert_eq!(restored_meta.profiles[1].gold, old_gold);
        let resent = PlayerConfig::decode(&PlayerConfig::from_profile(&restored_meta.profiles[1]).encode()).unwrap();
        assert!(!resent.items.contains(&ItemId::Boots1), "configuration made from the overwritten profile has no purchase to resend");
        assert_eq!(resent, purchased, "AUDIT_LEARNING_PURCHASE_ROLLBACK: takeover should not silently discard the local purchase");
    }

    #[test]
    fn learning_same_seq_snapshots_can_hold_complementary_purchases() {
        use game_core::item::ItemId;
        use game_core::meta::{MatchConfig, MatchState};
        use game_core::progress::PlayerConfig;
        use game_core::world::World;
        use game_core::world_ser::{pack_snapshot, snapshot_from_bytes, world_to_bytes};
        let mut local = MatchState::new(MatchConfig { starting_gold: 100, ..Default::default() }, &[0, 1, 2], 8);
        local.begin_first_round_config();
        let mut player_c = local.profiles[2].clone();
        assert!(player_c.buy_item(ItemId::Boots1));
        let c_config = PlayerConfig::decode(&PlayerConfig::from_profile(&player_c).encode()).unwrap();
        let mut host_meta = local.clone();
        c_config.apply_to(&mut host_meta.profiles[2]);
        let world_bytes = world_to_bytes(&World::new(3, 42));
        let host_bytes = pack_snapshot(&world_bytes, &host_meta);
        let seq = 42;
        let (mut host, ct) = pair();
        let host_peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut cli = ClientLockstep::new(ct, 1, host_peer);
        cli.set_start_seq(seq);
        let mut rcv = vec![0u8; 256 * 1024];
        host.send_to(&Packet::Snapshot { world_bytes: host_bytes, seq, your_index: 0xff }.encode(), &host_peer).unwrap();
        assert!(cli.pump_learning(&mut rcv).unwrap());
        assert!(local.profiles[1].buy_item(ItemId::Boots1));
        let local_bytes = pack_snapshot(&world_bytes, &local);
        let (_, from_cache) = snapshot_from_bytes(&cli.cached_snapshot().unwrap().0).unwrap();
        let (_, from_local) = snapshot_from_bytes(&local_bytes).unwrap();
        assert_eq!((from_cache.profiles[1].gold, from_cache.profiles[2].gold), (100, 95));
        assert_eq!((from_local.profiles[1].gold, from_local.profiles[2].gold), (95, 100));
        assert!(!from_cache.profiles[1].items.contains(&ItemId::Boots1));
        assert!(from_cache.profiles[2].items.contains(&ItemId::Boots1));
        assert!(from_local.profiles[1].items.contains(&ItemId::Boots1));
        assert!(!from_local.profiles[2].items.contains(&ItemId::Boots1));
        // This demonstrates one possible merge in this controlled case, not a migration algorithm.
        let mut merged = from_cache;
        PlayerConfig::from_profile(&from_local.profiles[1]).apply_to(&mut merged.profiles[1]);
        let (_, restored) = snapshot_from_bytes(&pack_snapshot(&world_bytes, &merged)).unwrap();
        assert!(restored.profiles[1].items.contains(&ItemId::Boots1));
        assert!(restored.profiles[2].items.contains(&ItemId::Boots1));
        assert_eq!((restored.profiles[1].gold, restored.profiles[2].gold), (95, 95));
    }

    #[test]
    #[ignore = "audit: a restored old profile can overwrite a newer configuration already applied by the host"]
    fn audit_restored_client_config_does_not_undo_host_purchase() {
        use game_core::item::ItemId;
        use game_core::meta::{MatchConfig, MatchState};
        use game_core::progress::PlayerConfig;
        use game_core::world::World;
        use game_core::world_ser::{pack_snapshot, snapshot_from_bytes, world_to_bytes};
        let mut host_meta = MatchState::new(MatchConfig { starting_gold: 100, ..Default::default() }, &[0, 1, 2], 8);
        host_meta.begin_first_round_config();
        let old_snapshot = pack_snapshot(&world_to_bytes(&World::new(3, 43)), &host_meta);
        let mut client_meta = host_meta.clone();
        assert!(client_meta.profiles[1].buy_item(ItemId::Boots1));
        let current = PlayerConfig::from_profile(&client_meta.profiles[1]);
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 3, true);
        let peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut client = ClientLockstep::new(ct, 1, peer);
        let mut rcv = [0u8; 4096];
        client.send_cfg(&current.encode()).unwrap();
        host.poll(&mut rcv);
        for (idx, bytes) in host.drain_new_cfgs() {
            PlayerConfig::decode(&bytes).unwrap().apply_to(&mut host_meta.profiles[idx as usize]);
        }
        assert_eq!(PlayerConfig::from_profile(&host_meta.profiles[1]), current, "host first applies the real purchase");
        // Model a later restoration of a pre-purchase snapshot, followed by normal current-config sending.
        let (_, restored_client) = snapshot_from_bytes(&old_snapshot).unwrap();
        let old_cfg = PlayerConfig::from_profile(&restored_client.profiles[1]);
        assert!(!old_cfg.items.contains(&ItemId::Boots1));
        client.send_cfg(&old_cfg.encode()).unwrap();
        host.poll(&mut rcv);
        for (idx, bytes) in host.drain_new_cfgs() {
            PlayerConfig::decode(&bytes).unwrap().apply_to(&mut host_meta.profiles[idx as usize]);
        }
        assert_eq!(host_meta.profiles[1].gold, 100);
        assert!(host_meta.profiles[1].items.contains(&ItemId::Boots1), "AUDIT_RESTORED_CFG_ROLLBACK: restoring an older client state must not erase a later host-applied purchase");
    }

    #[test]
    fn learning_recovery_snapshot_can_precede_a_received_purchase() {
        use game_core::{item::ItemId, meta::{MatchConfig, MatchState}, progress::PlayerConfig};
        use game_core::{world::World, world_ser::{pack_snapshot, snapshot_meta_from_bytes, world_to_bytes}};

        let (ht, ct) = pair();
        let host_peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut host = HostLockstep::new(ht, 2, true);
        host.set_client_identities(&[Some(2000)]);
        let mut client = ClientLockstep::new(ct, 1, host_peer);
        let mut rcv = vec![0; 256 * 1024];
        client.send_room_state(true, false, &[0]).unwrap();
        host.poll(&mut rcv);

        let mut authoritative = MatchState::new(MatchConfig::default(), &[0, 1], 8);
        authoritative.begin_first_round_config();
        let world_bytes = world_to_bytes(&World::new(2, 42));
        let baseline = host.next_seq();
        host.set_snapshot(pack_snapshot(&world_bytes, &authoritative), baseline);

        let mut purchased = authoritative.profiles[1].clone();
        assert!(purchased.buy_item(ItemId::Boots1));
        client.send_cfg(&PlayerConfig::from_profile(&purchased).encode()).unwrap();
        client.send_reconnect_req(2000).unwrap();
        host.poll(&mut rcv);

        // The real dispatcher answered from its cached snapshot before the
        // caller had applied the queued learning configuration to MatchState.
        let recovered = client.recv_rejoined_world(&mut rcv, true).unwrap().unwrap();
        assert_eq!(recovered.seq, baseline);
        assert_eq!(recovered.meta.profiles[1].gold, 20);
        assert!(recovered.meta.profiles[1].items.is_empty());

        let changes = host.drain_new_cfgs();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].0, 1);
        PlayerConfig::decode(&changes[0].1).unwrap().apply_to(&mut authoritative.profiles[1]);
        let fresh = snapshot_meta_from_bytes(&pack_snapshot(&world_bytes, &authoritative)).unwrap();
        assert_eq!(fresh.profiles[1].gold, 15);
        assert_eq!(fresh.profiles[1].items, vec![ItemId::Boots1]);
    }

    #[test]
    fn learning_config_preserves_intentional_item_sale() {
        use game_core::item::ItemId;
        use game_core::meta::{MatchConfig, MatchState};
        use game_core::progress::PlayerConfig;
        use game_core::world::World;
        use game_core::world_ser::{pack_snapshot, snapshot_from_bytes, world_to_bytes};
        let mut host_meta = MatchState::new(MatchConfig { starting_gold: 100, ..Default::default() }, &[0, 1, 2], 8);
        host_meta.begin_first_round_config();
        let mut client_meta = host_meta.clone();
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 3, true);
        let peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut client = ClientLockstep::new(ct, 1, peer);
        let mut rcv = [0u8; 4096];
        assert!(client_meta.profiles[1].buy_item(ItemId::Boots1));
        client.send_cfg(&PlayerConfig::from_profile(&client_meta.profiles[1]).encode()).unwrap();
        host.poll(&mut rcv);
        for (idx, bytes) in host.drain_new_cfgs() {
            PlayerConfig::decode(&bytes).unwrap().apply_to(&mut host_meta.profiles[idx as usize]);
        }
        assert!(host_meta.profiles[1].items.contains(&ItemId::Boots1));
        assert_eq!(host_meta.profiles[1].gold, 95);
        assert!(client_meta.profiles[1].sell_item(ItemId::Boots1));
        client.send_cfg(&PlayerConfig::from_profile(&client_meta.profiles[1]).encode()).unwrap();
        host.poll(&mut rcv);
        for (idx, bytes) in host.drain_new_cfgs() {
            PlayerConfig::decode(&bytes).unwrap().apply_to(&mut host_meta.profiles[idx as usize]);
        }
        assert!(!host_meta.profiles[1].items.contains(&ItemId::Boots1));
        assert_eq!(host_meta.profiles[1].gold, 99);
        let snapshot = pack_snapshot(&world_to_bytes(&World::new(3, 43)), &host_meta);
        let (_, restored) = snapshot_from_bytes(&snapshot).unwrap();
        assert_eq!(PlayerConfig::from_profile(&restored.profiles[1]), PlayerConfig::from_profile(&client_meta.profiles[1]));
    }

    #[test]
    #[ignore = "audit: unchanged learning config is not resent after retargeting to a new host"]
    fn audit_learning_retarget_resends_unacknowledged_config() {
        use game_core::item::ItemId;
        use game_core::meta::{MatchConfig, MatchState};
        use game_core::progress::PlayerConfig;
        struct DeferFirstCfg { inner: FakeTransport, deferred: bool }
        impl Transport for DeferFirstCfg {
            fn send_to(&mut self, buf: &[u8], peer: &Peer) -> io::Result<usize> {
                if !self.deferred && matches!(Packet::decode(buf), Some(Packet::PlayerCfg { .. })) {
                    self.deferred = true;
                    return Ok(buf.len()); // Model accepted/queued, but not delivered to the old host.
                }
                self.inner.send_to(buf, peer)
            }
            fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<Option<(usize, Peer)>> { self.inner.recv_from(buf) }
            fn local(&self) -> Peer { self.inner.local() }
        }
        let mut meta = MatchState::new(MatchConfig { starting_gold: 100, ..Default::default() }, &[0, 1], 8);
        meta.begin_first_round_config();
        assert!(meta.profiles[1].buy_item(ItemId::Boots1));
        let cfg = PlayerConfig::from_profile(&meta.profiles[1]).encode();
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true);
        let old_peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let new_peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 5000)));
        let mut cli = ClientLockstep::new(DeferFirstCfg { inner: ct, deferred: false }, 1, old_peer);
        let mut rcv = vec![0u8; 4096];
        // Model the Game learning branch's send-on-change cache, not the full Game update.
        let mut last_sent = Vec::new();
        if !cfg.is_empty() && last_sent != cfg {
            assert!(cli.send_cfg(&cfg).is_ok());
            last_sent = cfg.clone();
        }
        host.poll(&mut rcv);
        assert!(host.drain_new_cfgs().is_empty(), "old host has not received the queued config");
        cli.retarget_host(new_peer);
        if !cfg.is_empty() && last_sent != cfg { cli.send_cfg(&cfg).unwrap(); }
        host.poll(&mut rcv);
        let before_config_sync = host.drain_new_cfgs();
        // ClientWait sends the current profile each update; it can still correct this specific case.
        cli.send_cfg(&cfg).unwrap();
        host.poll(&mut rcv);
        assert_eq!(host.drain_new_cfgs(), vec![(1, cfg.clone())]);
        assert!(!before_config_sync.is_empty(), "AUDIT_LEARNING_RETARGET_CFG: unchanged unacknowledged config should be available to the new host in learning");
    }

    /// R4①（正对照）：来自当前 host 的帧应被正常接受并推进。
    #[test]
    fn client_accepts_frames_from_host() {
        let (mut ht, ct) = pair();
        let host_peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut cli = ClientLockstep::new(ct, 1, host_peer);
        let mut rcv = [0u8; 4096];
        let pkt = Packet::Frame { seq: 0, entries: vec![(0, vec![1, 2, 3])] };
        ht.send_to(&pkt.encode(), &host_peer).unwrap();
        assert!(cli.step_frame(&mut rcv).unwrap().is_some(), "来自 host 的帧应被接受");
        assert_eq!(cli.expect_seq(), 1, "接受后应推进");
    }

    /// 重连全链路（client 侧收 Snapshot + Resync）：client 发 ReconnectReq →
    /// host 用已保存快照应答 Snapshot 并广播 Resync → client 接快照重建 World + set_start_seq/apply_resync
    /// → 继续跑，host 与重连端仍逐位一致。
    #[test]
    fn reconnect_snapshot_and_resync_roundtrip() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true); // host=0 + client1
        let cli_identity = 70001u64;
        // 登记 client1（槽位0）的稳定身份，验证重连按身份找回槽位。
        host.set_client_identities(&[Some(cli_identity)]);
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 16384];

        // 跑若干帧，host 周期保存快照。
        for i in 0..10u8 {
            cli.send_input(&encode_input(i)).unwrap();
            host.poll(&mut rcv);
            host.set_local_input(Some(vec![i + 100]));
            if let Some((seq, _)) = host.try_emit() {
                // host 侧记录当前 World 快照（这里用任意确定性字节，测试只关注 seq 与链路）。
                host.set_snapshot(format!("snap@{seq}").into_bytes(), seq);
            }
            let _ = cli.step_frame(&mut rcv).unwrap();
        }

        // client 掉线：host 标记 drop 并继续推进几步（期间 host 快照继续更新）。
        host.mark_dropped(1);
        for _ in 0..5u8 {
            host.set_local_input(Some(vec![7]));
            if host.try_emit().is_some() {
                // 快照 seq = 下一帧号（World 已反映到上一帧）。
                host.set_snapshot(format!("snap@{}", host.next_seq() - 1).into_bytes(), host.next_seq());
            }
        }

        // 重连：client 发 ReconnectReq（附稳定身份）→ host.poll 应答 Snapshot + 广播 Resync。
        let before = cli.expect_seq();
        cli.send_reconnect_req(cli_identity).unwrap();
        host.poll(&mut rcv); // host 处理 ReconnectReq，回 Snapshot 并广播 Resync

        // client 收 Snapshot：应得到最近快照及其 seq（= host 下一帧号）。
        let (wb, seq, _yi) = cli.recv_snapshot(&mut rcv).unwrap().expect("应收到 Snapshot");
        let expect_seq_at_snap = String::from_utf8(wb).unwrap();
        assert!(expect_seq_at_snap.starts_with("snap@"), "快照应为 host 最近保存的那份");
        assert_eq!(seq, host.next_seq(), "快照 seq 应为 host 当前下一帧号");

        // host 已把该客户端从掉线恢复（unmark_dropped 在 poll 应答时隐式完成）。
        // client 收 Resync 对齐基线（从快照 seq 起继续）。
        let applied = cli.apply_resync(&mut rcv).unwrap();
        assert!(applied, "应收到 Resync 并应用");
        assert_eq!(cli.expect_seq(), seq, "Resync 应把 client 基线对齐到快照 seq");
        assert!(cli.expect_seq() > before, "重连后期待 seq 应前进到快照处");

        // 重连后继续跑：host 与 client 均从快照 seq 后继续 lockstep。
        for i in 0..20u8 {
            let inp = encode_input(i);
            cli.send_input(&inp).unwrap();
            host.poll(&mut rcv);
            host.set_local_input(Some(vec![i + 50]));
            let _ = host.try_emit();
            while let Some(_) = cli.step_frame(&mut rcv).unwrap() {}
        }
        assert_eq!(cli.expect_seq(), seq + 20, "重连后应继续严格按序推进 20 帧");
    }

    /// S5 回归：host 对每客户端「重连应答」限速。client 每帧发 `ReconnectReq` 时，
    /// host 仅在冷却（RECONNECT_RESP_INTERVAL 帧）归零时回整快照，避免被反复广播整快照刷屏；
    /// 冷却过后恢复应答。验证「首次应答 → 窗口内限速 → 窗口后恢复」。
    #[test]
    fn reconnect_resp_is_rate_limited_per_client() {
        let (ht, ct) = pair();
        let host_sends = ht.peer_inbox.clone(); // Rc 克隆：host 发出（含快照）的包都落到这里；ht 随后被 move 进 host。
        let mut host = HostLockstep::new(ht, 2, true); // host=0 + client1
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 4096];

        // 让 host 登记 client 端点，并准备好快照。
        cli.send_input(&[1]).unwrap();
        host.poll(&mut rcv);
        host.set_snapshot(b"snap@5".to_vec(), 5);

        let count_snaps = || -> usize {
            host_sends
                .borrow()
                .iter()
                .filter(|b| matches!(Packet::decode(b), Some(Packet::Snapshot { .. })))
                .count()
        };

        // 第 1 次重连：应回 1 个快照（冷却置为 RECONNECT_RESP_INTERVAL）。
        cli.send_reconnect_req(0).unwrap();
        host.poll(&mut rcv);
        assert_eq!(count_snaps(), 1, "首次重连应答应回 1 个快照");
        host_sends.borrow_mut().clear();

        // 冷却窗口内连续重连（共 RECONNECT_RESP_INTERVAL-1 次，因 poll 当次会顺带把冷却 -1）：均不应再回快照。
        for _ in 0..RECONNECT_RESP_INTERVAL as usize - 1 {
            cli.send_reconnect_req(0).unwrap();
            host.poll(&mut rcv);
            assert_eq!(count_snaps(), 0, "冷却窗口内重连应答应被限速（不回快照）");
            host_sends.borrow_mut().clear();
        }

        // 冷却已归零：再发一次应恢复应答，回 1 个快照。
        cli.send_reconnect_req(0).unwrap();
        host.poll(&mut rcv);
        assert_eq!(count_snaps(), 1, "冷却过后应恢复重连应答");
    }

    /// 构造本测试专用的确定性输入字节。
    fn encode_input(i: u8) -> Vec<u8> {
        game_core::netcode::encode_player_input(&game_core::world::PlayerInput {
            set_target: Some(game_core::fix::Vec2::new(i.into(), 0.into())),
            ..Default::default()
        })
    }

    /// `drain_new_cfgs`：新收到的 cfg 取一次，之后清空（供 host 学习期增量应用到 meta）。
    #[test]
    fn drain_new_cfgs_returns_each_new_cfg_once() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true);
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4001))));
        let mut rcv = [0u8; 4096];
        assert!(host.drain_new_cfgs().is_empty(), "初始无");
        cli.send_cfg(&[1, 2, 3]).unwrap();
        host.poll(&mut rcv);
        assert_eq!(host.drain_new_cfgs(), vec![(1u8, vec![1u8, 2, 3])]);
        assert!(host.drain_new_cfgs().is_empty(), "取后应清");
    }

    /// `reset_cfgs` 必须**保留掉线端**的 cfg（它无法重发，否则丢购买），只清活跃端。
    #[test]
    fn reset_cfgs_preserves_dropped_client_cfg() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 3, true); // host + client1/2
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4001))));
        let mut rcv = [0u8; 4096];
        cli.send_cfg(&[7, 7]).unwrap(); // index=1 → 槽 0
        host.poll_cfg(&mut rcv);
        host.cfgs[1] = Some(vec![8, 8]); // 另一活跃端（槽 1）
        host.mark_dropped(1); // 槽 0 掉线
        host.reset_cfgs();
        assert!(host.cfgs[0].is_some(), "掉线端的 cfg 必须保留（否则丢购买）");
        assert!(host.cfgs[1].is_none(), "活跃端 cfg 应被清（会重发）");
    }

    /// v58：重连应答的快照应携带该端**当前**世界索引（迁移/接管后可能变 → 客户端据此校正 self_index）。
    #[test]
    fn reconnect_reply_carries_current_world_index() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 3, true); // host + 两个 client（index 1/2）
        host.set_client_identities(&[Some(1001), Some(1002)]);
        host.client_addr[1] = Some(Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4001)))); // trusted prior endpoint
        host.set_snapshot(vec![1, 2, 3], 55); // 回包需要已有快照
        let mut cli = ClientLockstep::new(ct, 99, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 4096];
        cli.send_reconnect_req(1002).unwrap(); // 身份 1002 → client 槽 1 → world index 2
        host.poll(&mut rcv);
        let (_wb, _seq, yi) = cli.recv_snapshot(&mut rcv).unwrap().expect("应收到快照");
        assert_eq!(yi, 2, "应答应带该端当前 world index（client_indices[c]）");
    }

    /// E1：学习期 `pump_learning` —— 缓存 host 静态快照并报告存活；无包时返回 false。
    #[test]
    fn pump_learning_caches_snapshot_and_reports_liveness() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true);
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 4096];
        assert!(!cli.pump_learning(&mut rcv).unwrap(), "无包 → 非存活");
        // 先让 host 记下 client peer（否则 broadcast 无人可发）。
        cli.send_input(&[0]).unwrap();
        host.poll(&mut rcv);
        host.broadcast_snapshot(vec![1, 2, 3], 9, 0xFF);
        assert!(cli.pump_learning(&mut rcv).unwrap(), "收到 host 快照 → 存活");
        assert_eq!(cli.cached_snapshot(), Some((vec![1, 2, 3], 9)), "应缓存快照");
    }

    /// M2：host 广播全量参与名单 → client 在 `pump_learning` 缓存并可取用。
    #[test]
    fn pump_learning_caches_all_participants() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true);
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 4096];
        cli.send_input(&[0]).unwrap();
        host.poll(&mut rcv);
        host.broadcast_participants_all(&[1000, 2000, 0]);
        let _ = cli.pump_learning(&mut rcv).unwrap();
        assert_eq!(cli.take_all_participants(), Some(vec![1000, 2000, 0]));
    }

    /// 迁移后：`participant_ids`/`online_ids` 必须**按真实 player index 排序**（host 不一定 index 0）。
    #[test]
    fn participant_ids_sorted_by_player_index_after_migration() {
        let (ht, _ct) = pair();
        let mut host = HostLockstep::new(ht, 3, true);
        // 模拟“原 host(0) 掉线、新 host 原为 1”的迁移后布局：host_index=1，client_indices=[0,2]。
        host.host_index = 1;
        host.client_indices = vec![0, 2];
        host.set_client_identities(&[Some(1000), Some(2000)]); // 槽0→index0 的 id=1000；槽1→index2 的 id=2000
        assert_eq!(host.participant_ids(999), vec![1000, 999, 2000], "应按 index 排：index0=1000, index1=host, index2=2000");
        assert_eq!(host.online_ids(999), vec![1000, 999, 2000], "online 集同样按 index 排");
        // 掉线 index0 后：online 只剩 host(index1)+index2。
        host.mark_dropped(0);
        assert_eq!(host.online_ids(999), vec![999, 2000]);
    }

    /// L3：client 主动离开广播 → host **立即**标记其掉线（不等空闲阈值），在线集随之更新。
    #[test]
    fn host_leave_marks_client_dropped_immediately() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true); // host=0 + client1
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 4096];
        let cli_id = 0xAABB_CCDD_u64;
        host.set_client_identities(&[Some(cli_id)]);
        host.client_addr[0] = Some(Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4001)))); // trusted prior endpoint
        let _ = host.take_online_dirty(); // 清初始
        // 初始在线集含 host + client
        assert_eq!(host.online_ids(1), vec![1, cli_id]);
        // client 主动离开
        cli.send_leave(cli_id).unwrap();
        host.poll(&mut rcv);
        // 立即掉线 + 在线集更新 + dirty 置位
        assert!(host.take_online_dirty(), "leave 应置 online_dirty");
        assert_eq!(host.online_ids(1), vec![1], "在线集应排除已离开的 client");
    }

    /// L3：client 收房主「主动离开」广播 → 缓存，供上层立即进入迁移。
    #[test]
    fn client_caches_host_leave_from_host() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true);
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 4096];
        // 先让 client 上行一次，使 host 记下其 peer（才能广播到它）。
        cli.send_input(&[0]).unwrap();
        host.poll(&mut rcv);
        host.broadcast_leave(42);
        assert!(cli.step_frame(&mut rcv).unwrap().is_none(), "无权威帧");
        assert_eq!(cli.take_host_left(), Some(42), "应缓存房主离开通知");
        assert_eq!(cli.take_host_left(), None, "取后应清");
    }

    /// M5：重定向到新 host 时必须丢弃旧 host 残留的 `host_left`（否则旧 Leave 会被当成“当前 host 离开”误迁移）。
    #[test]
    fn retarget_host_clears_cached_leave() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true);
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 4096];
        cli.send_input(&[0]).unwrap();
        host.poll(&mut rcv);
        host.broadcast_leave(42);
        assert!(cli.step_frame(&mut rcv).unwrap().is_none(), "无权威帧");
        // 尚未取出时重定向到新 host。
        cli.retarget_host(Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4001))));
        assert_eq!(cli.take_host_left(), None, "重定向应丢弃旧 host 的残留 Leave");
    }

    /// 自动掉线判定（切片1运行时版）：client 停发输入 → host 每帧 poll 累计空闲 → 达阈值 auto_drop_idle 自动掉线，不再卡全队。
    #[test]
    fn host_auto_drops_idle_client() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true); // host=0 + client1
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 4096];

        // 先正常跑几帧（client 持续上行）。
        for _ in 0..3u8 {
            cli.send_input(&encode_input(1)).unwrap();
            host.poll(&mut rcv);
            host.set_local_input(Some(vec![9]));
            assert!(host.try_emit().is_some());
        }

        // client 停发：host 每帧仍 poll（会因缺 client 输入无法产帧，但空闲计数逐帧累加）。
        let dropped = 3u32;
        let mut dropped_list = Vec::new();
        let mut advanced_after = false;
        for _ in 0..(dropped + 3) {
            host.poll(&mut rcv); // 空闲计数 +1（client 未发）
            dropped_list.extend(host.auto_drop_idle(dropped)); // 达阈值自动掉线
            host.set_local_input(Some(vec![9]));
            if host.try_emit().is_some() {
                advanced_after = true;
            }
        }
        assert!(!dropped_list.is_empty(), "client 空闲达阈值应被自动掉线");
        assert_eq!(dropped_list[0], 1);
        assert!(advanced_after, "自动掉线后 host 应能靠默认占位继续产帧（不卡全队）");
        // 掉线后继续推进：不再因缺 client 卡死。
        let before = host.next_seq();
        for _ in 0..5u8 {
            host.poll(&mut rcv);
            host.set_local_input(Some(vec![9]));
            assert!(host.try_emit().is_some(), "掉线后应持续产帧");
        }
        assert!(host.next_seq() > before);
    }

    /// F1：系统（换主机）暂停期间不判空闲、不掉线；手动暂停（`by != 0`）与正常运行不受影响。
    #[test]
    fn auto_drop_idle_is_skipped_during_handover_pause() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true); // host=0 + client1
        host.set_client_identities(&[Some(55502)]);
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 16384];
        // 先建立联系，并让 host 消费一次输入（之后没有待取输入，idle 才会开始累积）
        cli.send_room_state(false, false, &encode_input(1)).unwrap();
        host.poll(&mut rcv);
        host.set_local_input(Some(vec![9]));
        assert!(host.try_emit().is_some());
        for _ in 0..5 {
            host.poll(&mut rcv);
        }
        // 系统暂停：即使 idle 已超阈值也不掉
        host.request_handover_pause();
        assert!(host.auto_drop_idle(1).is_empty(), "系统暂停期间不应掉线");
        // 恢复后（玩家暂停）按正常规则判：手动暂停不影响判定
        assert!(host.request_resume());
        for _ in 0..RESUME_COUNTDOWN_TICKS {
            host.tick_pause();
        }
        assert!(!host.is_paused());
        assert_eq!(host.auto_drop_idle(1), vec![1], "恢复后应正常判空闲掉线");
    }

    /// F2：被标记掉线的槽位，收到它的**正常心跳（`RoomState`）**后应**自动恢复**为活跃（并置 online_dirty）。
    /// 此前只能靠 `ReconnectReq` 恢复；若客户端自己不知道“我被掉了”（它收帧正常），就会永久卡在
    /// “已离开 + 输入被忽略”，只能退房重进。
    #[test]
    fn room_state_heartbeat_undrops_client() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true); // host=0 + client1
        let cli_identity = 55501u64;
        host.set_client_identities(&[Some(cli_identity)]);
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 16384];

        // 先建立联系（心跳 → host 挂上 peer）。注：host 自己也在在线集里（local_base>0）→ 长度 2。
        cli.send_room_state(false, false, &encode_input(1)).unwrap();
        host.poll(&mut rcv);
        assert_eq!(host.online_ids(999).len(), 2, "在线集 = host + 该 client");

        // 标记掉线（模拟 idle 超时）→ 在线集只剩 host
        host.mark_dropped(1);
        assert_eq!(host.online_ids(999).len(), 1, "掉线后在线集只剩 host");

        // 再发一次普通心跳（非 ReconnectReq）→ 应自动解除掉线（并置脏位）
        cli.send_room_state(false, false, &encode_input(2)).unwrap();
        host.poll(&mut rcv);
        assert_eq!(host.online_ids(999).len(), 2, "收到普通心跳应自动解除掉线");
        assert!(host.take_online_dirty(), "解除掉线应置 online_dirty（供上层重播在线集）");
    }

    /// Fix1：缺口时的 `ReqFrame` 应被节流（新缺口立即一次，之后每 `REQ_FRAME_EVERY` 步最多一次），
    /// 且**不放弃**（继续低频重试）。原实现是每次 step 都发（~60/s）。
    #[test]
    fn missing_frame_requests_are_throttled() {
        let (mut ht, ct) = pair();
        ht.drop_seqs = vec![2]; // host 首次广播 seq=2 丢包 → 客户端在 seq=2 处出现缺口
        let mut host = HostLockstep::new(ht, 2, true);
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 4096];
        // 先让 client 上行一次，host 才会登记 peer（否则 `try_emit` 无广播目标）。
        cli.send_input(&[0]).unwrap();
        host.poll(&mut rcv);
        // host 产 6 帧（seq 0..5）；client 收下并把 seq 0/1 推进掉，停在 seq=2
        for i in 0..6u8 {
            host.set_local_input(Some(vec![i]));
            let _ = host.try_emit();
        }
        while cli.step_frame(&mut rcv).unwrap().is_some() {}
        assert_eq!(cli.expect_seq(), 2, "应在丢包的 seq=2 处停住");

        // 之后 60 步都不让 host 回包（不 poll）→ 缺口持续；请求应被节流
        let before = cli.frame_requests_sent();
        for _ in 0..60 {
            assert!(cli.step_frame(&mut rcv).unwrap().is_none(), "缺口未补前不应推进");
        }
        let sent = cli.frame_requests_sent() - before;
        assert!(sent >= 1, "应至少请求一次缺失帧");
        assert!(sent <= 6, "同一缺口应节流（60 步内 ≤6 次），实际 {sent}");
        assert!(sent < 60, "不能像旧实现那样每步都发");
    }

    /// 阶段 1（Steam 战斗端等效）完整链路：对战中 client 停发 → host `auto_drop_idle` 自动掉线并靠默认占位继续产帧（不空转）
    /// → client 发 `ReconnectReq`(带身份) 重连 → host 恢复该槽 + 回 `Snapshot` + 广播 `Resync` → client 重建对齐 →
    /// 两端继续逐位推进。锁死「host 自动掉线 + 掉线重连接回」整条链路（Steam 版接入复用此传输无关逻辑）。
    #[test]
    fn host_auto_drops_then_client_reconnects_resumes() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true); // host=0 + client1
        let cli_identity = 70001u64;
        host.set_client_identities(&[Some(cli_identity)]);
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 16384];

        // A 段：正常跑几帧，两端同步。
        for _ in 0..5u8 {
            cli.send_input(&encode_input(1)).unwrap();
            host.poll(&mut rcv);
            host.set_local_input(Some(vec![9]));
            assert!(host.try_emit().is_some());
        }

        // B 段：client 停发，host 空闲超阈值自动掉线并继续产帧（默认占位，不卡全队）；期间周期保存快照。
        let dropped = 3u32;
        let mut dropped_list = Vec::new();
        for _ in 0..(dropped + 5) {
            host.poll(&mut rcv);
            dropped_list.extend(host.auto_drop_idle(dropped));
            host.set_local_input(Some(vec![9]));
            if host.try_emit().is_some() {
                host.set_snapshot(format!("snap@{}", host.next_seq() - 1).into_bytes(), host.next_seq());
            }
        }
        assert!(!dropped_list.is_empty(), "client 空闲超阈值应被自动掉线");
        assert_eq!(dropped_list[0], 1);

        // C 段：client 重连（发 ReconnectReq 附身份）→ host.poll 处理（恢复槽 + 回 Snapshot + 广播 Resync）。
        let before = cli.expect_seq();
        cli.send_reconnect_req(cli_identity).unwrap();
        host.poll(&mut rcv);
        let (wb, seq, _yi) = cli.recv_snapshot(&mut rcv).unwrap().expect("应收到 Snapshot");
        assert!(String::from_utf8(wb).unwrap().starts_with("snap@"), "应为 host 最近保存的快照");
        assert_eq!(seq, host.next_seq(), "快照 seq 应为 host 当前下一帧号");
        assert_eq!(cli.expect_seq(), before, "收到 Snapshot 但未 Resync 前基线不变");
        let applied = cli.apply_resync(&mut rcv).unwrap();
        assert!(applied, "应收到 Resync 对齐基线");
        assert_eq!(cli.expect_seq(), seq, "Resync 应把 client 基线对齐到快照 seq");

        // D 段：重连后两端继续 lockstep（host 已 unmark_dropped，需重新收到 client 输入才产帧）。
        let mut advanced = 0u32;
        for i in 0..20u8 {
            cli.send_input(&encode_input(i)).unwrap();
            host.poll(&mut rcv);
            host.set_local_input(Some(vec![i + 50]));
            if host.try_emit().is_some() {
                advanced += 1;
            }
            while let Some(_) = cli.step_frame(&mut rcv).unwrap() {}
        }
        assert!(advanced > 0, "重连后应能继续产帧（防假绿）");
        assert_eq!(cli.expect_seq(), seq + 20, "重连后应继续严格按序推进 20 帧");
    }

    /// `newer_snapshot`：取 seq 更新的一份（顺序无关；任一侧 None 取另一侧）。
    #[test]
    fn newer_snapshot_prefers_larger_seq() {
        let a = Some((vec![1u8], 10));
        let b = Some((vec![2u8], 20));
        assert_eq!(newer_snapshot(a.clone(), b.clone()), Some((vec![2u8], 20)));
        assert_eq!(newer_snapshot(b.clone(), a.clone()), Some((vec![2u8], 20)), "顺序无关");
        assert_eq!(newer_snapshot(a.clone(), None), a);
        assert_eq!(newer_snapshot(None, b.clone()), b);
        assert_eq!(newer_snapshot(None, None), None);
    }

    /// 回归：接管时缓存快照比本端自己的 World 还旧 → 应取本端（seq 更新），不能无谓回滚。
    /// （低频/无周期广播快照后，这种情况会变常见。）
    #[test]
    fn takeover_prefers_newer_baseline_over_stale_cache() {
        let (mut ht, ct) = pair();
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 16384];
        // 注入一份旧快照（seq=10）让 client 缓存。
        let snap = Packet::Snapshot { world_bytes: vec![1, 2, 3], seq: 10, your_index: 0xFF };
        ht.send_to(&snap.encode(), &Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4001)))).unwrap();
        cli.step_frame(&mut rcv).unwrap();
        assert_eq!(cli.cached_snapshot(), Some((vec![1, 2, 3], 10)));
        // 本端自己的基线更新（seq=20）→ 应选它，而不是回滚到 10。
        let own = Some((vec![9u8, 9], 20));
        let host = HostLockstep::takeover(cli, 1, 2, vec![0], vec![None], vec![true], vec![None], own.clone());
        assert_eq!(host.current_snapshot(), Some(&(vec![9u8, 9], 20)), "应取 seq 更新的本端基线");
        assert_eq!(host.next_seq(), 20, "next_seq 应接在更新基线上");
    }

    /// 阶段 3（主机迁移）：`HostLockstep::takeover` 从「原 client」转换，把 `next_seq` 基线设为该 client 缓存快照的 seq。
    #[test]
    fn host_takeover_resumes_from_cached_snapshot_seq() {
        let (mut ht, ct) = pair();
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 16384];
        // 向 client 注入一份快照（seq=42）并让它缓存。
        let snap = Packet::Snapshot { world_bytes: vec![1, 2, 3], seq: 42, your_index: 0xFF };
        ht.send_to(&snap.encode(), &Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4001)))).unwrap();
        cli.step_frame(&mut rcv).unwrap();
        assert_eq!(cli.cached_snapshot(), Some((vec![1, 2, 3], 42)), "client 应已缓存快照");
        // 原 host(player0) 掉线，client(player1) 接管为 new host。
        let mut host = HostLockstep::takeover(cli, 1, 2, vec![0], vec![None], vec![true], vec![None], None);
        // 新 host 从快照 seq 继续产帧（next_seq = 42）。
        host.set_local_input(Some(vec![99])); // 新 host(player1) 的输入
        let (seq, frame) = host.try_emit().expect("新 host 应收齐（player0 掉线占位 + 自身输入）后产帧");
        assert_eq!(seq, 42, "新 host 应从缓存快照的 seq 续打");
        // 产帧应含：player0(掉线默认) + player1(新 host)。
        assert_eq!(frame.len(), 2, "2 人局迁移后仍产 2 个玩家的帧");
        assert!(frame.iter().any(|(i, b)| *i == 0 && !b.is_empty()), "player0 用默认占位输入");
        assert!(frame.iter().any(|(i, b)| *i == 1 && b == &vec![99]), "player1 = 新 host 输入");
    }

    /// S7：原 host 在首个快照周期前掉线（client 无任何缓存快照）时，新 host 仍能从
    /// 「本端已回放 world + 期望帧 seq」基线接管续打，而不是因快照缺失导致零 host。
    #[test]
    fn host_takeover_resumes_without_cached_snapshot() {
        let (mut ht, ct) = pair();
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 16384];
        // 前置：不注入任何 Snapshot，client 无缓存快照。
        assert!(cli.cached_snapshot().is_none(), "前置：client 应无任何缓存快照");
        // 模拟本端已回放若干帧（期望帧 = 17），并以该帧序 world 字节作为接管基线。
        let baseline_seq: u64 = 17;
        let baseline_world = vec![7u8, 7, 7];
        // 原 host(player0) 掉线，client(player1) 接管为 new host，fallback = (本端 world, 期望帧 seq)。
        let mut host = HostLockstep::takeover(
            cli, 1, 2, vec![0], vec![None], vec![true], vec![None],
            Some((baseline_world.clone(), baseline_seq)),
        );
        assert_eq!(
            host.current_snapshot(),
            Some(&(baseline_world.clone(), baseline_seq)),
            "无缓存快照时应以 fallback 为基线快照"
        );
        host.set_local_input(Some(vec![99])); // 新 host(player1) 输入
        let (seq, frame) = host.try_emit().expect("新 host 应能从 baseline 产帧");
        assert_eq!(seq, baseline_seq, "新 host 应从 fallback 基线 seq 续打");
        assert_eq!(frame.len(), 2, "2 人局迁移后仍产 2 个玩家的帧");
        assert!(frame.iter().any(|(i, b)| *i == 0 && !b.is_empty()), "player0 用默认占位输入");
        assert!(frame.iter().any(|(i, b)| *i == 1 && b == &vec![99]), "player1 = 新 host 输入");
    }

    /// 阶段 3（主机迁移）：新 host 不是 player 0 时，产帧的 host 输入 index 用 `host_index`（非 0），
    /// 且掉线的原 host(player0) 用默认输入占位——验证重构后的 index 模型在迁移下正确。
    #[test]
    fn host_takeover_nonzero_index_emits_correct_frames() {
        use std::cell::RefCell;
        use std::rc::Rc;
        let host_peer_addr = std::net::SocketAddr::from(([127, 0, 0, 1], 4000));
        let p1_peer_addr = std::net::SocketAddr::from(([127, 0, 0, 1], 4001));
        let host_peer = Peer::Udp(host_peer_addr);
        let p1_peer = Peer::Udp(p1_peer_addr);
        let host_inbox = Rc::new(RefCell::new(std::collections::VecDeque::new()));
        let p1_inbox = Rc::new(RefCell::new(std::collections::VecDeque::new()));
        // 迁移的 client（player2，新 host）用 ht 作 transport；在线 client（player1）用 p1t。
        // 注：FakeTransport 用自身 `peer_addr` 作为所收包的来源；R4① 要求「来源 == 当前 host」，
        // 故这两个客户的 transport 的 `peer_addr` 都需等于它们认为的 host（4000）。
        let ht = FakeTransport { inbox: host_inbox.clone(), peer_inbox: p1_inbox.clone(), peer_addr: host_peer_addr, drop_seqs: Vec::new() };
        let mut p1t = FakeTransport { inbox: p1_inbox.clone(), peer_inbox: host_inbox.clone(), peer_addr: host_peer_addr, drop_seqs: Vec::new() };
        let mut cli = ClientLockstep::new(ht, 2, host_peer.clone()); // player2 (新 host)
        let mut rcv = [0u8; 16384];
        // 注入快照到 cli(ht) 的 inbox（借 p1t 向 host 发），让 cli 缓存。
        let snap = Packet::Snapshot { world_bytes: vec![9, 9, 9], seq: 7, your_index: 0xFF };
        p1t.send_to(&snap.encode(), &host_peer).unwrap();
        cli.step_frame(&mut rcv).unwrap();
        cli.transport.peer_addr = p1_peer_addr; // subsequent new-host input really comes from player 1
        // 原 3 人局：host(player0) 掉线，本端(player2) 接管。其他参与端 index = [0(掉线原host), 1(在线player1)]。
        let mut host = HostLockstep::takeover(cli, 2, 3, vec![0, 1], vec![None, Some(p1_peer.clone())], vec![true, false], vec![None, Some(555)], None);
        host.set_local_input(Some(vec![77])); // 新 host(player2) 输入
        // 在线 client（player1）上行输入给新 host。
        let mut p1_cli = ClientLockstep::new(p1t, 1, host_peer.clone());
        p1_cli.send_input(&vec![66]).unwrap();
        host.poll(&mut rcv); // 收 player1 输入 → 记进对应槽位
        let (seq, frame) = host.try_emit().expect("新 host 应收齐（player0 掉线占位 + player1 在线 + 自身）后产帧");
        assert_eq!(seq, 7, "新 host 应从缓存快照的 seq 续打");
        assert_eq!(frame.len(), 3, "3 人局迁移后仍产 3 个玩家的帧");
        assert!(frame.iter().any(|(i, b)| *i == 0 && !b.is_empty()), "player0 默认占位");
        assert!(frame.iter().any(|(i, b)| *i == 1 && b == &vec![66]), "player1 在线 client 输入");
        assert!(frame.iter().any(|(i, b)| *i == 2 && b == &vec![77]), "player2 = 新 host 输入（host_index 非 0）");
        assert_eq!(host.expected_clients(), 2, "迁移后 expected = 其他参与端数");
    }

    /// 阶段 3（主机迁移）：client 端把 host 重定向到新 host（`retarget_host`），之后 host_peer 更新。
    #[test]
    fn client_retarget_host_after_migration() {
        let (_ht, ct) = pair();
        let mut cli = ClientLockstep::new(ct, 2, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        assert_eq!(cli.host_peer(), Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))), "初始 host 为原 host");
        cli.retarget_host(Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4001))));
        assert_eq!(cli.host_peer(), Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4001))), "重定向到新 host 后 host_peer 更新");
    }

    /// 阶段 3 修复：client 在 fighting 阶段（step_frame）收到 `Takeover` 也缓存（含来源），迁移时 `take_latest_takeover` 可取到，
    /// 避免「新 host 单次广播 Takeover，而 client 尚未进入迁移时错过」。
    #[test]
    fn client_caches_takeover_in_step_frame_for_migration() {
        let (mut ht, ct) = pair();
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 16384];
        let host_peer = Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000)));
        // 新 host 向 client 广播 Takeover（模拟：用 ht 的 peer 通道投递到 cli 的 inbox；
        // FakeTransport 下 cli 收到的来源 = ct.peer_addr = host_peer(4000)）。
        let tk = Packet::Takeover { seq: 42, participants: vec![111, 222] };
        ht.send_to(&tk.encode(), &host_peer).unwrap();
        // client 在正常 step_frame（fighting）里收包：缓存 Takeover，不推进 expect_seq。
        assert_eq!(cli.expect_seq(), 0);
        let _ = cli.step_frame(&mut rcv).unwrap();
        assert_eq!(cli.expect_seq(), 0, "缓存 Takeover 不得推进帧序");
        let cached = cli.take_latest_takeover().expect("应缓存新 host 的 Takeover（含来源）");
        assert_eq!(cached.1, 42);
        assert!(cached.0 == host_peer, "缓存的来源应为发送者 peer");
        assert!(cli.take_latest_takeover().is_none(), "取走后应清空");
    }

    /// 分歧检测：host 广播状态哈希 → client 在 step_frame 里缓存 → 按 seq 取走比对（取走后清空）。
    #[test]
    fn client_shop_timer_ignores_snapshots_behind_the_current_frame_boundary() {
        use game_core::meta::{MatchConfig, MatchState};
        use game_core::world_ser::{pack_snapshot, world_to_bytes};

        let (mut host, transport) = pair();
        let peer = Peer::Udp(SocketAddr::from(([127, 0, 0, 1], 4000)));
        let mut client = ClientLockstep::new(transport, 1, peer);
        let mut meta = MatchState::new(MatchConfig::default(), &[0, 1], 8);
        meta.begin_first_round_config();
        meta.learn_remaining = 1.0;
        let world = world_to_bytes(&game_core::world::World::new(2, 55));
        let snapshot = |seq, meta: &MatchState| Packet::Snapshot {
            world_bytes: pack_snapshot(&world, meta), seq, your_index: 0xff,
        }.encode();
        let mut buf = vec![0; 256 * 1024];

        host.send_to(&snapshot(0, &meta), &peer).unwrap();
        client.pump_learning(&mut buf).unwrap();
        assert_eq!(client.take_host_learn(), Some((1, 1.0)));

        for _ in 0..2 {
            assert!(!client.pump_learning(&mut buf).unwrap());
            assert_eq!(client.take_host_learn(), None, "one dated snapshot must not repeatedly reset the local countdown");
        }
        // The host can publish new time samples without advancing any combat frame.
        meta.learn_remaining = 0.5;
        host.send_to(&snapshot(0, &meta), &peer).unwrap();
        client.pump_learning(&mut buf).unwrap();
        assert_eq!(client.take_host_learn(), Some((1, 0.5)));
        assert_eq!(client.take_host_learn(), None);

        // Leave a sample unread until the first combat frame puts it behind the barrier.
        host.send_to(&snapshot(0, &meta), &peer).unwrap();
        client.pump_learning(&mut buf).unwrap();

        host.send_to(&Packet::Frame { seq: 0, entries: vec![] }.encode(), &peer).unwrap();
        assert!(client.step_frame(&mut buf).unwrap().is_some());
        assert_eq!(client.take_host_learn(), None);
        host.send_to(&snapshot(0, &meta), &peer).unwrap();
        client.pump_learning(&mut buf).unwrap();
        assert_eq!(client.take_host_learn(), None, "late pre-fight snapshot shares the shop's round number");

        meta.tick_learning(0.5);
        host.send_to(&snapshot(1, &meta), &peer).unwrap();
        client.pump_learning(&mut buf).unwrap();
        assert_eq!(client.take_host_learn(), None, "fighting only supplies a world snapshot");

        meta.finish_round(vec![0, 1]);
        host.send_to(&snapshot(1, &meta), &peer).unwrap();
        client.pump_learning(&mut buf).unwrap();
        assert_eq!(client.take_host_learn(), Some((1, meta.learn_remaining)));
    }

    #[test]
    fn client_caches_state_hash_for_desync_check() {
        let (mut ht, ct) = pair();
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 16384];
        let host_peer = Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000)));
        ht.send_to(&Packet::StateHash { seq: 42, hash: 0xDEAD_BEEF }.encode(), &host_peer).unwrap();
        let _ = cli.step_frame(&mut rcv).unwrap();
        assert_eq!(cli.take_state_hash_for(42), Some(0xDEAD_BEEF), "应缓存并取到该 seq 的哈希");
        assert_eq!(cli.take_state_hash_for(42), None, "取走后应清空");
    }

    /// 阶段 2（快照广播）：host `broadcast_snapshot` 把快照广播给所有 client，client 在正常收帧循环
    /// （step_frame）里顺带缓存到 `latest_snapshot`（不应用、不推进），`take_latest_snapshot` 可取走。
    /// 锁死「每端都持有最新快照、具备 host 掉线接管能力」。
    #[test]
    fn host_broadcasts_snapshot_client_caches_it() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 2, true); // host=0 + client1
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 16384];

        // 先让 client 发一次输入，host 登记该 client peer（否则 broadcast_snapshot 无人可广播）。
        cli.send_input(&encode_input(1)).unwrap();
        host.poll(&mut rcv);

        // host 广播一份快照（seq=10，字节任意确定性内容）。
        host.broadcast_snapshot(b"snap@10".to_vec(), 10, 0xFF);
        assert_eq!(host.current_snapshot(), Some(&(b"snap@10".to_vec(), 10)), "host 本地也应保存最新快照");

        // client 正常 step_frame 收包：应缓存该快照到 latest_snapshot，但 expect_seq 不变（不推进）。
        assert_eq!(cli.expect_seq(), 0);
        let _ = cli.step_frame(&mut rcv).unwrap(); // 消费到 Snapshot（无 Frame，返回 None 不推进）
        assert_eq!(cli.expect_seq(), 0, "缓存快照不得推进 expect_seq");
        let cached = cli.cached_snapshot().expect("client 应缓存 host 广播的快照");
        assert_eq!(cached, (b"snap@10".to_vec(), 10), "缓存内容与 host 广播一致");

        // 再广播新快照覆盖旧值。
        host.broadcast_snapshot(b"snap@11".to_vec(), 11, 0xFF);
        let _ = cli.step_frame(&mut rcv).unwrap();
        assert_eq!(cli.cached_snapshot(), Some((b"snap@11".to_vec(), 11)), "新快照覆盖旧缓存");
    }

    /// 「人不满也启动」：建房上限 3（host+2 client），但只有 client1 进场就绪；host 设参与集 `[client1 参与, client2 不参与]`，
    /// 产帧 / 就绪 / 配置判定仅对参与集要求，vacant 槽位排除在局外。锁死“人不满但全员（现有者）就绪也能启动”。
    #[test]
    fn participants_underfull_start_only_active() {
        let (ht, ct) = pair();
        let mut host = HostLockstep::new(ht, 3, true); // host=0 + client1 + client2（expected=2）
        let mut cli = ClientLockstep::new(ct, 1, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 4096];

        // 未设参与集前（满员判定）：缺 client2 输入也可用默认占位产帧（固定节拍，host 不停摆）。
        assert!(!host.saw_all_clients(), "满员判定：client2 缺席时不全在场");
        cli.send_input(&encode_input(1)).unwrap();
        host.poll(&mut rcv);
        host.set_local_input(Some(vec![9]));
        let (seq0, entries0) = host.try_emit().expect("固定节拍：缺 client2 输入也用默认占位产帧");
        assert_eq!(seq0, 0);
        let players0: Vec<u8> = entries0.iter().map(|(i, _)| *i).collect();
        assert_eq!(players0, vec![0, 1, 2], "满员判定：host + client1 + client2（默认占位）");

        // 设参与集：只 client1 参与 → 只要求 client1。
        assert!(host.set_participants(&[true, false]));
        // 重新上行一条输入（上一帧 try_emit 已消耗在场信号）；再断言参与集“全在场”。
        cli.send_input(&encode_input(2)).unwrap();
        host.poll(&mut rcv);
        assert!(host.saw_all_clients(), "按参与集只在场的 client1 应视为全在场");

        // 产帧：只含 player0(host) + player1(client1)，不含 player2。
        let (seq, entries) = host.try_emit().expect("按参与集应能产帧");
        let players: Vec<u8> = entries.iter().map(|(i, _)| *i).collect();
        assert_eq!(seq, 1, "固定节拍下上一帧已用 seq=0");
        assert_eq!(players, vec![0, 1], "产帧只应含参与玩家 host 与 client1");
        assert!(!players.contains(&2), "未参与的 client2 不应出现在帧里");

        // 就绪仅对参与集：client1 就绪 → all_clients_ready true（不要求 client2）。
        assert!(!host.all_clients_ready());
        cli.send_ready_state(true).unwrap();
        host.poll(&mut rcv);
        assert!(host.all_clients_ready(), "参与集就绪即可（client2 不参与不要求）");

        // 配置同步仅对参与集：host local cfg + client1 cfg → all_cfgs true（不要求 client2）。
        host.set_local_cfg(vec![0]);
        cli.send_cfg(&vec![1]).unwrap();
        let mut rcv2 = [0u8; 4096];
        host.poll_cfg(&mut rcv2);
        assert!(host.all_cfgs(), "参与集配置就绪即可（client2 不参与不要求）");
        let merged = host.collect_cfgs().unwrap();
        let players_cfg: Vec<u8> = merged.iter().map(|(i, _)| *i).collect();
        assert_eq!(players_cfg, vec![0, 1], "合并配置只应含参与玩家");
    }

    /// 稀疏参与收缩：只 host + client2 参与（client1 缺席），参与玩家【原 index】收缩为连续 [0,2]→new 0,1，
    /// 使 host/client 能以“本局参与数”建等量角色（不满员时两端角色数量一致）。
    #[test]
    fn participants_sparse_reindex() {
        let (ht, ct) = pair();
        // host=0 + client1(槽1) + client2(槽2)，只 client2(slot 1，orig player 2) 参与。
        let mut host = HostLockstep::new(ht, 3, true);
        // 模拟 client2（实际 slot=1，orig player 2）的 ClientLockstep（my_index=2）。
        let mut cli = ClientLockstep::new(ct, 2, Peer::Udp(std::net::SocketAddr::from(([127, 0, 0, 1], 4000))));
        let mut rcv = [0u8; 4096];

        assert!(host.set_participants(&[false, true])); // client1 不参与、client2 参与
        assert_eq!(host.participants_count(), 2);

        // 只给参与者输入（client2 上行 + host 本地）→ 应能产帧，且 new index 连续 [0,1]。
        cli.send_input(&encode_input(7)).unwrap();
        host.poll(&mut rcv);
        host.set_local_input(Some(vec![9]));
        let (_, entries) = host.try_emit().expect("按参与集应能产帧");
        let players: Vec<u8> = entries.iter().map(|(i, _)| *i).collect();
        assert_eq!(players, vec![0, 1], "产帧 new index 应收缩为连续 0,1（不含缺席的 player1）");

        // 配置同步只对参与集；broadcast 的 participants 也应反映收缩。
        host.set_local_cfg(vec![0]);
        cli.send_cfg(&vec![1]).unwrap();
        host.poll_cfg(&mut rcv);
        let merged = host.collect_cfgs().unwrap();
        assert_eq!(merged.len(), 2);
        let p: Vec<u8> = merged.iter().map(|(i, _)| *i).collect();
        assert_eq!(p, vec![0, 1]);
        host.broadcast_cfgs(&merged);
        let (got, parts) = cli.recv_cfg_all(&mut rcv).unwrap().expect("client 应收 PlayerCfgAll");
        assert_eq!(parts, vec![0, 2], "广播的参与列表应为原 index 收缩");
        assert_eq!(got.len(), 2);
    }
}

