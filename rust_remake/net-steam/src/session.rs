//! `SteamSession` —— 大厅生命周期 + 把 `SteamTransport` 接到 lockstep 的高层封装。
//!
//! 职责（供 `main.rs` 的 `--steam-host` / `--steam-join` 使用）：
//!   - host：`init` → `start_host_create`（公开大厅写 `matchkey` 元数据）→ 每帧 `tick_lobby` 推进。
//!   - client：`init` → `start_join_by_id` / `start_find_and_join`（按 `matchkey` 搜并加入）→ 每帧 `tick_lobby` 推进。
//!   - 大厅操作为帧驱动异步（S12）：`start_*` 注册回调后立即返回，由 `update` 每帧 `run_callbacks` 后调用
//!     `tick_lobby` / `tick_lobby_list` 推进，杜绝主线程 `std::thread::sleep` 忙等。
//!   - 两者都可从大厅成员名单 `LobbyPlayerTable` 得到“成员→玩家槽位 + 稳定身份”，喂给 `set_client_identities`。
//!
//! 复用已就绪的地基：`SteamTransport`（P2P 收发）、`LobbyPlayerTable`（成员→槽位）、
//! `net::lockstep::HostLockstep`/`ClientLockstep`（传输无关），故帧同步/多局/重连零改动。

use crate::stats::{MatchSummary, STAT_KILLS, STAT_MATCHES, STAT_WINS};
use crate::transport_steam::SteamTransport;
use crate::lobby::{format_connect_string, parse_connect_string, LobbyPlayerTable, SteamID};
use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// 大厅 matchkey（会写到大厅元数据，client 按此过滤搜索）。
pub const MATCH_KEY: &str = "matchkey";
/// 默认大厅 key 值（同一房间名）。
pub const MATCH_VALUE: &str = "remake_arena_v1";
/// 大厅元数据：房间名称（键）。
pub const ROOM_NAME_KEY: &str = "room_name";
/// 大厅元数据：房间备注（键）。
pub const ROOM_NOTE_KEY: &str = "room_note";

/// 房间模式（098c nn：1 轮次/2 死亡竞赛/3 化身/4 国王/5 最后生还）——房间列表可见（D13 #1）。
pub const ROOM_MODE_KEY: &str = "room_mode";
/// 大厅元数据：房间总轮数（host 建房时写入；加入者据此对齐 MatchConfig.total_rounds）。
pub const ROOM_ROUNDS_KEY: &str = "room_rounds";
/// 大厅元数据：局与局之间的准备时间（秒，host 建房时写入；加入者据此对齐 MatchConfig.between_rounds_time_secs）。
pub const ROOM_LEARN_KEY: &str = "room_learn";
/// 大厅元数据：开局初始金币（host 建房时写入；加入者据此对齐 MatchConfig.starting_gold）。
pub const ROOM_STARTING_GOLD_KEY: &str = "room_starting_gold";
/// 大厅元数据：每轮固定金币（参与奖，host 建房时写入；加入者据此对齐 MatchConfig.gold_per_round）。
pub const ROOM_GOLD_PER_ROUND_KEY: &str = "room_gold_per_round";

/// 基础生命恢复（HP/s）。098c 里它是主机常量 `-C9`（`In`），默认 `In=.05`/0.1s = 0.5/s。
pub const ROOM_REGEN_KEY: &str = "room_regen";
/// 房间设置（`MatchConfig::to_meta_string()` 的紧凑串）——单键承载全部设置，便于整体替换与变更检测。
pub const ROOM_SETTINGS_KEY: &str = "room_cfg";
/// 大厅元数据：联机兼容版本（`game_core::PROTOCOL_VERSION`）。host 建房时写入，
/// 加入者/列表据此过滤不同版本的游戏（避免改前/改后构建联机导致 desync）。
pub const ROOM_VERSION_KEY: &str = "room_version";
/// Rich Presence 键：好友列表里显示的自定义状态文案（无本地化配置时 Steam 直接显示它）。
pub const PRESENCE_STATUS_KEY: &str = "status";
/// Rich Presence 键：`connect` 会让好友看到「加入游戏」按钮，值由
/// [`crate::lobby::format_connect_string`] 生成、由 [`crate::lobby::parse_connect_string`] 解析。
pub const PRESENCE_CONNECT_KEY: &str = "connect";

/// 好友通过 Steam 发起的「加入游戏」请求（回调线程写入，主循环每帧取用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JoinRequest {
    /// 要加入的大厅 id。
    pub lobby: u64,
    /// 发起请求的好友 SteamID（可能为 0 / 无效，例如从 Steam 界面直接加入）。
    pub from: u64,
}

// ---------------------------------------------------------------------------
// 好友邀请 / Rich Presence
//
// 这些能力只用到 `SteamTransport`（它持有唯一的 `steamworks::Client`），所以做成**自由函数**：
// 进房后 `SteamSession` 会被 `into_transport()` 消费掉、传输归 lockstep 持有，
// 房间里的邀请/状态上报仍要能用（对 `&SteamTransport` 调用即可）。
// ---------------------------------------------------------------------------

/// 把 `CreateLobby` 的 `SteamError` 翻译成可操作的中文提示，方便玩家/开发者判断建房失败原因。
fn create_lobby_error_hint(e: steamworks::SteamError) -> String {
    use steamworks::SteamError;
    match e {
        SteamError::NoConnection => {
            "Steam 客户端未连接（NoConnection）：请确认 Steam 处于在线状态且能联网，然后重试（若刚开机/刚重启 Steam，请稍等它就绪）。".to_string()
        }
        SteamError::AccessDenied => {
            "Steam 拒绝建房（AccessDenied）：可能是当前账号未被授权本应用，请确认你能在 Steam 中正常启动/加入本游戏。".to_string()
        }
        SteamError::Busy | SteamError::InvalidState => {
            "Steam 大厅服务繁忙或状态异常，请稍后重试。".to_string()
        }
        other => format!("lobby create failed: {other:?}"),
    }
}

/// 诊断（R0）：某 peer 的 Steam 网络连接状态（`get_session_connection_info` 的 `state`）。
/// 用于区分「链路真断」（`ClosedByPeer`/`ProblemDetectedLocally`）与「只是应用层没帧」（`Connected`）。
/// 真机验证 V2 用；也供 A 方案（连接状态门控选举）参考。
pub fn peer_connection_state(
    transport: &SteamTransport,
    peer: u64,
) -> Option<steamworks::networking_types::NetworkingConnectionState> {
    use steamworks::networking_types::NetworkingIdentity;
    let identity = NetworkingIdentity::new_steam_id(steamworks::SteamId::from_raw(peer));
    let (state, _info, _realtime) = transport.networking_messages().get_session_connection_info(&identity);
    Some(state)
}

/// 当前大厅 owner 的 SteamID（Steam 仲裁的权威；房主离开后会**自动移交**给剩余成员）。
/// R3' 选举用；`0` = 无大厅/无效。
pub fn lobby_owner(transport: &SteamTransport, lobby: u64) -> u64 {
    use steamworks::LobbyId;
    transport.matchmaking().lobby_owner(LobbyId::from_raw(lobby)).raw()
}

/// 当前大厅成员 SteamID 列表（服务端权威；用于检测断线房主何时被移出、owner 何时移交）。
pub fn lobby_member_ids(transport: &SteamTransport, lobby: u64) -> Vec<u64> {
    use steamworks::LobbyId;
    transport
        .matchmaking()
        .lobby_members(LobbyId::from_raw(lobby))
        .iter()
        .map(|s| s.raw())
        .collect()
}

