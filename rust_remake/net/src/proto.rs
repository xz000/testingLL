//! 网络层字节协议：定义所有包的类型与编解码（传输无关）。
//!
//! 设计：每类包用 `Packet` 枚举表达，`encode` 编成字节、`decode` 从字节还原。
//! 所有解析带边界检查，非法包返回 `None`（上层忽略）。
//! 本层只依赖纯字节，不依赖 socket / ggez，可无头单测。
//!
//! 包类型（tag 首字节）：
//! - `TAG_JOIN=1`     client→host 空串，申请加入。
//! - `TAG_ACK=2`      host→client `[total][my_index]`。
//! - `TAG_INPUT=3`    client→host `[index][input_bytes]`。
//! - `TAG_FRAME=4`    host→client `[seq:u64][count:u16][(idx)(len)(bytes)...]`。
//! - `TAG_READY=5`    client→host 空串，准备就绪。
//! - `TAG_GO=6`       host→client `[start_seq:u64]` 统一起始。
//! - `TAG_REQ_FRAME=7` client→host `[missing_seq:u64]` 请求补发缺失帧。
#![allow(clippy::type_complexity)] // 网络二进制签名固有，允许。

use crate::frame::{frame_packet, parse_frame, up_packet};

pub const TAG_JOIN: u8 = 1;
pub const TAG_ACK: u8 = 2;
pub const TAG_INPUT: u8 = 3;
pub const TAG_FRAME: u8 = 4;
pub const TAG_READY: u8 = 5;
pub const TAG_GO: u8 = 6;
pub const TAG_REQ_FRAME: u8 = 7;
pub const TAG_SKILL: u8 = 8;
pub const TAG_SKILL_ALL: u8 = 9;
pub const TAG_SNAPSHOT: u8 = 10;
pub const TAG_RESYNC: u8 = 11;
pub const TAG_RECONNECT: u8 = 12;
/// 就绪状态变更：client→host，`index` 玩家序号 + 是否就绪（可反复 toggle，供房间界面显示/取消就绪）。
pub const TAG_PLAYER_READY: u8 = 13;
/// host→client：全体就绪，通知 client 去进入开局配置菜单。
pub const TAG_START_CONFIG: u8 = 14;
/// host→client：房间「就绪状态快照」：`entries` 为各玩家 `(玩家序号, 是否就绪)`（含 host 槽 0）。
/// 每端据此显示所有成员的实时就绪状态，保证多人界面一致。
pub const TAG_ROSTER_READY: u8 = 15;
/// client→host：房间阶段的状态包：`index` + 就绪标志 + 输入在场字节（三合一）。
/// 因为 P2P 下 Input 在场已被验证可靠送达、但独立 PlayerReady 常丢，故把就绪折进同一在场包，天然可靠。
pub const TAG_ROOM_STATE: u8 = 16;
/// 新 host（原某 client）→ 其余 client：主机迁移接管信号，`seq`=新 host 接管基线（快照 seq）。
/// 收到者据此把 host 重定向到来源（新 host）、用其广播的快照重建并对齐续打。
pub const TAG_TAKEOVER: u8 = 17;
/// host → 所有 client：本局参与玩家的稳定身份（SteamID）列表，供各端在 host 掉线时确定性选举新 host。
pub const TAG_PARTICIPANTS: u8 = 18;
/// host → 所有 client：周期性世界状态哈希（分歧检测）。`[seq:u64][hash:u64]`，`seq` = 该哈希对应的帧号。
/// client 推进到同 seq 时比对自己世界的哈希，不一致即判定帧同步分歧（desync）。
pub const TAG_STATE_HASH: u8 = 19;
/// R7：client→host 暂停/恢复请求。`identity`=发起者稳定身份，`resume`=true 表示请求恢复（否则请求暂停）。
/// 由 host 仲裁（额度/冷却）后广播 `PauseState`生效，避免各端各自暂停导致不一致。
pub const TAG_PAUSE_REQ: u8 = 20;
/// R7：host→所有 client 暂停状态（权威）。`paused`=当前是否暂停，`by`=发起者身份，
/// `resume_in`=恢复倒计时剩余帧（>0 表示正在恢复；0 且 paused 表示暂停中），`remaining`=各参与者剩余暂停次数。
/// `by == 0 && paused == true` = **系统暂停**（换主机自动暂停）；玩家暂停必须 `by != 0`（见 `request_pause`）。
/// `present`/`total` = 换主机暂停期间的“已联系上 / 应到”玩家数（含 host；仅系统暂停时有意义）。
pub const TAG_PAUSE_STATE: u8 = 21;
/// 主动离场广播：client→host（非房主主动离开）或 host→all（房主主动离开），`identity`=离场者稳定身份。
/// 运行期包（不进 World），best-effort；丢失由 3s 掉线兜底。
/// - host 收到 → 立即 `mark_dropped` + 更新并广播在线集；
/// - client 收房主发的 → 立即进入迁移选举（跳过 3s stale + probe）。
pub const TAG_LEAVE: u8 = 22;