/// 诊断/控制（R0）：向大厅广播一条消息（经 **Steam 后端**，非 P2P relay）。返回是否成功。
/// 真机验证 V1（房主离开后大厅聊天是否仍可用）；后续 B 方案的 epoch 宣告也会走这条路径。
pub fn send_lobby_chat(transport: &SteamTransport, lobby: u64, bytes: &[u8]) -> bool {
    use steamworks::LobbyId;
    transport
        .matchmaking()
        .send_lobby_chat_message(LobbyId::from_raw(lobby), bytes)
        .is_ok()
}

/// 列出 Steam 好友（供「邀请好友」界面）。在线优先、其次昵称升序；`in_lobby` 标记是否已在房间里。
/// 昵称需先 `request_user_information` 刷新（异步生效；首次可能拿到空昵称，界面重开即正常）。
pub fn list_friends(transport: &SteamTransport, lobby: Option<u64>) -> Vec<FriendInfo> {
    use steamworks::FriendFlags;
    let fr = transport.friends();
    let in_lobby: Vec<u64> = lobby
        .map(|l| {
            transport
                .matchmaking()
                .lobby_members(steamworks::LobbyId::from_raw(l))
                .iter()
                .map(|s| s.raw())
                .collect()
        })
        .unwrap_or_default();
    let mut out: Vec<FriendInfo> = fr
        .get_friends(FriendFlags::IMMEDIATE)
        .into_iter()
        .map(|f| {
            let id = f.id().raw();
            fr.request_user_information(f.id(), true);
            let online = f.state() != steamworks::FriendState::Offline;
            FriendInfo {
                id,
                name: f.name(),
                online,
                in_lobby: in_lobby.contains(&id),
            }
        })
        .collect();
    out.sort_by(|a, b| b.online.cmp(&a.online).then_with(|| a.name.cmp(&b.name)));
    out
}

/// 计算「近期一起玩过」需要标记的目标 SteamID：去掉本机与无效 id（0），去重并保持原顺序。
///
/// Steam 自带的「近期一起玩过的玩家 / Recently Played With」列表靠 [`mark_played_with`]
/// 对同房/同局玩家调用 `ISteamFriends::SetPlayedWith` 填充；本函数只做集合整理（纯函数、可单测）。
pub fn played_with_targets(me: u64, ids: &[u64]) -> Vec<u64> {
    let mut out: Vec<u64> = Vec::with_capacity(ids.len());
    for &id in ids {
        if id == 0 || id == me || out.contains(&id) {
            continue;
        }
        out.push(id);
    }
    out
}

/// 把 `ids` 中除本机外的玩家标记为「近期一起玩过」（填充 Steam 客户端自带的近期玩家列表）。
/// **需在同一房间/同一局游戏中调用**（`SetPlayedWith` 要求当前用户与对方在同一游戏里，关联才生效）。
/// 纯 best-effort：不做错误处理，返回实际标记的人数；集合整理见 [`played_with_targets`]。
pub fn mark_played_with(transport: &SteamTransport, ids: &[u64]) -> usize {
    let targets = played_with_targets(transport.steam_id(), ids);
    let fr = transport.friends();
    for &id in &targets {
        fr.get_friend(steamworks::SteamId::from_raw(id)).set_played_with();
    }
    targets.len()
}

/// 邀请一位好友进房间：`invite_user_to_game(connect 串)`。
/// 好友的游戏若在运行 → 收到 `GameRichPresenceJoinRequested`（据此自动加入大厅）；
/// 未运行 → Steam 用 `+connect_lobby <id>` 启动它（命令行解析见 client）。
pub fn invite_friend(transport: &SteamTransport, lobby: u64, friend_id: u64) {
    let connect = format_connect_string(lobby);
    transport
        .friends()
        .get_friend(steamworks::SteamId::from_raw(friend_id))
        .invite_user_to_game(&connect);
    eprintln!("[steam-invite] invited friend {friend_id} to lobby {lobby} via '{connect}'");
}

/// 打开 Steam 覆盖层的邀请窗口（让房主勾选多位好友一次性邀请）。
pub fn open_invite_dialog(transport: &SteamTransport, lobby: u64) {
    transport
        .friends()
        .activate_invite_dialog(steamworks::LobbyId::from_raw(lobby));
    eprintln!("[steam-invite] opened Steam invite dialog for lobby {lobby}");
}

/// 头像尺寸（Steam 三档固定尺寸，RGBA 字节）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AvatarSize {
    /// 32x32
    Small,
    /// 64x64
    Medium,
    /// 184x184
    Large,
}

impl AvatarSize {
    /// 该档头像的像素边长（Steam 固定；返回的字节数 = 边长² × 4）。
    pub fn side(self) -> u32 {
        match self {
            AvatarSize::Small => 32,
            AvatarSize::Medium => 64,
            AvatarSize::Large => 184,
        }
    }
}

/// 取某位 Steam 用户的头像（RGBA 字节 + 边长）。`None` = Steam 还没把头像拉下来（首次进房常见，稍后重试即可）。
pub fn avatar_rgba(transport: &SteamTransport, steam_id: u64, size: AvatarSize) -> Option<(Vec<u8>, u32)> {
    let f = transport.friends().get_friend(steamworks::SteamId::from_raw(steam_id));
    let bytes = match size {
        AvatarSize::Small => f.small_avatar(),
        AvatarSize::Medium => f.medium_avatar(),
        AvatarSize::Large => f.large_avatar(),
    };
    bytes.map(|b| (b, size.side()))
}

/// 把正方形 RGBA 头像裁成**内切圆**：内切圆以外的像素 alpha 置 0。
///
/// 用途：角色/化身身上的头像是叠在圆形角色体里的，直接用方形图会在四个角露出方角；
/// 裁成内切圆后与角色圆（以及外圈 buff 环）视觉一致。
///
/// 边缘做 1px 羽化（alpha 随到边界的距离线性衰减），避免小尺寸头像出现硬锯齿。
/// `rgba` 按 `side² × 4` 的 RGBA 行主序解释；字节数不足时只处理已有部分（不 panic）。
pub fn circular_crop_rgba(rgba: &mut [u8], side: u32) {
    if side == 0 {
        return;
    }
    let n = side as f32;
    let c = (n - 1.0) / 2.0; // 以像素中心为原点
    let r = n / 2.0;
    for y in 0..side {
        for x in 0..side {
            let dx = x as f32 - c;
            let dy = y as f32 - c;
            let d = (dx * dx + dy * dy).sqrt();
            // d >= r 全透明；r-1..r 之间线性过渡（羽化一圈 1px，抗锯齿）
            let keep = (r - d).clamp(0.0, 1.0);
            if let Some(a) = rgba.get_mut(((y * side + x) * 4 + 3) as usize) {
                *a = (*a as f32 * keep) as u8;
            }
        }
    }
}

/// 到某 peer 的当前 ping（毫秒）。`None` = 还没建立会话 / Steam 暂无测量值
/// （帧同步对延迟敏感，没测出来时界面应显示“--”而不是 0）。
pub fn ping_to(transport: &SteamTransport, peer: u64) -> Option<i32> {
    use steamworks::networking_types::NetworkingIdentity;
    let identity = NetworkingIdentity::new_steam_id(steamworks::SteamId::from_raw(peer));
    let (_state, _info, realtime) = transport.networking_messages().get_session_connection_info(&identity);
    let ping = realtime?.ping();
    (ping > 0).then_some(ping)
}

// ---------------------------------------------------------------------------
// 统计 / 成就 / 排行榜
//
// 规则（该记什么）在 `stats.rs`（纯函数、有单测）；这里只负责**写给 Steam**。
// 全部 best-effort：这些 key 都要在 Steamworks 后台先定义，没配置时 set 会失败，
// 游戏不该因此报错，只打一条日志（真接入时按日志去后台补配置即可）。
// ---------------------------------------------------------------------------

/// 本机的 Steam 统计快照（best-effort 读回；后台没定义该统计 → `None`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatsSnapshot {
    /// 累计场次。
    pub matches: Option<i32>,
    /// 累计胜场。
    pub wins: Option<i32>,
    /// 累计击杀。
    pub kills: Option<i32>,
}

/// 一次战绩上报的结果（供界面提示：解锁了哪些成就、上了多少分、是否有写入失败）。
#[derive(Debug, Clone)]
pub struct MatchRecordReport {
    /// 本地判定应解锁的成就键（Steam 侧是否真解锁取决于后台是否定义了这些 key）。
    pub achievements: Vec<&'static str>,
    /// 本次要上传的排行榜分数。
    pub score: i32,
    /// 是否有任一项写失败（后台未配置 / stats 未就绪）。
    pub had_failure: bool,
}

/// 排行榜一行。
#[derive(Debug, Clone)]
pub struct LeaderboardRow {
    /// 全球名次（1 起）。
    pub rank: i32,
    pub steam_id: u64,
    pub score: i32,
}

/// 异步结果槽：Steam 的查找/下载走 call-result 回调（靠 `run_callbacks` 推进），
/// 回调签名是 `FnOnce + 'static`，借用不到这里的 transport，所以把结果写回调用方持有的共享槽。
pub type Shared<T> = Arc<Mutex<T>>;

/// 新建一个结果槽。
pub fn shared<T>(v: T) -> Shared<T> {
    Arc::new(Mutex::new(v))
}

/// 读回本机统计（需要先在 Steamworks 后台定义同名统计）。
pub fn stats_snapshot(transport: &SteamTransport) -> StatsSnapshot {
    let us = transport.user_stats();
    StatsSnapshot {
        matches: us.get_stat_i32(STAT_MATCHES).ok(),
        wins: us.get_stat_i32(STAT_WINS).ok(),
        kills: us.get_stat_i32(STAT_KILLS).ok(),
    }
}

fn add_stat(
    current: Result<i32, ()>,
    delta: i32,
    write: impl FnOnce(i32) -> Result<(), ()>,
) -> Result<(), &'static str> {
    let current = current.map_err(|_| "read")?;
    let total = current.checked_add(delta).ok_or("overflow")?;
    write(total).map_err(|_| "write")
}

/// 把一场战绩写进 Steam 统计 + 成就（统计是绝对值，所以先读旧值再加增量）。
pub fn record_match_result(transport: &SteamTransport, summary: MatchSummary) -> MatchRecordReport {
    use crate::stats::{achievements_for, leaderboard_score};
    let us = transport.user_stats();
    let mut had_failure = false;

    let deltas: [(&str, i32); 3] = [
        (STAT_MATCHES, 1),
        (STAT_WINS, if summary.won() { 1 } else { 0 }),
        (STAT_KILLS, summary.kills as i32),
    ];
    for (key, delta) in deltas {
        if delta == 0 {
            continue;
        }
        if let Err(stage) = add_stat(us.get_stat_i32(key), delta, |total| us.set_stat_i32(key, total)) {
            had_failure = true;
            eprintln!("[steam-stats] {key} update failed at {stage}");
        }
    }
    let achievements = achievements_for(summary);
    for key in achievements.iter() {
        if us.achievement(key).set().is_err() {
            had_failure = true;
            eprintln!("[steam-stats] unlock {key} failed（后台未定义该成就，或 stats 未就绪）");
        }
    }
    if us.store_stats().is_err() {
        had_failure = true;
        eprintln!("[steam-stats] store_stats failed");
    }
    eprintln!(
        "[steam-stats] recorded: kills={} best=#{} players={} rounds={} achievements={:?}",
        summary.kills, summary.best_placement, summary.players, summary.rounds, achievements
    );
    MatchRecordReport {
        achievements,
        score: leaderboard_score(summary),
        had_failure,
    }
}

/// 异步查找排行榜：结果写进 `slot`（`run_callbacks` 推进后可读）。
pub fn request_leaderboard(transport: &SteamTransport, name: &str, slot: &Shared<Option<steamworks::Leaderboard>>) {
    let name = name.to_string();
    let slot = slot.clone();
    // 回调要 'static，会把 `name` 移进去；查找接口又要一个 &str，所以先克隆一份给同步调用。
    transport
        .user_stats()
        .find_leaderboard(&name.clone(), move |res| match res {
            Ok(Some(lb)) => {
                eprintln!("[steam-lb] leaderboard '{name}' found");
                *slot.lock().unwrap() = Some(lb);
            }
            Ok(None) => eprintln!("[steam-lb] leaderboard '{name}' 不存在（需在 Steamworks 后台建榜）"),
            Err(e) => eprintln!("[steam-lb] find '{name}' failed: {e:?}"),
        });
}

/// 上传排行榜分数（KeepBest：只保留最好成绩）。
pub fn upload_leaderboard_score(transport: &SteamTransport, lb: &steamworks::Leaderboard, score: i32) {
    transport.user_stats().upload_leaderboard_score(
        lb,
        steamworks::UploadScoreMethod::KeepBest,
        score,
        &[],
        move |res| match res {
            Ok(Some(u)) => eprintln!(
                "[steam-lb] score {score} uploaded (rank {} -> {}, changed={})",
                u.global_rank_previous, u.global_rank_new, u.was_changed
            ),
            Ok(None) => eprintln!("[steam-lb] upload {score} rejected（后台未配置该榜？）"),
            Err(e) => eprintln!("[steam-lb] upload failed: {e:?}"),
        },
    );
}

/// 异步下载榜单前 `n` 名，结果写进 `slot`（`run_callbacks` 推进后可读）。
pub fn request_leaderboard_top(
    transport: &SteamTransport,
    lb: &steamworks::Leaderboard,
    n: usize,
    slot: &Shared<Vec<LeaderboardRow>>,
) {
    use steamworks::LeaderboardDataRequest;
    let slot = slot.clone();
    transport.user_stats().download_leaderboard_entries(
        lb,
        LeaderboardDataRequest::Global,
        1,
        n.max(1),
        0,
        move |res| match res {
            Ok(entries) => {
                let rows: Vec<LeaderboardRow> = entries
                    .into_iter()
                    .map(|e| LeaderboardRow {
                        rank: e.global_rank,
                        steam_id: e.user.raw(),
                        score: e.score,
                    })
                    .collect();
                eprintln!("[steam-lb] downloaded {} rows", rows.len());
                *slot.lock().unwrap() = rows;
            }
            Err(e) => eprintln!("[steam-lb] download failed: {e:?}"),
        },
    );
}

/// 写 Rich Presence：`status` 是好友列表里看到的状态文案；`connect` 非空时好友多出「加入游戏」按钮。
pub fn set_presence(transport: &SteamTransport, status: &str, connect: Option<&str>) {
    let fr = transport.friends();
    fr.set_rich_presence(PRESENCE_STATUS_KEY, Some(status));
    fr.set_rich_presence(PRESENCE_CONNECT_KEY, connect);
}