/// host→all：本局**全量参与名单**（含已离场者的占位 id，按 player index 排列）。
/// 与 `TAG_PARTICIPANTS`（在线子集，供"已离开"标记）区分：此包是学习期就下发的**权威名单**，
/// 各端据此维护 `steam_participants`（迁移选举/索引），不再靠大厅 roster 兜底。运行期包，不进 World。
pub const TAG_PARTICIPANTS_ALL: u8 = 23;
pub const TAG_SKILL_FINAL: u8 = 24;
pub const TAG_SKILL_VERIFIED: u8 = 25;
/// Optional diagnostic for the unified timeline. No response or frame dependency.
pub const TAG_MATCH_STATE_HASH: u8 = 26;
pub const TAG_RETURN_REQUEST: u8 = 27;
pub const TAG_RETURN_STATE: u8 = 28;

/// 一帧内各玩家的 `(玩家序号, 输入字节)`（已拷贝）。
pub type FrameData = Vec<(u8, Vec<u8>)>;

/// 网络层可发送/接收的包。
#[derive(Debug, Clone, PartialEq)]
pub enum Packet {
    /// client 申请加入，附本端稳定身份（u64，未来=SteamID；局域网可随机，重连/按身份取槽用）。
    Join { identity: u64 },
    /// host 确认序号：`my_index` + 总人数 + 本端稳定身份回显。
    Ack { my_index: u8, players: u8, identity: u64 },
    /// client 本机输入：`index` + 已编码字节。
    Input { index: u8, bytes: Vec<u8> },
    /// host 广播整帧：`seq` + 全玩家输入。
    Frame { seq: u64, entries: FrameData },
    /// client 准备就绪（空）。
    Ready,
    /// host 统一起始：各端从 `start_seq` 开始推进。
    Go { start_seq: u64 },
    /// client 请求补发缺失帧：`seq` 为缺失的那一帧。
    ReqFrame { seq: u64 },
    /// client→host：上报本玩家最终配置快照（编码后的 `game_core::progress::PlayerConfig` 字节）。
    /// 学习阶段结束/就绪时发送。
    PlayerCfg { index: u8, round: u32, bytes: Vec<u8> },
    /// Steam: the player's frozen configuration after the shopping deadline.
    PlayerCfgFinal { index: u8, round: u32, bytes: Vec<u8> },
    /// Steam: the player applied and checked the authoritative configuration for this round.
    PlayerCfgVerified { index: u8, round: u32, digest: u64 },
    /// host→所有端：广播下一局所有玩家的完整配置快照（各端据此确定性初始化下一局）。
    /// `participants`=本局参与玩家的【原 index】有序列表（host=0 在首；new/本局 index = 在列表中的位置），
    /// 供各端把参与玩家收缩成连续 0..P-1 并知道自身 new index（不满员时对齐角色数量）。
    PlayerCfgAll { round: u32, entries: Vec<(u8, Vec<u8>)>, participants: Vec<u8> },
    /// client→host：请求重连，附本端稳定身份（Steam=SteamID；局域网=握手时登记的身份）
    /// 与已知的最后 seq（校验用）。host 按身份找回槽位，而非只靠来源端点。
    ReconnectReq { identity: u64, last_known_seq: u64 },
    /// A new Steam client has a match ticket, no progress or rollback rights.
    ReturnRequest { identity: u64, match_id: u64, request_id: u64 },
    /// One targeted baseline and stream barrier. The snapshot embeds the full opening.
    ReturnState { request_id: u64, seq: u64, your_index: u8, world_bytes: Vec<u8> },
    /// client→host：就绪状态变更（`index`=玩家序号，`ready`=是否就绪；可反复 toggle 供取消就绪）。
    PlayerReady { index: u8, ready: bool },
    /// host→client：房间就绪状态快照（含 host 槽 0）。`entries` = 各玩家 `(序号, ready)`。
    /// `manual_ms` = host「不满员手动倒计时」的剩余毫秒（host 按回车确认后广播）；0 = 无手动倒计时。
    /// 折进同一包随心跳每帧原子下发，避免独立小包在 Steam P2P 下丢包导致 client 看不到倒计时。
    RosterReady { entries: Vec<(u8, bool)>, manual_ms: u16 },
    /// host→client：全体就绪，进入开局配置菜单。`seq` 为 host 的起始帧号（作填充，避免 Steam P2P 丢过小的包）。
    StartConfig { seq: u64 },
    /// client→host：房间阶段状态包：`index`（玩家序号）+ `ready`（是否就绪）+ `build_done`（是否已选好技能/配完开局）+
    /// `input_bytes`（输入在场信号）。把就绪/配完/在场合并成单包，走可靠的连续上行通道（P2P 下 Input 在场实测可靠）。
    /// `build_done` 用于「开局配置阶段」判定该端是否已配完（host 收齐所有端 build_done 才产首帧统一开战）。
    RoomState { index: u8, ready: bool, build_done: bool, input_bytes: Vec<u8> },
    /// host→重连端：整场 World 快照字节 + 接回 seq。
    Snapshot { world_bytes: Vec<u8>, seq: u64, your_index: u8 },
    /// Directed snapshot with separate uplink and World slots. The uplink slot
    /// stays in the legacy field; the World slot is an optional trailing byte.
    SplitSlotSnapshot { world_bytes: Vec<u8>, seq: u64, uplink_slot: u8, world_slot: u8 },
    /// host→部分端：对齐基线（各端从此 seq 重新确认一条基线后继续）。
    Resync { seq: u64 },
    /// 新 host→其余 client：主机迁移接管信号（`seq`=接管基线，`participants`=接管后的当前在线参与玩家 SteamID）。
    /// `participants` 已排除掉线的旧 host，供各端同步更新参与集，使下一次迁移仍能正确选举（不会把已掉线的旧 host 再选出）。
    Takeover { seq: u64, participants: Vec<u64> },
    /// host→所有 client：本局参与玩家的稳定身份（SteamID）列表（选举新 host 用）。
    Participants { ids: Vec<u64> },
    /// host→all：本局全量参与名单（含离场占位 id），按 player index 排列。见 `TAG_PARTICIPANTS_ALL`。
    ParticipantsAll { ids: Vec<u64> },
    /// host→所有 client：周期性世界状态哈希（分歧检测）。`hash` = host 应用完 `seq` 帧后世界状态的哈希。
    StateHash { seq: u64, hash: u64 },
    /// World after applying seq, scoped to one committed opening in this lobby.
    MatchStateHash { match_id: u64, seq: u64, hash: u64 },
    /// R7：client→host 暂停/恢复请求（`resume`=true 为恢复）。
    PauseReq { identity: u64, resume: bool },
    /// R7：host→所有 client 暂停状态（权威）。`remaining`=各参与者剩余暂停次数（id, left）。
    PauseState { paused: bool, by: u64, resume_in: u16, present: u8, total: u8, remaining: Vec<(u64, u8)> },
    /// 主动离场广播（见 `TAG_LEAVE`）。
    Leave { identity: u64 },
}