/// 清空 Rich Presence（回主菜单/退出房间时调用，避免好友仍看到「加入游戏」）。
pub fn clear_presence(transport: &SteamTransport) {
    transport.friends().clear_rich_presence();
}

/// 「邀请好友」界面里一位好友的展示信息。
#[derive(Debug, Clone)]
pub struct FriendInfo {
    pub id: u64,
    /// Steam 昵称。
    pub name: String,
    /// 是否在线（含在线/忙/离开等“收得到邀请”的状态）。
    pub online: bool,
    /// 是否已经在当前房间里（已在房间里的人不必再邀请）。
    pub in_lobby: bool,
}

/// 一次大厅会话的封装。
pub struct SteamSession {
    pub transport: SteamTransport,
    /// 我方所在大厅（host 创建后 / client 加入后）。
    pub lobby: Option<steamworks::LobbyId>,
    /// 大厅玩家表（成员→槽位 + 身份）。host/client 各持一致视角。
    pub table: Option<LobbyPlayerTable>,
    /// 待处理的「加入游戏」请求（Steam 回调写入；`take_join_request` 取走）。
    /// 回调只在 `run_callbacks()` 时被泵出，所以持有会话的一端要每帧 pump。
    join_requests: Arc<Mutex<VecDeque<JoinRequest>>>,
    /// H4：`LobbyDataUpdate` 回调记录（`(lobby_id, success)`）——用于 `RequestLobbyData` 探活。
    /// `success=false` ⇒ 该大厅已不存在（**直接查房间**，不依赖大厅列表搜索）。
    lobby_data_updates: Arc<Mutex<VecDeque<(u64, bool)>>>,
    /// 大厅异步操作状态（S12：发起后由 `tick_lobby` 每帧推进，避免主线程 sleep 忙等）。
    pending_lobby: Option<PendingLobbyOp>,
    /// 房间列表异步拉取状态（同上）。
    pending_list: Option<PendingListOp>,
}

/// 大厅异步操作的推进进度（由 `update` 每帧泵 `run_callbacks` 后查询）。
pub enum LobbyProgress {
    /// 无进行中的大厅操作。
    Idle,
    /// 已发起，尚未完成（每帧继续推进）。
    Pending,
    /// 完成（成功或失败）。
    Done(io::Result<steamworks::LobbyId>),
}

/// 房间列表异步拉取的进度。
pub enum LobbyListProgress {
    Idle,
    Pending,
    Done(io::Result<Vec<LobbyInfo>>),
}

/// 进行中的大厅操作类型（驱动 `tick_lobby` 的阶段切换）。
#[derive(Clone, Copy)]
enum LobbyOp {
    Create,
    JoinById,
    FindJoin,
}

/// 大厅操作完成标志（true = 回调已写入结果）。
type LobbyOpDone = std::sync::Arc<std::sync::atomic::AtomicBool>;
/// 大厅操作结果槽（`create_lobby`/`join_lobby` 回调写入）。
type LobbyOpSlot = std::sync::Arc<std::sync::Mutex<Option<io::Result<steamworks::LobbyId>>>>;

/// 大厅异步操作的内部状态（持有 steamworks 回调完成槽，跨帧存活）。
struct PendingLobbyOp {
    op: LobbyOp,
    done: LobbyOpDone,
    slot: LobbyOpSlot,
    ticks: u32,
    beats: u32,
    /// FindJoin 阶段 A（搜列表）的完成槽。
    list_done: std::sync::Arc<std::sync::atomic::AtomicBool>,
    list_res: std::sync::Arc<std::sync::Mutex<Option<Vec<steamworks::LobbyId>>>>,
    /// FindJoin 阶段 B（join）是否已发起（避免每帧重复注册 join 回调）。
    phase_b_started: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// JoinById：目标大厅 id（单次尝试超时后据此重试）。
    join_id: Option<u64>,
    /// JoinById：已发起的尝试次数（0 = 首次）与最大尝试次数。
    attempt: u32,
    max_attempts: u32,
}

/// 发起一次 `join_lobby(lobby_id)` 异步操作，返回完成槽（`done`, `slot`）。
/// 每次尝试都用**新的**槽：旧尝试的迟到回调只会写进被丢弃的旧槽，不会污染重试。
fn spawn_join_by_id(mm: &steamworks::Matchmaking, lobby_id: u64) -> (LobbyOpDone, LobbyOpSlot) {
    use steamworks::LobbyId;
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let slot = std::sync::Arc::new(std::sync::Mutex::new(None::<io::Result<LobbyId>>));
    let done2 = done.clone();
    let slot2 = slot.clone();
    mm.join_lobby(LobbyId::from_raw(lobby_id), move |r| {
        *slot2.lock().unwrap() = Some(r.map_err(|_| io::Error::other("join lobby by id failed")));
        done2.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    (done, slot)
}

/// 房间列表异步拉取的内部状态。
struct PendingListOp {
    done: std::sync::Arc<std::sync::atomic::AtomicBool>,
    cands: std::sync::Arc<std::sync::Mutex<Option<Vec<steamworks::LobbyId>>>>,
    ticks: u32,
    beats: u32,
}

/// 房间列表里一间公开大厅的展示信息（加入前即可读取；房主昵称由调用方用 Friends 补）。
#[derive(Clone, Debug)]
pub struct LobbyInfo {
    pub id: u64,
    /// 房主 SteamID（房间列表显示“谁建的房”）。
    pub owner: u64,
    /// 当前已加入人数。
    pub members: usize,
    /// 人数上限（建房时固定）。
    pub limit: usize,
    /// 房间名（元数据 `room_name`；缺省用“未命名房间”）。
    pub name: String,
    /// 房间备注（元数据 `room_note`，可空）。
    pub note: String,
    /// **房间设置串**（元数据 `room_cfg`，`MatchConfig::to_meta_string()` 的格式）。
    /// 由客户端解析并显示「自定义 N 项」——net-steam 不依赖 game-core，故只透传原始串。
    pub settings: Option<String>,
    /// 游戏模式（元数据 `room_mode`；缺省 1=轮次）。
    pub mode: u8,
    /// 联机兼容版本（元数据 `room_version`；旧房/缺省为 `None`）。
    pub version: Option<u32>,
    /// 大厅 `matchkey` 元数据（用于确认“这个大厅是我们游戏的”，H4 探活用）。
    pub matchkey: Option<String>,
}

impl SteamSession {
    /// 初始化 Steam 会话（每进程一个）。`virtual_port` 为 P2P 虚拟端口（host/peer 需一致）。
    pub fn init(app_id: u32, virtual_port: i32) -> io::Result<SteamSession> {
        let mut transport = SteamTransport::init(app_id, virtual_port)?;
        // S3：注册 Steam 服务器连接状态回调（供“自己掉线”判定）。
        transport.register_server_callbacks();
        // E2：队列的**权威位置在 transport**（见 `SteamTransport` 字段注释）——
        // 回调持有该 `Arc`；`adopt()` 复用同一个 transport 时队列/回调自然延续。
        let join_requests = transport.join_requests();
        // 好友从好友列表点「加入游戏」（game 已在跑）→ Steam 给大厅 id。
        {
            let q = join_requests.clone();
            transport.register_callback(move |cb: steamworks::GameLobbyJoinRequested| {
                let req = JoinRequest { lobby: cb.lobby_steam_id.raw(), from: cb.friend_steam_id.raw() };
                eprintln!("[steam-invite] GameLobbyJoinRequested: lobby={} from={}", req.lobby, req.from);
                q.lock().unwrap().push_back(req);
            });
        }
        // 好友接受了我们发出的 invite（`invite_user_to_game` 的 connect 串）→ 解析出大厅 id。
        {
            let q = join_requests.clone();
            transport.register_callback(move |cb: steamworks::GameRichPresenceJoinRequested| {
                let Some(lobby) = parse_connect_string(&cb.connect) else {
                    eprintln!("[steam-invite] ignoring foreign connect string: {:?}", cb.connect);
                    return;
                };
                let req = JoinRequest { lobby, from: cb.friend_steam_id.raw() };
                eprintln!("[steam-invite] GameRichPresenceJoinRequested: lobby={lobby} from={}", req.from);
                q.lock().unwrap().push_back(req);
            });
        }
        // 诊断（R0）：大厅聊天回调——记录「收到后端大厅消息」这一事件（含发送者），
        // 用来验证 V1（房主离开后其余成员能否继续收大厅聊天）。
        // 注：`chat_id` 只在回调作用域内有效，故 R0 不读消息内容（内容读取留待 B/R4 再设计）。
        transport.register_callback(move |cb: steamworks::LobbyChatMsg| {
            eprintln!(
                "[netdiag] LobbyChatMsg recv: lobby={} from={} type={:?} chat_id={}",
                cb.lobby.raw(), cb.user.raw(), cb.chat_entry_type, cb.chat_id
            );
        });
        // H4：`LobbyDataUpdate` —— `RequestLobbyData` 的应答（`success=false` ⇒ 大厅不存在）。
        // 注：对“大厅自身数据”的更新，`m_ulSteamIDMember` == 该大厅 id（**不是 0**）；
        // 这里全部记录，由上层按 lobby id 匹配。
        let lobby_data_updates: Arc<Mutex<VecDeque<(u64, bool)>>> = transport.lobby_data_updates();
        {
            let q = lobby_data_updates.clone();
            transport.register_callback(move |cb: steamworks::LobbyDataUpdate| {
                eprintln!(
                    "[netdiag] LobbyDataUpdate: lobby={} member={} success={}",
                    cb.lobby.raw(), cb.member.raw(), cb.success
                );
                q.lock().unwrap().push_back((cb.lobby.raw(), cb.success));
            });
        }
        Ok(SteamSession {
            transport,
            lobby: None,
            table: None,
            join_requests,
            lobby_data_updates,
            pending_lobby: None,
            pending_list: None,
        })
    }

    /// E2：用**已存在**的 transport 重新构造会话壳（复用同一个 `steamworks::Client`）。
    /// 用途：对局结束回主菜单时把 transport 从 lockstep **收回**，而不是丢弃——丢弃会等它成为最后一个
    /// `Client` 引用 → `SteamAPI_Shutdown`；回菜单再 `SteamAPI_Init`。这种“关/重开”会引发 SDK 内部
    /// 断言（真机：`interfacemap.cpp … PostConnectionStateMsg … failed to read result code`）且丢失回调/头像/
    /// 排行榜句柄状态。
    ///
    /// 注意：**不要**在这里注册任何回调 —— `SteamTransport::init`（会话请求/失败）与 `SteamSession::init`
    /// （邀请/LobbyChatMsg/LobbyDataUpdate）已注册过，句柄存在 transport 里；重复注册会重复分发。
    /// 队列（`join_requests`/`lobby_data_updates`）从 transport 取（共享 `Arc`），保证旧回调写入的
    /// 仍是新会话读取的同一队列。
    pub fn adopt(mut transport: SteamTransport) -> SteamSession {
        let join_requests = transport.join_requests();
        let lobby_data_updates = transport.lobby_data_updates();
        // SDK 内尚未读取的旧包由 transport 的房号过滤。
        transport.set_lobby_scope(None);
        transport.reset_inflight();
        SteamSession {
            transport,
            lobby: None,
            table: None,
            join_requests,
            lobby_data_updates,
            pending_lobby: None,
            pending_list: None,
        }
    }

    /// H4：取走 `LobbyDataUpdate` 回调记录（`(lobby_id, success)`）。
    pub fn take_lobby_data_updates(&self) -> Vec<(u64, bool)> {
        self.lobby_data_updates.lock().unwrap().drain(..).collect()
    }

    /// 取走一个待处理的「加入游戏」请求（无则 `None`）。回调只在 `run_callbacks()` 时泵出，取之前应先 pump。
    pub fn take_join_request(&self) -> Option<JoinRequest> {
        self.join_requests.lock().unwrap().pop_front()
    }

    /// 驱动回调（大厅列表/加入/连接事件需要每帧 pump）。
    pub fn run_callbacks(&self) {
        self.transport.run_callbacks();
    }

    /// host：创建公开大厅（max_members 含 host），写入 matchkey，返回 LobbyId。
    /// host：创建公开大厅（异步，S12）。注册 steamworks 回调后立即返回；
    /// 完成由 `tick_lobby` 每帧推进（必须在 `run_callbacks` 之后调用）。
    /// `beats` 为建厅超时拍数上限（沿用 `STEAM_LOBBY_CREATE_BEATS`）。
    pub fn start_host_create(&mut self, max_members: u32, beats: u32) -> io::Result<()> {
        use steamworks::{LobbyId, LobbyType};
        let mm = self.transport.matchmaking();
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let slot = std::sync::Arc::new(std::sync::Mutex::new(None::<io::Result<LobbyId>>));
        {
            let done = done.clone();
            let slot = slot.clone();
            mm.create_lobby(LobbyType::Public, max_members, move |res| {
                if let Err(e) = &res {
                    eprintln!("[steam-host] CreateLobby rejected by Steam: {e:?}");
                } else {
                    eprintln!("[steam-host] CreateLobby OK");
                }
                *slot.lock().unwrap() = Some(res.map_err(|e| io::Error::other(create_lobby_error_hint(e))));
                done.store(true, std::sync::atomic::Ordering::SeqCst);
            });
        }
        self.pending_lobby = Some(PendingLobbyOp {
            op: LobbyOp::Create,
            done,
            slot,
            ticks: 0,
            beats,
            list_done: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            list_res: std::sync::Arc::new(std::sync::Mutex::new(None)),
            phase_b_started: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            join_id: None,
            attempt: 0,
            max_attempts: 0,
        });
        Ok(())
    }

    /// 设置/修改房间名与备注（大厅元数据）。`None` = 不改该项。开房后可随时调用（编辑房间信息）。
    pub fn host_set_room_info(&self, name: Option<&str>, note: Option<&str>) -> io::Result<()> {
        let Some(l) = self.lobby else {
            return Err(io::Error::other("host_set_room_info: 尚未建厅"));
        };
        let mm = self.transport.matchmaking();
        if let Some(n) = name {
            let n = n.trim();
            let n = if n.is_empty() { "未命名房间" } else { n };
            mm.set_lobby_data(l, ROOM_NAME_KEY, n);
        }
        if let Some(n) = note {
            mm.set_lobby_data(l, ROOM_NOTE_KEY, n.trim());
        }
        Ok(())
    }

    /// 设置房间总轮数（写进大厅元数据，供加入者读取对齐）。
    pub fn host_set_rounds(&self, rounds: u32) -> io::Result<()> {
        let Some(l) = self.lobby else {
            return Err(io::Error::other("host_set_rounds: 尚未建厅"));
        };
        self.transport
            .matchmaking()
            .set_lobby_data(l, ROOM_ROUNDS_KEY, &rounds.to_string());
        Ok(())
    }

    /// 读取房间总轮数（加入者用；host 未设置时回退 None，由调用方给默认值）。
    pub fn lobby_rounds(&self) -> Option<u32> {
        let l = self.lobby?;
        self.transport
            .matchmaking()
            .lobby_data(l, ROOM_ROUNDS_KEY)
            .and_then(|s| s.parse().ok())
    }

    /// 设置局与局之间的准备时间（秒，写进大厅元数据，供加入者读取对齐）。
    pub fn host_set_learn(&self, secs: u32) -> io::Result<()> {
        let Some(l) = self.lobby else {
            return Err(io::Error::other("host_set_learn: 尚未建厅"));
        };
        self.transport
            .matchmaking()
            .set_lobby_data(l, ROOM_LEARN_KEY, &secs.to_string());
        Ok(())
    }

    /// 读取局与局之间的准备时间（秒；host 未设置时回退 None，由调用方给默认值）。
    pub fn lobby_learn(&self) -> Option<u32> {
        let l = self.lobby?;
        self.transport
            .matchmaking()
            .lobby_data(l, ROOM_LEARN_KEY)
            .and_then(|s| s.parse().ok())
    }

    /// 设置开局初始金币（写进大厅元数据，供加入者读取对齐）。
    pub fn host_set_starting_gold(&self, gold: i32) -> io::Result<()> {
        let Some(l) = self.lobby else {
            return Err(io::Error::other("host_set_starting_gold: 尚未建厅"));
        };
        self.transport
            .matchmaking()
            .set_lobby_data(l, ROOM_STARTING_GOLD_KEY, &gold.to_string());
        Ok(())
    }

    /// 读取开局初始金币（加入者用；host 未设置时回退 None，由调用方给默认值）。
    pub fn lobby_starting_gold(&self) -> Option<i32> {
        let l = self.lobby?;
        self.transport
            .matchmaking()
            .lobby_data(l, ROOM_STARTING_GOLD_KEY)
            .and_then(|s| s.parse().ok())
    }

    /// 设置每轮固定金币（参与奖，写进大厅元数据，供加入者读取对齐）。
    pub fn host_set_gold_per_round(&self, gold: i32) -> io::Result<()> {
        let Some(l) = self.lobby else {
            return Err(io::Error::other("host_set_gold_per_round: 尚未建厅"));
        };
        self.transport
            .matchmaking()
            .set_lobby_data(l, ROOM_GOLD_PER_ROUND_KEY, &gold.to_string());
        Ok(())
    }

    /// 读取每轮固定金币（参与奖；host 未设置时回退 None，由调用方给默认值）。
    /// 设置游戏模式（写进大厅元数据，供加入者与房间列表读取；B3/D13 #1）。
    pub fn host_set_mode(&self, mode: u8) -> io::Result<()> {
        let Some(l) = self.lobby else {
            return Err(io::Error::other("host_set_mode: 尚未建厅"));
        };
        self.transport
            .matchmaking()
            .set_lobby_data(l, ROOM_MODE_KEY, &mode.to_string());
        Ok(())
    }

    /// 读取房间模式（加入者对齐 host 设置用）。
    pub fn lobby_mode(&self) -> Option<u8> {
        let l = self.lobby?;
        self.transport
            .matchmaking()
            .lobby_data(l, ROOM_MODE_KEY)
            .and_then(|s| s.parse().ok())
    }

    /// 写入联机兼容版本（建房时调用，供加入者/列表过滤不同版本的游戏）。
    pub fn host_set_version(&self, version: u32) -> io::Result<()> {
        let Some(l) = self.lobby else {
            return Err(io::Error::other("host_set_version: 尚未建厅"));
        };
        self.transport
            .matchmaking()
            .set_lobby_data(l, ROOM_VERSION_KEY, &version.to_string());
        Ok(())
    }

    /// 读取本房联机兼容版本（加入者校验用；旧房/未设置为 None，视为不兼容）。
    pub fn lobby_version(&self) -> Option<u32> {
        let l = self.lobby?;
        self.transport
            .matchmaking()
            .lobby_data(l, ROOM_VERSION_KEY)
            .and_then(|s| s.parse().ok())
    }

    pub fn lobby_gold_per_round(&self) -> Option<i32> {
        let l = self.lobby?;
        self.transport
            .matchmaking()
            .lobby_data(l, ROOM_GOLD_PER_ROUND_KEY)
            .and_then(|s| s.parse().ok())
    }

    /// 设置基础生命恢复（HP/s；098c 主机常量 `-C9`）。
    pub fn host_set_regen(&self, per_sec: f64) -> io::Result<()> {
        let Some(l) = self.lobby else {
            return Err(io::Error::other("host_set_regen: 尚未建厅"));
        };
        self.transport
            .matchmaking()
            .set_lobby_data(l, ROOM_REGEN_KEY, &per_sec.to_string());
        Ok(())
    }

    /// 读取基础生命恢复（加入者对齐 host 设置用）。
    pub fn lobby_regen(&self) -> Option<f64> {
        let l = self.lobby?;
        self.transport
            .matchmaking()
            .lobby_data(l, ROOM_REGEN_KEY)
            .and_then(|s| s.parse().ok())
    }

    /// 写入**全部房间设置**（紧凑串；`MatchConfig::to_meta_string()`）。
    /// 用单键承载，避免为每个设置项各开一个元数据槽；任何改动都会整体替换该键。
    pub fn host_set_cfg(&self, cfg: &str) -> io::Result<()> {
        let Some(l) = self.lobby else {
            return Err(io::Error::other("host_set_cfg: 尚未建厅"));
        };
        self.transport
            .matchmaking()
            .set_lobby_data(l, ROOM_SETTINGS_KEY, cfg);
        Ok(())
    }

    /// 读取房间设置串（加入者对齐 host 用；未设置返回 None）。
    pub fn lobby_cfg(&self) -> Option<String> {
        let l = self.lobby?;
        self.transport.matchmaking().lobby_data(l, ROOM_SETTINGS_KEY)
    }

    /// 列出 Steam 好友（供「邀请好友」界面）。见 [`list_friends`]。
    pub fn list_friends(&self) -> Vec<FriendInfo> {
        list_friends(&self.transport, self.lobby.map(|l| l.raw()))
    }

    /// 邀请一位好友进当前房间。见 [`invite_friend`]。
    pub fn invite_friend(&self, friend_id: u64) -> io::Result<()> {
        let Some(l) = self.lobby else {
            return Err(io::Error::other("invite_friend: 尚未加入/创建房间"));
        };
        invite_friend(&self.transport, l.raw(), friend_id);
        Ok(())
    }

    /// 打开 Steam 覆盖层的邀请窗口。见 [`open_invite_dialog`]。
    pub fn open_invite_dialog(&self) -> io::Result<()> {
        let Some(l) = self.lobby else {
            return Err(io::Error::other("open_invite_dialog: 尚未加入/创建房间"));
        };
        open_invite_dialog(&self.transport, l.raw());
        Ok(())
    }

    /// 写 Rich Presence。见 [`set_presence`]。
    pub fn set_presence(&self, status: &str, connect: Option<&str>) {
        set_presence(&self.transport, status, connect);
    }

    /// 清空 Rich Presence。见 [`clear_presence`]。
    pub fn clear_presence(&self) {
        clear_presence(&self.transport);
    }

    /// client：用 host 打印的 LobbyId 直接加入（异步，S12）。完成由 `tick_lobby` 推进。
    /// `beats` 为**单次尝试**的超时拍数；若某次尝试超时（非明确错误）则自动重试，
    /// 最多尝试 `max_attempts` 次（如 `start_join_by_id(id, 300, 3)` = 5s × 最多 3 次）。
    pub fn start_join_by_id(&mut self, lobby_id: u64, beats: u32, max_attempts: u32) -> io::Result<()> {
        let mm = self.transport.matchmaking();
        eprintln!("[steam-sess] joining lobby by id {lobby_id} ...");
        let (done, slot) = spawn_join_by_id(&mm, lobby_id);
        self.pending_lobby = Some(PendingLobbyOp {
            op: LobbyOp::JoinById,
            done,
            slot,
            ticks: 0,
            beats,
            list_done: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            list_res: std::sync::Arc::new(std::sync::Mutex::new(None)),
            phase_b_started: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            join_id: Some(lobby_id),
            attempt: 0,
            max_attempts: max_attempts.max(1),
        });
        Ok(())
    }

    /// client：按 `matchkey` 和协议版本过滤公开大厅并加入。两阶段：先搜列表再 join，
    /// 阶段切换由 `tick_lobby` 内部完成。`beats` 为两阶段**合计**的超时拍数上限
    /// （搜列表 + 加入共享同一预算，并非每阶段各 `beats` 拍；如 `start_find_and_join(480)` = 两阶段共 8s@60fps）。
    /// 注意：steamworks 的 `add_request_lobby_list_string_filter` 需要 `LobbyKey`（pub(crate) 字段）无法从本 crate 构造，
    /// 故改为 request_lobby_list 后用 `lobby_data(matchkey)` 过滤（公开 API）。
    pub fn start_find_and_join(&mut self, beats: u32) -> io::Result<()> {
        use steamworks::LobbyId;
        let mm = self.transport.matchmaking();
        // 搜大厅列表（阶段 A）。
        eprintln!("[steam-sess] requesting lobby list (matchkey)...");
        let list_done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let list_res = std::sync::Arc::new(std::sync::Mutex::new(None::<Vec<LobbyId>>));
        {
            let list_done = list_done.clone();
            let list_res = list_res.clone();
            mm.request_lobby_list(move |res| {
                if let Ok(l) = res {
                    *list_res.lock().unwrap() = Some(l);
                }
                list_done.store(true, std::sync::atomic::Ordering::SeqCst);
            });
        }
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let slot = std::sync::Arc::new(std::sync::Mutex::new(None::<io::Result<LobbyId>>));
        self.pending_lobby = Some(PendingLobbyOp {
            op: LobbyOp::FindJoin,
            done,
            slot,
            ticks: 0,
            beats,
            list_done,
            list_res,
            phase_b_started: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            join_id: None,
            attempt: 0,
            max_attempts: 0,
        });
        Ok(())
    }

    /// 列出当前可加入的公开大厅（供「房间列表」界面浏览选房，异步 S12）。
    /// 注册 `request_lobby_list` 回调后立即返回；结果由 `tick_lobby_list` 每帧推进后可读。
    /// 返回空列表表示暂无可加入房间（host 未建厅或都已满）。
    pub fn start_list_lobbies(&mut self, beats: u32) -> io::Result<()> {
        use steamworks::LobbyId;
        let mm = self.transport.matchmaking();
        let done = Arc::new(AtomicBool::new(false));
        let cands = Arc::new(std::sync::Mutex::new(None::<Vec<LobbyId>>));
        {
            let done = done.clone();
            let cands = cands.clone();
            mm.request_lobby_list(move |res| {
                if let Ok(l) = res {
                    *cands.lock().unwrap() = Some(l);
                }
                done.store(true, Ordering::SeqCst);
            });
        }
        self.pending_list = Some(PendingListOp { done, cands, ticks: 0, beats });
        Ok(())
    }

    /// 推进房间列表拉取（须在 `run_callbacks` 之后每帧调用）。见 [`LobbyListProgress`]。
    pub fn tick_lobby_list(&mut self) -> LobbyListProgress {
        let Some(mut p) = self.pending_list.take() else {
            return LobbyListProgress::Idle;
        };
        p.ticks += 1;
        if p.ticks > p.beats {
            return LobbyListProgress::Done(Err(io::Error::other("lobby list request timed out")));
        }
        if !p.done.load(Ordering::SeqCst) {
            self.pending_list = Some(p);
            return LobbyListProgress::Pending;
        }
        let ids = p.cands.lock().unwrap().take().unwrap_or_default();
        let mm = self.transport.matchmaking();
        let mut out = Vec::with_capacity(ids.len());
        for l in ids {
            let members = mm.lobby_member_count(l);
            let limit = mm.lobby_member_limit(l).unwrap_or(2);
            let owner = mm.lobby_owner(l).raw();
            let name = mm.lobby_data(l, ROOM_NAME_KEY).unwrap_or_else(|| "未命名房间".to_string());
            let note = mm.lobby_data(l, ROOM_NOTE_KEY).unwrap_or_default();
            let mode = mm.lobby_data(l, ROOM_MODE_KEY).and_then(|s| s.parse().ok()).unwrap_or(1);
            let version = mm.lobby_data(l, ROOM_VERSION_KEY).and_then(|s| s.parse().ok());
            let settings = mm.lobby_data(l, ROOM_SETTINGS_KEY);
            let matchkey = mm.lobby_data(l, MATCH_KEY);
            out.push(LobbyInfo {
                id: l.raw(),
                owner,
                members,
                limit,
                name,
                note,
                mode,
                version,
                settings,
                matchkey,
            });
        }
        LobbyListProgress::Done(Ok(out))
    }

    /// 推进进行中的大厅操作（须在 `run_callbacks` 之后每帧调用）。
    /// 完成时会写入 `self.lobby` / `self.table`（host 还会写 matchkey 元数据），
    /// 调用方据此进入下一阶段（建 lockstep / 设身份 / 设 `steam_in_lobby`）。
    pub fn tick_lobby(&mut self) -> LobbyProgress {
        let Some(mut p) = self.pending_lobby.take() else {
            return LobbyProgress::Idle;
        };
        p.ticks += 1;
        if p.ticks > p.beats {
            // JoinById 单次尝试超时（≠ Steam 明确拒绝）：自动重试（新的完成槽），
            // 避免一次 4s 慢回调就把「连回上一局」判为失败并把该局标 ended。
            if let (LobbyOp::JoinById, Some(lobby_id)) = (p.op, p.join_id) {
                if p.attempt + 1 < p.max_attempts {
                    p.attempt += 1;
                    eprintln!(
                        "[steam-sess] join by id timed out after {} beats, retry {}/{} ...",
                        p.beats,
                        p.attempt + 1,
                        p.max_attempts
                    );
                    let mm = self.transport.matchmaking();
                    let (done, slot) = spawn_join_by_id(&mm, lobby_id);
                    p.done = done;
                    p.slot = slot;
                    p.ticks = 0;
                    self.pending_lobby = Some(p);
                    return LobbyProgress::Pending;
                }
            }
            return LobbyProgress::Done(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "lobby operation timed out",
            )));
        }
        // FindJoin 阶段 A：等列表回来后再发起 join（阶段 B）。
        if let LobbyOp::FindJoin = p.op {
            if !p.list_done.load(Ordering::SeqCst) {
                self.pending_lobby = Some(p);
                return LobbyProgress::Pending;
            }
            if !p.phase_b_started.load(Ordering::SeqCst) {
                let done = p.done.clone();
                let slot = p.slot.clone();
                let list = p.list_res.lock().unwrap().clone().unwrap_or_default();
                let mm = self.transport.matchmaking();
                let cand = list
                    .iter()
                    .find(|l| {
                        mm.lobby_data(**l, MATCH_KEY).as_deref() == Some(MATCH_VALUE)
                            && mm.lobby_data(**l, ROOM_VERSION_KEY).and_then(|version| version.parse::<u32>().ok())
                                == Some(game_core::PROTOCOL_VERSION)
                    })
                    .copied();
                match cand {
                    Some(lobby) => {
                        eprintln!("[steam-sess] found host lobby {:?}, joining...", lobby.raw());
                        mm.join_lobby(lobby, move |r| {
                            *slot.lock().unwrap() =
                                Some(r.map_err(|_| io::Error::other("join lobby failed")));
                            done.store(true, Ordering::SeqCst);
                        });
                        p.phase_b_started.store(true, Ordering::SeqCst);
                    }
                    None => {
                        return LobbyProgress::Done(Err(io::Error::other(
                            "未找到协议版本兼容的大厅",
                        )));
                    }
                }
            }
        }
        if !p.done.load(Ordering::SeqCst) {
            self.pending_lobby = Some(p);
            return LobbyProgress::Pending;
        }
        // 完成：取出结果并落地到会话状态。
        let res = p.slot.lock().unwrap().take();
        let op = p.op;
        match res {
            Some(Ok(lobby)) => {
                let is_host = matches!(op, LobbyOp::Create);
                self.finalize_lobby(lobby, is_host);
                LobbyProgress::Done(Ok(lobby))
            }
            Some(Err(e)) => LobbyProgress::Done(Err(e)),
            None => LobbyProgress::Done(Err(io::Error::other("lobby op: 无结果"))),
        }
    }

    /// 大厅操作完成后的落地：写入 `self.lobby` / `self.table`。
    /// `is_host` = true 时额外写 matchkey 元数据（公开大厅过滤键）。host 的槽 0 = 自己；
    /// client 的槽 0 = 大厅 owner。
    fn finalize_lobby(&mut self, lobby: steamworks::LobbyId, is_host: bool) {
        self.lobby = Some(lobby);
        let mm = self.transport.matchmaking();
        if is_host {
            mm.set_lobby_data(lobby, MATCH_KEY, MATCH_VALUE);
        }
        let host_id = if is_host {
            self.transport.steam_id()
        } else {
            mm.lobby_owner(lobby).raw()
        };
        let members: Vec<SteamID> = mm
            .lobby_members(lobby)
            .iter()
            .map(|s| SteamID(s.raw()))
            .collect();
        self.table = Some(LobbyPlayerTable::new(SteamID(host_id), members));
    }

    /// Bind game messages to the joined Lobby. Transport ownership changes
    /// during migration retain the same scope; creating a new Lobby replaces it.
    pub fn prepare_transport(&mut self) -> io::Result<()> {
        let lobby = self.lobby.ok_or_else(|| io::Error::other("no Steam Lobby for game transport"))?;
        self.transport.set_lobby_scope(Some(lobby.raw()));
        Ok(())
    }

    /// 本局 host 的 SteamID（从玩家表或大厅 owner）。
    pub fn host_steam_id(&self) -> Option<u64> {
        if let Some(t) = &self.table {
            // 槽 0 是 host。
            return t.identities_in_order().first().map(|(_, id)| id.0);
        }
        if let Some(l) = self.lobby {
            return Some(self.transport.matchmaking().lobby_owner(l).raw());
        }
        None
    }

    /// 当前会话对应的玩家槽位（host=0，其余按成员排序）。
    pub fn my_slot(&self) -> u8 {
        let id = self.transport.steam_id();
        self.table
            .as_ref()
            .and_then(|t| t.slot_of(SteamID(id)))
            .unwrap_or(0)
    }

    /// 全部身份（按槽位序），供 `HostLockstep::set_client_identities` 用（含 host 的槽 0）。
    pub fn identities(&self) -> Vec<(u8, u64)> {
        self.table
            .as_ref()
            .map(|t| t.identities_in_order().into_iter().map(|(k, SteamID(v))| (k, v)).collect())
            .unwrap_or_default()
    }

    /// 消费本会话，归还底层 `SteamTransport`（供 `HostLockstep`/`ClientLockstep` 持有）。
    pub fn into_transport(self) -> SteamTransport {
        self.transport
    }}