// Round zero preserves the existing LAN wire encoding. Scoped Steam games
// send a nonzero round on both the upload and the authoritative broadcast.
fn cfg_round(trailing: &[u8]) -> Option<u32> {
    if trailing.is_empty() {
        Some(0)
    } else {
        let round = u32::from_be_bytes(trailing.try_into().ok()?);
        (round != 0).then_some(round)
    }
}

impl Packet {
    /// 编成字节（纯函数，返回独立 Vec）。
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Packet::Join { identity } => {
                let mut v = Vec::with_capacity(9);
                v.push(TAG_JOIN);
                v.extend_from_slice(&identity.to_be_bytes());
                v
            }
            Packet::Ready => vec![TAG_READY],
            Packet::Ack { my_index, players, identity } => {
                let mut v = Vec::with_capacity(10);
                v.push(TAG_ACK);
                v.push(*players);
                v.push(*my_index);
                v.extend_from_slice(&identity.to_be_bytes());
                v
            }
            Packet::Go { start_seq } => {
                let mut v = Vec::with_capacity(9);
                v.push(TAG_GO);
                v.extend_from_slice(&start_seq.to_be_bytes());
                v
            }
            Packet::Input { index, bytes } => {
                let mut v = Vec::with_capacity(2 + bytes.len());
                v.push(TAG_INPUT);
                v.push(*index);
                v.extend_from_slice(bytes);
                v
            }
            Packet::Frame { seq, entries } => {
                let mut v = Vec::with_capacity(1);
                v.push(TAG_FRAME);
                let refs: Vec<(u8, &[u8])> = entries.iter().map(|(i, b)| (*i, b.as_slice())).collect();
                v.extend(frame_packet(*seq, &refs));
                v
            }
            Packet::ReqFrame { seq } => {
                let mut v = Vec::with_capacity(9);
                v.push(TAG_REQ_FRAME);
                v.extend_from_slice(&seq.to_be_bytes());
                v
            }
            Packet::PlayerCfg { index, round, bytes } | Packet::PlayerCfgFinal { index, round, bytes } => {
                let mut v = Vec::with_capacity(1 + 1 + 2 + bytes.len());
                v.push(if matches!(self, Packet::PlayerCfgFinal { .. }) { TAG_SKILL_FINAL } else { TAG_SKILL });
                v.push(*index);
                v.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
                v.extend_from_slice(bytes);
                if *round != 0 {
                    v.extend_from_slice(&round.to_be_bytes());
                }
                v
            }
            Packet::PlayerCfgVerified { index, round, digest } => {
                let mut v = Vec::with_capacity(14);
                v.extend([TAG_SKILL_VERIFIED, *index]);
                v.extend(round.to_be_bytes());
                v.extend(digest.to_be_bytes());
                v
            }
            Packet::PlayerCfgAll { round, entries, participants } => {
                let mut v = Vec::with_capacity(1 + 2 + participants.len() + 2 + entries.iter().map(|(_, b)| 1 + 2 + b.len()).sum::<usize>());
                v.push(TAG_SKILL_ALL);
                // 顺序：participants(count u16 + 逐 u8)，再 entries。
                v.extend_from_slice(&(participants.len() as u16).to_be_bytes());
                v.extend_from_slice(participants);
                v.extend_from_slice(&(entries.len() as u16).to_be_bytes());
                for (idx, bytes) in entries {
                    v.push(*idx);
                    v.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
                    v.extend_from_slice(bytes);
                }
                if *round != 0 {
                    v.extend_from_slice(&round.to_be_bytes());
                }
                v
            }
            Packet::ReconnectReq { identity, last_known_seq } => {
                let mut v = Vec::with_capacity(17);
                v.push(TAG_RECONNECT);
                v.extend_from_slice(&identity.to_be_bytes());
                v.extend_from_slice(&last_known_seq.to_be_bytes());
                v
            }
            Packet::PlayerReady { index, ready } => {
                vec![TAG_PLAYER_READY, *index, if *ready { 1 } else { 0 }]
            }
            Packet::StartConfig { seq } => {
                let mut v = vec![TAG_START_CONFIG];
                v.extend_from_slice(&seq.to_be_bytes());
                v
            }
            Packet::RosterReady { entries, manual_ms } => {
                let mut v = Vec::with_capacity(1 + 1 + entries.len() * 2 + 2);
                v.push(TAG_ROSTER_READY);
                v.push(entries.len() as u8);
                let mut sorted: Vec<(u8, bool)> = entries.clone();
                sorted.sort_by_key(|(i, _)| *i);
                for (i, r) in sorted {
                    v.push(i);
                    v.push(if r { 1 } else { 0 });
                }
                v.extend_from_slice(&manual_ms.to_be_bytes());
                v
            }
            Packet::RoomState { index, ready, build_done, input_bytes } => {
                let mut v = Vec::with_capacity(5 + input_bytes.len());
                v.push(TAG_ROOM_STATE);
                v.push(*index);
                v.push(if *ready { 1 } else { 0 });
                v.push(if *build_done { 1 } else { 0 });
                v.extend_from_slice(&(input_bytes.len() as u16).to_be_bytes());
                v.extend_from_slice(input_bytes);
                v
            }
            Packet::Snapshot { world_bytes, seq, your_index }
            | Packet::SplitSlotSnapshot { world_bytes, seq, uplink_slot: your_index, .. } => {
                // 长度用 u32：世界快照可超 64KiB，用 u16 会静默截断导致重连端拿到损坏快照。
                let mut v = Vec::with_capacity(1 + 4 + world_bytes.len() + 8 + 1);
                v.push(TAG_SNAPSHOT);
                v.extend_from_slice(&(world_bytes.len() as u32).to_be_bytes());
                v.extend_from_slice(world_bytes);
                v.extend_from_slice(&seq.to_be_bytes());
                // `0xFF` is reserved for periodic broadcast snapshots.
                v.push(*your_index);
                if let Packet::SplitSlotSnapshot { world_slot, .. } = self {
                    v.push(*world_slot);
                }
                v
            }
            Packet::Resync { seq } => {
                let mut v = Vec::with_capacity(9);
                v.push(TAG_RESYNC);
                v.extend_from_slice(&seq.to_be_bytes());
                v
            }
            Packet::Takeover { seq, participants } => {
                let mut v = Vec::with_capacity(9 + 2 + participants.len() * 8);
                v.push(TAG_TAKEOVER);
                v.extend_from_slice(&seq.to_be_bytes());
                v.extend_from_slice(&(participants.len() as u16).to_be_bytes());
                for id in participants {
                    v.extend_from_slice(&id.to_be_bytes());
                }
                v
            }
            Packet::Participants { ids } => {
                let mut v = Vec::with_capacity(1 + 2 + ids.len() * 8);
                v.push(TAG_PARTICIPANTS);
                v.extend_from_slice(&(ids.len() as u16).to_be_bytes());
                for id in ids {
                    v.extend_from_slice(&id.to_be_bytes());
                }
                v
            }
            Packet::ParticipantsAll { ids } => {
                let mut v = Vec::with_capacity(1 + 2 + ids.len() * 8);
                v.push(TAG_PARTICIPANTS_ALL);
                v.extend_from_slice(&(ids.len() as u16).to_be_bytes());
                for id in ids {
                    v.extend_from_slice(&id.to_be_bytes());
                }
                v
            }
            Packet::StateHash { seq, hash } => {
                let mut v = Vec::with_capacity(17);
                v.push(TAG_STATE_HASH);
                v.extend_from_slice(&seq.to_be_bytes());
                v.extend_from_slice(&hash.to_be_bytes());
                v
            }
            Packet::ReturnRequest { identity, match_id, request_id } => {
                let mut v = Vec::with_capacity(25);
                v.push(TAG_RETURN_REQUEST);
                v.extend(identity.to_be_bytes());
                v.extend(match_id.to_be_bytes());
                v.extend(request_id.to_be_bytes());
                v
            }
            Packet::ReturnState { request_id, seq, your_index, world_bytes } => {
                let mut v = Vec::with_capacity(22 + world_bytes.len());
                v.push(TAG_RETURN_STATE);
                v.extend(request_id.to_be_bytes());
                v.extend(seq.to_be_bytes());
                v.push(*your_index);
                v.extend((world_bytes.len() as u32).to_be_bytes());
                v.extend(world_bytes);
                v
            }
            Packet::MatchStateHash { match_id, seq, hash } => {
                let mut v = Vec::with_capacity(25);
                v.push(TAG_MATCH_STATE_HASH);
                v.extend_from_slice(&match_id.to_be_bytes());
                v.extend_from_slice(&seq.to_be_bytes());
                v.extend_from_slice(&hash.to_be_bytes());
                v
            }
            Packet::PauseReq { identity, resume } => {
                let mut v = Vec::with_capacity(10);
                v.push(TAG_PAUSE_REQ);
                v.extend_from_slice(&identity.to_be_bytes());
                v.push(if *resume { 1 } else { 0 });
                v
            }
            Packet::PauseState { paused, by, resume_in, present, total, remaining } => {
                let mut v = Vec::with_capacity(1 + 1 + 8 + 2 + 1 + 1 + 2 + remaining.len() * 9);
                v.push(TAG_PAUSE_STATE);
                v.push(if *paused { 1 } else { 0 });
                v.extend_from_slice(&by.to_be_bytes());
                v.extend_from_slice(&resume_in.to_be_bytes());
                v.push(*present);
                v.push(*total);
                v.extend_from_slice(&(remaining.len() as u16).to_be_bytes());
                for (id, left) in remaining {
                    v.extend_from_slice(&id.to_be_bytes());
                    v.push(*left);
                }
                v
            }
            Packet::Leave { identity } => {
                let mut v = Vec::with_capacity(9);
                v.push(TAG_LEAVE);
                v.extend_from_slice(&identity.to_be_bytes());
                v
            }
        }
    }

    /// 从字节解码（带边界检查）；非法/截断返回 `None`。
    pub fn decode(buf: &[u8]) -> Option<Packet> {
        if buf.is_empty() {
            return None;
        }
        match buf[0] {
            TAG_JOIN if buf.len() >= 9 => {
                let identity = u64::from_be_bytes(buf[1..9].try_into().ok()?);
                Some(Packet::Join { identity })
            }
            TAG_READY => Some(Packet::Ready),
            TAG_ACK if buf.len() >= 11 => {
                let players = buf[1];
                let my_index = buf[2];
                let identity = u64::from_be_bytes(buf[3..11].try_into().ok()?);
                Some(Packet::Ack { my_index, players, identity })
            }
            TAG_GO if buf.len() >= 9 => {
                Some(Packet::Go { start_seq: u64::from_be_bytes(buf[1..9].try_into().ok()?) })
            }
            TAG_INPUT if buf.len() >= 2 => Some(Packet::Input {
                index: buf[1],
                bytes: buf[2..].to_vec(),
            }),
            TAG_FRAME => {
                let (seq, entries) = parse_frame(&buf[1..]).ok()?;
                let owned: FrameData = entries.into_iter().map(|(i, b)| (i, b.to_vec())).collect();
                Some(Packet::Frame { seq, entries: owned })
            }
            TAG_REQ_FRAME if buf.len() >= 9 => {
                Some(Packet::ReqFrame { seq: u64::from_be_bytes(buf[1..9].try_into().ok()?) })
            }
            TAG_SKILL | TAG_SKILL_FINAL if buf.len() >= 4 => {
                let index = buf[1];
                let len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
                let end = 4usize + len;
                if end > buf.len() {
                    return None;
                }
                let round = cfg_round(&buf[end..])?;
                let bytes = buf[4..end].to_vec();
                if buf[0] == TAG_SKILL_FINAL {
                    Some(Packet::PlayerCfgFinal { index, round, bytes })
                } else {
                    Some(Packet::PlayerCfg { index, round, bytes })
                }
            }
            TAG_SKILL_VERIFIED if buf.len() == 14 => Some(Packet::PlayerCfgVerified {
                index: buf[1],
                round: u32::from_be_bytes(buf[2..6].try_into().ok()?),
                digest: u64::from_be_bytes(buf[6..14].try_into().ok()?),
            }),
            TAG_SKILL_ALL if buf.len() >= 3 => {
                // 顺序：participants(count u16 + 逐 u8)，再 entries。
                let pcount = u16::from_be_bytes([buf[1], buf[2]]) as usize;
                let p_start = 3usize;
                let p_end = p_start + pcount;
                if p_end + 2 > buf.len() {
                    return None;
                }
                let participants = buf[p_start..p_end].to_vec();
                let count = u16::from_be_bytes([buf[p_end], buf[p_end + 1]]) as usize;
                // 防放大 DoS：每条 entry 至少 3 字节（idx:u8 + len:u16），count 不可能超过 remaining/3。
                let cap = (buf.len().saturating_sub(p_end + 2)) / 3 + 1;
                let mut entries = Vec::with_capacity(count.min(cap));
                let mut pos = p_end + 2;
                for _ in 0..count {
                    if pos + 3 > buf.len() {
                        return None;
                    }
                    let idx = buf[pos];
                    pos += 1;
                    let len = u16::from_be_bytes([buf[pos], buf[pos + 1]]) as usize;
                    pos += 2;
                    if pos + len > buf.len() {
                        return None;
                    }
                    entries.push((idx, buf[pos..pos + len].to_vec()));
                    pos += len;
                }
                let round = cfg_round(&buf[pos..])?;
                Some(Packet::PlayerCfgAll { round, entries, participants })
            }
            TAG_SNAPSHOT if buf.len() >= 14 => {
                let len = u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]) as usize;
                let end = 5usize + len;
                if end + 9 > buf.len() {
                    return None;
                }
                let world_bytes = buf[5..end].to_vec();
                let seq = u64::from_be_bytes(buf[end..end + 8].try_into().ok()?);
                let your_index = buf[end + 8];
                match &buf[end + 9..] {
                    [] => Some(Packet::Snapshot { world_bytes, seq, your_index }),
                    [world_slot] if *world_slot != 0xff && your_index != 0xff =>
                        Some(Packet::SplitSlotSnapshot { world_bytes, seq, uplink_slot: your_index, world_slot: *world_slot }),
                    _ => None,
                }
            }
            TAG_RESYNC if buf.len() >= 9 => {
                Some(Packet::Resync { seq: u64::from_be_bytes(buf[1..9].try_into().ok()?) })
            }
            TAG_RECONNECT if buf.len() >= 17 => {
                let identity = u64::from_be_bytes(buf[1..9].try_into().ok()?);
                let last_known_seq = u64::from_be_bytes(buf[9..17].try_into().ok()?);
                Some(Packet::ReconnectReq { identity, last_known_seq })
            }
            TAG_PLAYER_READY if buf.len() >= 3 => {
                Some(Packet::PlayerReady { index: buf[1], ready: buf[2] != 0 })
            }
            TAG_START_CONFIG if buf.len() >= 9 => {
                Some(Packet::StartConfig { seq: u64::from_be_bytes(buf[1..9].try_into().ok()?) })
            }
            TAG_ROSTER_READY if buf.len() >= 2 => {
                let count = buf[1] as usize;
                let mut entries = Vec::with_capacity(count);
                let mut pos = 2;
                for _ in 0..count {
                    if pos + 2 > buf.len() {
                        return None;
                    }
                    entries.push((buf[pos], buf[pos + 1] != 0));
                    pos += 2;
                }
                // 尾部 2 字节 = 手动倒计时剩余毫秒（无则 0，兼容极短/旧包）。
                let manual_ms = if buf.len() >= pos + 2 {
                    u16::from_be_bytes([buf[pos], buf[pos + 1]])
                } else {
                    0
                };
                Some(Packet::RosterReady { entries, manual_ms })
            }
            TAG_ROOM_STATE if buf.len() >= 6 => {
                let index = buf[1];
                let ready = buf[2] != 0;
                let build_done = buf[3] != 0;
                let len = u16::from_be_bytes([buf[4], buf[5]]) as usize;
                let end = 6usize + len;
                if end > buf.len() {
                    return None;
                }
                Some(Packet::RoomState { index, ready, build_done, input_bytes: buf[6..end].to_vec() })
            }
            TAG_TAKEOVER if buf.len() >= 11 => {
                let seq = u64::from_be_bytes(buf[1..9].try_into().ok()?);
                let count = u16::from_be_bytes([buf[9], buf[10]]) as usize;
                let end = 11usize + count * 8;
                if end > buf.len() {
                    return None;
                }
                let mut participants = Vec::with_capacity(count);
                for i in 0..count {
                    let off = 11 + i * 8;
                    participants.push(u64::from_be_bytes(buf[off..off + 8].try_into().ok()?));
                }
                Some(Packet::Takeover { seq, participants })
            }
            TAG_PARTICIPANTS if buf.len() >= 3 => {
                let count = u16::from_be_bytes([buf[1], buf[2]]) as usize;
                let end = 3usize + count * 8;
                if end > buf.len() {
                    return None;
                }
                let mut ids = Vec::with_capacity(count);
                for i in 0..count {
                    let off = 3 + i * 8;
                    ids.push(u64::from_be_bytes(buf[off..off + 8].try_into().ok()?));
                }
                Some(Packet::Participants { ids })
            }
            TAG_PARTICIPANTS_ALL if buf.len() >= 3 => {
                let count = u16::from_be_bytes([buf[1], buf[2]]) as usize;
                let end = 3usize + count * 8;
                if end > buf.len() {
                    return None;
                }
                let mut ids = Vec::with_capacity(count);
                for i in 0..count {
                    let off = 3 + i * 8;
                    ids.push(u64::from_be_bytes(buf[off..off + 8].try_into().ok()?));
                }
                Some(Packet::ParticipantsAll { ids })
            }
            TAG_STATE_HASH if buf.len() >= 17 => {
                let seq = u64::from_be_bytes(buf[1..9].try_into().ok()?);
                let hash = u64::from_be_bytes(buf[9..17].try_into().ok()?);
                Some(Packet::StateHash { seq, hash })
            }
            TAG_RETURN_REQUEST if buf.len() == 25 => {
                let identity = u64::from_be_bytes(buf[1..9].try_into().ok()?);
                let match_id = u64::from_be_bytes(buf[9..17].try_into().ok()?);
                let request_id = u64::from_be_bytes(buf[17..25].try_into().ok()?);
                (identity != 0 && match_id != 0 && request_id != 0)
                    .then_some(Packet::ReturnRequest { identity, match_id, request_id })
            }
            TAG_RETURN_STATE if buf.len() > 22 => {
                let request_id = u64::from_be_bytes(buf[1..9].try_into().ok()?);
                let seq = u64::from_be_bytes(buf[9..17].try_into().ok()?);
                let len = u32::from_be_bytes(buf[18..22].try_into().ok()?) as usize;
                (request_id != 0 && seq != 0 && seq != u64::MAX && len == buf.len() - 22)
                    .then(|| Packet::ReturnState { request_id, seq, your_index: buf[17], world_bytes: buf[22..].to_vec() })
            }
            TAG_MATCH_STATE_HASH if buf.len() == 25 => {
                let match_id = u64::from_be_bytes(buf[1..9].try_into().ok()?);
                let seq = u64::from_be_bytes(buf[9..17].try_into().ok()?);
                let hash = u64::from_be_bytes(buf[17..25].try_into().ok()?);
                (match_id != 0).then_some(Packet::MatchStateHash { match_id, seq, hash })
            }
            TAG_PAUSE_REQ if buf.len() >= 10 => {
                let identity = u64::from_be_bytes(buf[1..9].try_into().ok()?);
                Some(Packet::PauseReq { identity, resume: buf[9] != 0 })
            }
            TAG_PAUSE_STATE if buf.len() >= 16 => {
                let paused = buf[1] != 0;
                let by = u64::from_be_bytes(buf[2..10].try_into().ok()?);
                let resume_in = u16::from_be_bytes([buf[10], buf[11]]);
                let present = buf[12];
                let total = buf[13];
                let n = u16::from_be_bytes([buf[14], buf[15]]) as usize;
                let mut remaining = Vec::with_capacity(n.min((buf.len().saturating_sub(16)) / 9 + 1));
                let mut pos = 16usize;
                for _ in 0..n {
                    if pos + 9 > buf.len() {
                        return None;
                    }
                    let id = u64::from_be_bytes(buf[pos..pos + 8].try_into().ok()?);
                    pos += 8;
                    let left = buf[pos];
                    pos += 1;
                    remaining.push((id, left));
                }
                Some(Packet::PauseState { paused, by, resume_in, present, total, remaining })
            }
            TAG_LEAVE if buf.len() >= 9 => {
                let identity = u64::from_be_bytes(buf[1..9].try_into().ok()?);
                Some(Packet::Leave { identity })
            }
            _ => None,
        }
    }
}