#[cfg(test)]
mod tests {
    use super::circular_crop_rgba;

    #[test]
    fn cumulative_stat_requires_known_total_before_writing() {
        for (previous, failure) in [(Err(()), "read"), (Ok(i32::MAX), "overflow")] {
            assert_eq!(super::add_stat(previous, 1, |_| panic!("unexpected write")), Err(failure));
        }
        for previous in [0, 100] {
            let mut written = None;
            assert_eq!(super::add_stat(Ok(previous), 2, |total| { written = Some(total); Ok(()) }), Ok(()));
            assert_eq!(written, Some(previous + 2));
        }
    }

    /// 造一张全不透明的正方形 RGBA 图。
    fn opaque(side: u32) -> Vec<u8> {
        vec![255u8; (side * side * 4) as usize]
    }

    #[test]
    fn circular_crop_keeps_center_and_clears_corners() {
        let side = 8u32;
        let rgba = &mut opaque(side);
        circular_crop_rgba(rgba, side);
        let alpha = |x: u32, y: u32| rgba[((y * side + x) * 4 + 3) as usize];
        // 圆心附近必须完整保留
        assert_eq!(alpha(4, 4), 255, "圆心应完全不透明");
        assert_eq!(alpha(3, 4), 255, "圆心邻像素应保留");
        // 四角落在内切圆外 → alpha 归零
        for (x, y) in [(0u32, 0u32), (7, 0), (0, 7), (7, 7)] {
            assert_eq!(alpha(x, y), 0, "四角({x},{y})应在内切圆外");
        }
    }