/// 把单个玩家输入包编码为「input 体」（不带 tag 的 `[index][bytes]`），供判等/测试用。
/// （等价于 `Packet::Input.encode()[1..]`。）
pub fn input_body(index: u8, bytes: &[u8]) -> Vec<u8> {
    up_packet(index, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_all_packets() {
        let cases: Vec<Packet> = vec![
            Packet::Join { identity: 9001 },
            Packet::Ready,
            Packet::Ack { my_index: 3, players: 8, identity: 9001 },
            Packet::Go { start_seq: 7 },
            Packet::Input { index: 2, bytes: vec![1, 2, 3] },
            Packet::Frame {
                seq: 42,
                entries: vec![(0, vec![9; 4]), (1, vec![8]), (2, vec![7, 7])],
            },
            Packet::ReqFrame { seq: 41 },
            Packet::PlayerCfg { index: 2, round: 1, bytes: vec![1, 2, 3, 4] },
            Packet::PlayerCfgAll {
                round: 2,
                entries: vec![(0, vec![10, 20]), (1, vec![30]), (2, vec![])],
                participants: vec![0, 1, 2, 3],
            },
            Packet::ReconnectReq { identity: 123456, last_known_seq: 123 },
            Packet::ReturnRequest { identity: 123456, match_id: 77, request_id: 5 },
            Packet::ReturnState { request_id: 5, seq: 123, your_index: 0, world_bytes: vec![9, 8] },
            Packet::PlayerReady { index: 2, ready: true },
            Packet::StartConfig { seq: 456 },
            Packet::RosterReady { entries: vec![(0, true), (1, false), (2, true)], manual_ms: 5000 },
            Packet::RoomState { index: 1, ready: true, build_done: true, input_bytes: vec![1, 2, 3, 4] },
            Packet::Snapshot { world_bytes: vec![1, 2, 3, 4, 5], seq: 456, your_index: 0xFF },
            Packet::Snapshot { world_bytes: vec![9, 8, 7], seq: 42, your_index: 1 },
            Packet::SplitSlotSnapshot { world_bytes: vec![9, 8, 7], seq: 42, uplink_slot: 3, world_slot: 2 },
            Packet::Resync { seq: 789 },
            Packet::Takeover { seq: 12345, participants: vec![111, 222, 333] },
            Packet::Participants { ids: vec![111, 222, 333] },
            Packet::ParticipantsAll { ids: vec![111, 222, 333, 0] },
            Packet::StateHash { seq: 120, hash: 0xDEAD_BEEF_1234_5678 },
            Packet::MatchStateHash { match_id: 9, seq: 29, hash: 0xDEAD_BEEF_1234_5678 },
            Packet::Leave { identity: 76561198043985466 },
            Packet::PauseReq { identity: 9001, resume: false },
            Packet::PauseReq { identity: 9001, resume: true },
            Packet::PauseState {
                paused: true,
                by: 9001,
                resume_in: 0,
                present: 2,
                total: 3,
                remaining: vec![(111, 3), (222, 2), (333, 0)],
            },
            Packet::PauseState { paused: false, by: 0, resume_in: 0, present: 3, total: 3, remaining: vec![] },
        ];
        for p in cases {
            let enc = p.encode();
            let dec = Packet::decode(&enc).expect("应能解码");
            assert_eq!(dec, p, "协议往返应一致: {p:?}");
        }
    }

    /// 回归 A3：>64KiB 的快照必须完整往返（长度字段曾是 u16，会静默截断 → 重连端拿到损坏快照）。
    #[test]
    fn snapshot_over_64kib_roundtrips() {
        let world_bytes = vec![0xABu8; 70_000];
        let p = Packet::Snapshot { world_bytes: world_bytes.clone(), seq: 999, your_index: 1 };
        match Packet::decode(&p.encode()).expect("应能解码大快照") {
            Packet::Snapshot { world_bytes: got, seq, your_index } => {
                assert_eq!(seq, 999);
                assert_eq!(your_index, 1);
                assert_eq!(got.len(), 70_000, "快照长度被截断");
                assert_eq!(got, world_bytes);
            }
            other => panic!("解码成了别的包: {other:?}"),
        }
    }

    #[test]
    fn decode_rejects_truncated() {
        // Go 需要 9 字节，给 2 字节应拒绝。
        assert!(Packet::decode(&[TAG_GO, 0, 1]).is_none());
        // Ack 需要 10 字节（players+index+identity:u64）。
        assert!(Packet::decode(&[TAG_ACK, 0]).is_none());
        // Join 需要 9 字节（identity:u64）。
        assert!(Packet::decode(&[TAG_JOIN]).is_none());
        // 未知 tag。
        assert!(Packet::decode(&[99, 1, 2, 3]).is_none());
    }

    #[test]
    fn decode_length_guard_exact_boundary_does_not_panic() {
        // Ack 实际需 11 字节（tag+players+index+identity:u64），给恰好 10 字节必须拒绝而非越界 panic。
        assert!(Packet::decode(&[TAG_ACK, 0, 0, 0, 0, 0, 0, 0, 0, 0]).is_none());
        // RoomState 实际需 6 字节（tag+index+ready+build_done+len_hi+len_lo），给恰好 5 字节必须拒绝。
        assert!(Packet::decode(&[TAG_ROOM_STATE, 0, 0, 0, 0]).is_none());
    }

    #[test]
    fn frame_entries_roundtrip() {
        let frame = Packet::Frame {
            seq: 5,
            entries: vec![(0, vec![1, 2]), (3, vec![4])],
        };
        let enc = frame.encode();
        let dec = Packet::decode(&enc).unwrap();
        assert_eq!(dec, frame);
    }
}