    #[test]
    fn circular_crop_is_symmetric() {
        let side = 16u32;
        let rgba = &mut opaque(side);
        circular_crop_rgba(rgba, side);
        let alpha = |x: u32, y: u32| rgba[((y * side + x) * 4 + 3) as usize];
        for y in 0..side {
            for x in 0..side {
                assert_eq!(alpha(x, y), alpha(side - 1 - x, y), "左右应对称");
                assert_eq!(alpha(x, y), alpha(x, side - 1 - y), "上下应对称");
            }
        }
    }

    #[test]
    fn circular_crop_handles_zero_side_without_panic() {
        let mut rgba = vec![255u8; 16];
        circular_crop_rgba(&mut rgba, 0);
        assert_eq!(rgba, vec![255u8; 16], "side=0 应原样返回");
    }

    #[test]
    fn played_with_targets_filters_self_and_invalid_and_dedups() {
        // 本机(7)、无效(0) 去掉；重复的 9 只留一次；其余保持原顺序。
        let targets = super::played_with_targets(7, &[7, 0, 9, 9, 3, 7, 0]);
        assert_eq!(targets, vec![9, 3]);
    }

    #[test]
    fn played_with_targets_empty_when_only_self() {
        assert!(super::played_with_targets(42, &[42, 0, 42]).is_empty());
    }
}
