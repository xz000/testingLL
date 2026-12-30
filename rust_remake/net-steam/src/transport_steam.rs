//! 真实 Steam 传输（`steam` feature 下编译；非 vendored，连系统 Steam）。
//!
//! 用 `steamworks` 的 **ISteamNetworkingMessages**（面向 SteamID 的消息接口，UDP 风格）实现 `net::Transport`，
//! 使现有 lockstep / 多局 / 重连代码**零改动**地在 Steam 上运行：
//!   - `SteamTransport::init(app_id)`：`Client::init_app`（连当前登录账号）+ 注册自动接受入站会话。
//!   - `Transport::send_to/recv_from`：`Peer::Steam{id}` ↔ `NetworkingIdentity`；
//!     直接向指定 SteamID 发消息（`SendMessageToUser`），底层会话隐式建立、断后 `AutoRestartBrokenSession`
//!     自动重启，**无需自己管理 listen/accept/connect 连接状态**（官方文档：只在乎两台 peer 互通、
//!     不在乎 client/server 角色时，用 messages 比 sockets 合适）。
//!   - 大厅（`client.matchmaking()`）：`create_lobby` / `join_lobby` / `lobby_members` 做“身份→玩家槽位”（配 `lobby::LobbyPlayerTable`）。
//!
//! 为什么不用 ISteamNetworkingSockets（连接导向）：
//!   真机日志显示 sockets 连接 ESTABLISHED 后又 DISCONNECTED、反复断连重连——因为 sockets 需要你自己
//!   维护 listen/accept/connect + 连接状态，极易在握手/回调解耦处出错或随网络波动断掉。messages 接口
//!   隐式管理会话、`k_nSteamNetworkingSend_AutoRestartBrokenSession` 断后自动重启，天然消除此类卡点。
//! 可靠语义：send 成功只代表 SDK 接受或本地入队，应用层仍须用应答与超时确认送达；会话尚未建立时
//!   send 会返回错误，待发消息会入有界的补发队列。队列满时淘汰最旧消息。

use net::transport::{Peer, Transport};
use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::session::JoinRequest;
use crate::lobby_chat::{self, LobbyText, LobbyTextFilter, LobbyTextInbox};
#[path = "steam_diagnostics.rs"]
pub mod diagnostics;

fn record_session_event(queue: &Arc<Mutex<VecDeque<String>>>, event: String) {
    let mut queue = queue.lock().unwrap();
    if queue.len() >= 256 { queue.pop_front(); }
    queue.push_back(event);
}

/// Steam 消息传输：持有已初始化 Client。
pub struct SteamTransport {
    client: steamworks::Client,
    lobby_scope: Option<u64>,
    pub(crate) member_history: Arc<Mutex<crate::lobby_member::MemberHistory>>,
    diagnostic_events: diagnostics::Events,
    /// Bounded diagnostic callback history; does not consume network messages.
    session_events: Arc<Mutex<VecDeque<String>>>,
    /// 本端与 **Steam 服务器**的连接是否在线（`SteamServersConnected/Disconnected` 回调维护）。
    /// 用于“自己掉线”判定（区别于“对方掉线”）：离线时不据空的成员表/停帧误判。
    servers_online: Arc<AtomicBool>,
    /// `SteamServersConnected` 置位：请求上层“重连后刷新大厅状态”（`RequestLobbyData`），
    /// 补上离线期间错过的成员/owner 推送（否则本端 lobby 状态会陈旧）。
    lobby_refresh_requested: Arc<AtomicBool>,
    /// 已注册的 Steam 回调句柄（`CallbackHandle` 被 drop 即注销，故必须持有）。
    callback_handles: Vec<steamworks::CallbackHandle>,
    /// 可靠发送补发队列：`send_to` 因「会话尚未建立 / 暂不可发」而失败时，尝试入队，
    /// 待会话可用后在 `flush_pending` 里按序重发；发送成功不证明对方已收到。
    /// 键=peer SteamID；值=按发送顺序的待发消息。
    pending_sends: HashMap<u64, VecDeque<Vec<u8>>>,
    /// 本地待发队列淘汰次数，与 SDK 的发送失败分别记录。
    pending_drops: u64,
    dropped_learning_cfg_rounds: HashMap<u64, u32>,
    /// 诊断：本运输已打的 send 失败日志数（节流，避免刷屏）。
    send_fail_logs: u32,
    /// 诊断：直接 `send_reliable` 成功发出的消息条数（未经过补发队列）。
    direct_sends: u64,
    /// 诊断：因「队列非空 / 会话暂不可发」而被塞进补发队列的消息条数（不保证当下已真发）。
    queued_sends: u64,
    /// 诊断：累计成功收到的消息条数（host/client 各端收到多少包）。
    recv_msgs: u64,
    /// 诊断：收到的 `TAG_SKILL=8`（PlayerCfg）消息条数。
    recv_tag_skill: u64,
    /// 诊断：收到的 `TAG_ROOM_STATE=16`（RoomState）消息条数。
    recv_tag_room: u64,
    /// 内部接收缓冲：`receive_messages_on_channel` 一次会取回一**批**（最多 32）条已入队消息并**出队**；
    /// 若每次都只取第一条、丢掉其余，同批次的后续消息（如 PlayerCfg 常跟在 RoomState 后到达）会被静默丢弃。
    /// 故用此缓冲承接整批、由 `recv_from` 逐条交付，保证同批次消息不丢。
    recv_queue: VecDeque<(u64, Vec<u8>)>,
    /// E2：好友「加入游戏」请求队列——回调写入、上层取用。
    /// **放在 transport 里**（而不是只在 `SteamSession`）：因为回调闭包持有该 `Arc`，
    /// 而对局期间 `SteamSession` 壳会被消费掉（transport 移进 lockstep）；
    /// 对局结束回菜单时用 `SteamSession::adopt()` 复用同一个 transport —— 队列（与回调）自然延续，
    /// 不会出现“新会话拿到新 Arc、回调仍写旧 Arc → 邀请/H4 探活静默失效”。
    join_requests: Arc<Mutex<VecDeque<JoinRequest>>>,
    /// E2：`LobbyDataUpdate` 记录（H4 探活用），同上原因放 transport。
    lobby_data_updates: Arc<Mutex<VecDeque<(u64, bool)>>>,
    lobby_text_inbox: Arc<Mutex<LobbyTextInbox>>,
    lobby_text_filter: LobbyTextFilter,
    pub(crate) admissions: crate::session::pending::Admissions,
}

/// 一个已订阅工坊物品的状态快照（传输层解码位向，供 UI 用）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkshopItemInfo {
    pub id: u64,
    pub installed: bool,
    pub needs_update: bool,
    pub downloading: bool,
    /// (已下载字节, 总字节)；非下载中时可能为 (0,0)。
    pub downloaded: u64,
    pub total: u64,
}

/// 创意工坊物品更新参数（项多，打包成结构以避免 `too_many_arguments`）。
pub struct WorkshopUpdate {
    pub file_id: u64,
    pub content_path: std::path::PathBuf,
    pub title: String,
    pub description: String,
    pub tags: Vec<String>,
    pub preview: Option<std::path::PathBuf>,
    pub visibility: steamworks::PublishedFileVisibility,
}

impl SteamTransport {
    /// 初始化 Steam（连当前登录账号 + 强制 AppID）+ 注册自动接受入站会话。
    /// 注意：一个进程只应有一个 `Client`，故应全局单例持有。
    pub fn init(app_id: u32, _virtual_port: i32) -> io::Result<SteamTransport> {
        let client = steamworks::Client::init_app(app_id).map_err(|e| {
            io::Error::other(format!(
                "Steam init failed: 请确认 Steam 客户端在运行且已登录、AppID({app_id}) 有效。({e:?})"
            ))
        })?;
        // 自动接受所有入站会话（SendMessageToUser 会隐式建会话；对端需 accept，否则消息进不来）。
        let session_events = Arc::new(Mutex::new(VecDeque::new()));
        let requests = session_events.clone();
        client.networking_messages().session_request_callback(move |req| {
            let remote = req.remote().debug_string();
            record_session_event(&requests, format!("request remote={remote}"));
            let accepted = req.accept();
            record_session_event(&requests, format!("accept remote={remote} result={accepted}"));
        });
        let diagnostic_events = Arc::new(Mutex::new(VecDeque::new()));
        let failure_handle = diagnostics::install_failure(&client, session_events.clone(), diagnostic_events.clone());
        Ok(SteamTransport {
            client,
            session_events,
            callback_handles: vec![failure_handle],
            diagnostic_events,
            servers_online: Arc::new(AtomicBool::new(true)),
            lobby_refresh_requested: Arc::new(AtomicBool::new(false)),
            pending_sends: HashMap::new(),
            pending_drops: 0,
            dropped_learning_cfg_rounds: HashMap::new(),
            send_fail_logs: 0,
            direct_sends: 0,
            queued_sends: 0,
            recv_msgs: 0,
            recv_tag_skill: 0,
            recv_tag_room: 0,
            recv_queue: VecDeque::new(),
            lobby_scope: None,
            admissions: Default::default(),
            member_history: Default::default(),
            join_requests: Arc::new(Mutex::new(VecDeque::new())),
            lobby_data_updates: Arc::new(Mutex::new(VecDeque::new())),
            lobby_text_inbox: Arc::new(Mutex::new(LobbyTextInbox::default())),
            lobby_text_filter: LobbyTextFilter::default(),
        })
    }

    /// 共享给两种加入回调。它们只保留最新一次有效点击。
    pub fn join_requests(&self) -> Arc<Mutex<VecDeque<JoinRequest>>> {
        self.join_requests.clone()
    }

    /// 对局期间会话壳已移交传输，仍须在本次 run_callbacks 后消费请求。
    pub fn take_join_request(&self) -> Option<JoinRequest> {
        self.join_requests.lock().unwrap().pop_front()
    }

    /// E2：`LobbyDataUpdate` 记录队列（同上）。
    pub fn lobby_data_updates(&self) -> Arc<Mutex<VecDeque<(u64, bool)>>> {
        self.lobby_data_updates.clone()
    }

    pub(crate) fn lobby_text_callback(&self) -> impl FnMut(steamworks::LobbyChatMsg) + Send + 'static {
        let inbox = self.lobby_text_inbox.clone();
        move |event| {
            let lobby = event.lobby.raw();
            let mut bytes = [0; 4096];
            let Some((sender, packet)) = lobby_chat::read_callback(event, &mut bytes) else { return };
            let Ok(mut inbox) = inbox.lock() else { return };
            inbox.receive_packet(lobby, sender, packet);
        }
    }

    /// Optional one-shot receive on the existing authenticated lobby callback.
    pub fn arm_lobby_packet(&self, lobby: u64, sender: u64, prefix: &[u8]) -> bool {
        let Ok(mut inbox) = self.lobby_text_inbox.lock() else { return false };
        inbox.arm(lobby, sender, prefix)
    }

    pub fn take_lobby_packet(&self) -> Option<Vec<u8>> {
        self.lobby_text_inbox.lock().ok()?.take_binary()
    }

    pub fn send_lobby_text(&self, text: &str, round: Option<u32>) -> bool {
        let Some(lobby) = self.lobby_scope else { return false };
        let Some(bytes) = lobby_chat::encode(text, round) else { return false };
        crate::session::send_lobby_chat(self, lobby, &bytes)
    }

    pub fn drain_lobby_text(&self) -> Vec<LobbyText> {
        let Ok(mut inbox) = self.lobby_text_inbox.lock() else { return Vec::new() };
        inbox.drain()
    }

    /// Apply the local player's Steam preferences immediately before display.
    /// The result includes the replacement count and dictionary init status.
    pub fn filter_lobby_text(&self, message: &LobbyText) -> Option<(String, usize, bool)> {
        self.lobby_text_filter.filter(message)
    }

    /// E2：复用 transport 回菜单时清掉本 transport 已接收的缓冲和待补发队列。
    /// 为何必要：残留 `Frame` 会被下一局的 `ClientLockstep` 当成 `seq >= expect_seq` 插入 `pending`，
    /// 若下一局打得足够长（`expect_seq` 涨到那个陈旧 seq）就会被当成真帧消费 → 潜在 desync。
    /// 待补发队列同理（避免把上一局的输入/帧发给新一局的 peer）。
    /// 这里只清理本地队列；不排空 Steam SDK 内尚未读取的消息，也不能撤回已提交给 SDK 的消息。
    pub fn reset_inflight(&mut self) {
        self.recv_queue.clear();
        self.pending_sends.clear();
        self.dropped_learning_cfg_rounds.clear();
    }

    /// Consume a local eviction notice for the current peer and shop round.
    pub fn take_dropped_learning_cfg(&mut self, peer: Peer, round: u32) -> bool {
        let Peer::Steam { id, .. } = peer else { return false; };
        self.dropped_learning_cfg_rounds.remove(&id) == Some(round)
    }

    pub(crate) fn set_lobby_scope(&mut self, lobby: Option<u64>) {
        if self.lobby_scope != lobby {
            self.reset_inflight();
            self.lobby_scope = lobby;
            if let Ok(mut h) = self.member_history.lock() {
                h.reset(lobby);
            }
            if let Ok(mut inbox) = self.lobby_text_inbox.lock() {
                inbox.set_lobby(lobby);
            }
        }
    }

    /// 注册 `SteamServersConnected/Disconnected` 回调（维护 `servers_online`）。初始化后调用一次。
    pub fn register_server_callbacks(&mut self) {
        diagnostics::install_backend(self);
        self.install_member_callback();
        // 诊断：把每次 `LobbyEnter` 的**响应码**打出来。
        // 安全层的 `join_lobby` 只回 `Err(())`，吞掉了具体原因；而“房间还有空位却加入被拒”
        // 常见于速率限制（`RatelimitExceeded`）或名额未释放（`Full`），必须靠这个区分。
        self.register_callback(move |cb: steamworks::LobbyEnter| {
            eprintln!(
                "[steam-lobby] LobbyEnter lobby={} response={:?} blocked={}",
                cb.lobby.raw(),
                cb.chat_room_enter_response,
                cb.blocked
            );
        });
    }

    /// 本端与 Steam 服务器是否在线（用于“自己掉线”判定）。未注册回调时恒为 true。
    pub fn servers_online(&self) -> bool {
        self.servers_online.load(Ordering::Relaxed)
    }

    /// 取走“重连后刷新大厅状态”请求（置位由 `SteamServersConnected` 回调完成）。
    pub fn take_lobby_refresh_request(&self) -> bool {
        self.lobby_refresh_requested.swap(false, Ordering::Relaxed)
    }

    /// 向 Steam 服务器**重新请求大厅状态**（`RequestLobbyData`，安全层未封装 → 走 raw sys）。
    /// 用于重连后刷新 owner/成员缓存（否则本端可能停留在陈旧的 owner）。
    pub fn request_lobby_data(&self, lobby: u64) -> bool {
        use steamworks::sys;
        unsafe {
            let mm = sys::SteamAPI_SteamMatchmaking_v009();
            sys::SteamAPI_ISteamMatchmaking_RequestLobbyData(mm, lobby)
        }
    }

    /// Transfer ownership while the current owner is still in the lobby.
    pub fn set_lobby_owner(&self, lobby: u64, owner: u64) -> bool {
        use steamworks::sys;
        // This transport keeps the initialized Steam client alive.
        unsafe {
            let matchmaking = sys::SteamAPI_SteamMatchmaking_v009();
            !matchmaking.is_null()
                && sys::SteamAPI_ISteamMatchmaking_SetLobbyOwner(matchmaking, lobby, owner)
        }
    }

    /// pump 待处理 Steam 回调（大厅 / 会话建立）。建议每帧调用。
    pub fn run_callbacks(&self) {
        self.client.run_callbacks();
        self.leave_abandoned_lobbies();
    }

    pub(crate) fn leave_abandoned_lobbies(&self) {
        self.admissions.drain(|id| {
            eprintln!("[steam-sess] leaving cancelled lobby {}", id.raw());
            self.matchmaking().leave_lobby(id);
        });
    }

    /// Diagnostic events only. The sole SDK message receive path remains recv_from.
    pub fn drain_session_events(&self) -> Vec<String> {
        self.session_events.lock().unwrap().drain(..).collect()
    }

    /// Passive, bounded diagnostics. No message queue reads or session changes.
    pub fn drain_diagnostic_events(&self) -> Vec<diagnostics::DiagnosticEvent> {
        self.diagnostic_events.lock().unwrap().drain(..).collect()
    }

    /// 本机 SteamID（u64）。
    pub fn steam_id(&self) -> u64 {
        self.client.user().steam_id().raw()
    }

    /// 向指定 SteamID 发一条可靠消息。会话未建立/暂不可发时入队待补发；AUTO_RESTART 使坏会话自动重启。
    fn send_reliable(&mut self, id: u64, data: &[u8]) -> bool {
        use steamworks::networking_types::{NetworkingIdentity, SendFlags};
        let flags = SendFlags::RELIABLE_NO_NAGLE | SendFlags::AUTO_RESTART_BROKEN_SESSION;
        let identity = NetworkingIdentity::new_steam_id(steamworks::SteamId::from_raw(id));
        let result = self.client
            .networking_messages()
            .send_message_to_user(identity, flags, data, 0);
        record_session_event(&self.session_events, format!("sdk_send peer={id} bytes={} result={result:?}", data.len()));
        result.is_ok()
    }

    /// 把可靠补发队列里、且会话当前可发（send 成功）的消息按序补发。
    /// 用 AUTO_RESTART_BROKEN_SESSION 后无需自行判断“已建立”——send 成功不等于对端已收到；失败则留在队首等下一帧。
    ///
    /// 注（E1）：这里**不再** `run_callbacks()` —— 回调泵由 `update` 顶部统一每帧一次（`main.rs:6924`）。
    /// 原先在这里（以及 `recv_messages_into_queue`）也泵，导致“**在收/发路径中间分发 SDK 回调**”
    /// （真机 `!IsLocked()` 断言就集中在接管窗口：每帧广播 Takeover + 逐 peer `send_to`）。
    /// 去掉后最多“晚 1 帧”才能看到会话建立/重启；发送失败仍进 `pending_sends`，下帧顶部泵完再补发。
    fn flush_pending(&mut self) {
        let keys: Vec<u64> = self.pending_sends.keys().copied().collect();
        for id in keys {
            // 用 while let 尽量清空：发送成功才 pop；失败则 break 保留在队首等下帧补发（FIFO 顺序）。
            while let Some(head) = self.pending_sends.get(&id).and_then(|q| q.front().cloned()) {
                let ok = self.send_reliable(id, &head);
                if !ok {
                    break; // 会话仍不可发：留队，下帧再补
                }
                self.pending_sends.get_mut(&id).map(|q| q.pop_front());
            }
            if self.pending_sends.get(&id).is_some_and(|q| q.is_empty()) {
                self.pending_sends.remove(&id);
            }
        }
    }

    /// 把一条待发消息入队（带长度上限防无限增长：长期不可发时丢最老，避免内存膨胀）。
    fn push_pending(&mut self, id: u64, bytes: &[u8]) {
        let q = self.pending_sends.entry(id).or_default();
        if let Some(dropped) = enqueue_pending(q, bytes) {
            self.pending_drops = self.pending_drops.saturating_add(1);
            if let Some(round) = dropped_learning_cfg_round(self.lobby_scope, &dropped) {
                self.dropped_learning_cfg_rounds.insert(id, round);
            }
            if self.pending_drops.is_power_of_two() {
                let tag = lobby_payload(self.lobby_scope, &dropped).and_then(|payload| payload.first());
                let event = format!("pending outbox overflow peer={id} total_dropped={} dropped_tag={tag:?} dropped_bytes={}", self.pending_drops, dropped.len());
                eprintln!("[steam-p2p] {event}");
                record_session_event(&self.session_events, event);
            }
        }
    }

    /// 从「指定 SteamID 频道」读取收到的消息（UDP 风格，接收方无需维护连接）。
    /// 注意：`receive_messages_on_channel` 一次会拿回并**出队**一批（最多 batch）消息；这里把整批存入
    /// `recv_queue`，由 `recv_from` 逐条交付（否则同批次第 2 条及以后（如 PlayerCfg 跟在 RoomState 后到达）会被丢）。
    ///
    /// 注（E1）：这里**不再** `run_callbacks()` —— 回调泵由 `update` 顶部统一每帧一次（`main.rs:6924`），
    /// 避免“在收包路径中间分发 SDK 回调”。
    fn recv_messages_into_queue(&mut self, batch: usize) {
        let msgs = self.client.networking_messages().receive_messages_on_channel(0, batch);
        for m in msgs {
            self.recv_msgs += 1;
            if let (Some(sid), Some(data)) = (
                m.identity_peer().steam_id(),
                lobby_payload(self.lobby_scope, m.data()),
            ) {
                // 诊断（本轮加）：快照到达时机/大小 —— 用于判定“~1s 一卡”是否与快照包相关。
                if data.first() == Some(&10) {
                    eprintln!("[steam-p2p] recv Snapshot {} bytes from {}", data.len(), sid.raw());
                }
                self.recv_queue.push_back((sid.raw(), data.to_vec()));
            }
        }
    }

    /// 某 Steam 端点的会话当前是否为 Connected（诊断用；收发不依赖它）。
    pub fn is_established(&self, id: u64) -> bool {
        use steamworks::networking_types::{NetworkingIdentity, NetworkingConnectionState};
        let identity = NetworkingIdentity::new_steam_id(steamworks::SteamId::from_raw(id));
        let (state, _, _) = self.client.networking_messages().get_session_connection_info(&identity);
        state == NetworkingConnectionState::Connected
    }

    /// 展厅（Matchmaking）句柄；用 `create_lobby`/`join_lobby`/`lobby_members` 做成员→槽位。
    pub fn matchmaking(&self) -> steamworks::Matchmaking {
        self.client.matchmaking()
    }

    /// 好友（Friends）句柄；用 `get_friend(id).name()` 拿 Steam 昵称。
    pub fn friends(&self) -> steamworks::Friends {
        self.client.friends()
    }

    /// 应用（Apps）句柄；用 `current_game_language()` 读玩家在 Steam 里给本游戏设置的语言。
    pub fn apps(&self) -> steamworks::Apps {
        self.client.apps()
    }

    /// 玩家为**本游戏**设置的语言码（Steam 语言设置；未单独设置时回退到 Steam 客户端语言）。
    /// 返回如 `"schinese"` / `"english"`；读不到返回 `None`。
    pub fn current_game_language(&self) -> Option<String> {
        let code = self.client.apps().current_game_language();
        if code.is_empty() {
            None
        } else {
            Some(code)
        }
    }

    /// ISteamNetworkingMessages 句柄：查某 peer 会话的实时质量（如 ping）。
    pub fn networking_messages(&self) -> steamworks::networking_messages::NetworkingMessages {
        self.client.networking_messages()
    }

    /// 用户统计/成就/排行榜（UserStats）句柄。
    pub fn user_stats(&self) -> steamworks::UserStats {
        self.client.user_stats()
    }

    /// UGC（创意工坊）句柄：查询/订阅/发布音频包。
    pub fn ugc(&self) -> steamworks::UGC {
        self.client.ugc()
    }

    /// 当前进程的 AppID（来自 `steam_appid.txt`/Steam）。
    pub fn app_id(&self) -> u32 {
        self.client.utils().app_id().0
    }

    /// 该 App 是否被 Steam 视为“已安装”（从仓库直跑、非 Steam 安装时为 false）。
    pub fn app_installed(&self) -> bool {
        let a = self.client.utils().app_id();
        self.client.apps().is_app_installed(a)
    }

    /// 在 Steam 覆盖层打开一个网页（如本作创意工坊页）。
    pub fn open_url(&self, url: &str) {
        self.client.friends().activate_game_overlay_to_web_page(url);
    }

    /// 已订阅物品数 + 其中已安装（可扫描）数：设置页显示「已订阅 N（就绪 M）」。
    pub fn subscribed_item_counts(&self) -> (usize, usize) {
        let ugc = self.client.ugc();
        let items = ugc.subscribed_items(false);
        let installed = items
            .iter()
            .filter(|id| ugc.item_state(**id).contains(steamworks::ItemState::INSTALLED))
            .count();
        (items.len(), installed)
    }

    /// 已订阅工坊物品的**状态列表**（用于设置页“工坊物品”一屏概览）。
    pub fn workshop_items(&self) -> Vec<WorkshopItemInfo> {
        let ugc = self.client.ugc();
        let mut out = Vec::new();
        for id in ugc.subscribed_items(false) {
            let st = ugc.item_state(id);
            let (downloaded, total) = ugc.item_download_info(id).unwrap_or((0, 0));
            out.push(WorkshopItemInfo {
                id: id.0,
                installed: st.contains(steamworks::ItemState::INSTALLED),
                needs_update: st.contains(steamworks::ItemState::NEEDS_UPDATE),
                downloading: st.contains(steamworks::ItemState::DOWNLOADING)
                    || st.contains(steamworks::ItemState::DOWNLOAD_PENDING),
                downloaded,
                total,
            });
        }
        out
    }

    /// 立即下载/更新某个工坊物品（`high_priority=true`）。返回是否已提交。
    pub fn download_item(&self, id: u64) -> bool {
        self.client.ugc().download_item(steamworks::PublishedFileId(id), true)
    }

    /// Steam Cloud 是否可用（应用 + 账号都启用）。
    pub fn cloud_enabled(&self) -> bool {
        let rs = self.client.remote_storage();
        rs.is_cloud_enabled_for_app() && rs.is_cloud_enabled_for_account()
    }

    /// 读 Steam Cloud 文本文件（不存在/读取失败 → `None`）。
    pub fn cloud_read(&self, name: &str) -> Option<String> {
        use std::io::Read;
        let f = self.client.remote_storage().file(name);
        if !f.exists() {
            return None;
        }
        let mut s = String::new();
        f.read().read_to_string(&mut s).ok().map(|_| s)
    }

    /// 写 Steam Cloud 文本文件；返回是否写入成功。
    pub fn cloud_write(&self, name: &str, data: &str) -> bool {
        use std::io::Write;
        let f = self.client.remote_storage().file(name);
        let mut w = f.write();
        w.write_all(data.as_bytes()).is_ok()
    }

    /// Steam Cloud 文件时间戳（`0` = 不存在）。
    pub fn cloud_timestamp(&self, name: &str) -> i64 {
        self.client.remote_storage().file(name).timestamp()
    }

    /// 创意工坊发布①：创建空白物品。回调里把 `(PublishedFileId, 需先同意协议?)` 写回 channel。
    /// **必须**在主线程调 `run_callbacks` 后通过 channel 拿到结果（`create_item` 是异步 API）。
    pub fn create_workshop_item(&self) -> std::sync::mpsc::Receiver<Result<(u64, bool), String>> {
        let (tx, rx) = std::sync::mpsc::channel();
        let app_id = self.client.utils().app_id();
        self.client
            .ugc()
            .create_item(app_id, steamworks::FileType::Community, move |res| {
                let _ = tx.send(match res {
                    Ok((id, needs_agreement)) => Ok((id.0, needs_agreement)),
                    Err(e) => Err(format!("{e}")),
                });
            });
        rx
    }

    /// 创意工坊发布②：对给定物品开始一次更新并提交（内容 = `content_path` 目录）。
    /// 返回可轮询进度的 `UpdateWatchHandle` 与“完成/失败”通知的 channel。
    pub fn submit_workshop_update(
        &self,
        u: WorkshopUpdate,
    ) -> (
        steamworks::UpdateWatchHandle,
        std::sync::mpsc::Receiver<Result<u64, String>>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        let app_id = self.client.utils().app_id();
        let ugc = self.client.ugc();
        let update = ugc.start_item_update(app_id, steamworks::PublishedFileId(u.file_id));
        let update = update
            .content_path(&u.content_path)
            .title(&u.title)
            .description(&u.description)
            .visibility(u.visibility);
        // 标签可选：Steam 会在**提交时**校验 tag 是否在后台已定义，未定义会 `k_EResultInvalidParam`。
        let update = if u.tags.is_empty() {
            update
        } else {
            update.tags(u.tags, false)
        };
        let update = match u.preview {
            Some(p) => update.preview_path(&p),
            None => update,
        };
        let handle = update.submit(None, move |res| {
            let _ = tx.send(match res {
                Ok((id, _)) => Ok(id.0),
                Err(e) => Err(format!("{e}")),
            });
        });
        (handle, rx)
    }

    /// 注册一个 Steam 回调并**持有句柄**（句柄存活期间回调有效；`run_callbacks` 时触发）。
    /// 用于好友邀请/加入请求（`GameLobbyJoinRequested` / `GameRichPresenceJoinRequested`）等。
    pub fn register_callback<C, F>(&mut self, f: F)
    where
        C: steamworks::Callback,
        F: FnMut(C) + 'static + Send,
    {
        let handle = self.client.register_callback(f);
        self.callback_handles.push(handle);
    }
}

const LOBBY_HEADER: &[u8; 4] = b"LLM\x01";
const PENDING_MAX: usize = 1024;

fn enqueue_pending(queue: &mut VecDeque<Vec<u8>>, bytes: &[u8]) -> Option<Vec<u8>> {
    let dropped = if queue.len() >= PENDING_MAX { queue.pop_front() } else { None };
    queue.push_back(bytes.to_vec());
    dropped
}

fn lobby_packet(lobby: u64, payload: &[u8]) -> Vec<u8> {
    let mut packet = Vec::with_capacity(12 + payload.len());
    packet.extend_from_slice(LOBBY_HEADER);
    packet.extend_from_slice(&lobby.to_be_bytes());
    packet.extend_from_slice(payload);
    packet
}

fn lobby_payload(scope: Option<u64>, wire: &[u8]) -> Option<&[u8]> {
    match (scope, wire.strip_prefix(LOBBY_HEADER)) {
        (Some(lobby), Some(rest)) => rest.strip_prefix(lobby.to_be_bytes().as_slice()),
        (None, None) => Some(wire),
        _ => None,
    }
}

fn dropped_learning_cfg_round(scope: Option<u64>, wire: &[u8]) -> Option<u32> {
    let payload = lobby_payload(scope, wire)?;
    if payload.first() != Some(&net::proto::TAG_SKILL) {
        return None;
    }
    match net::Packet::decode(payload)? {
        net::Packet::PlayerCfg { round, .. } => Some(round),
        _ => None,
    }
}

impl Transport for SteamTransport {
    /// 传输收发统计（诊断，判定包是否直发/入队/被收）：`(direct_sends, queued_sends, recv_msgs)`。
    fn send_stats(&self) -> (u64, u64, u64) {
        (self.direct_sends, self.queued_sends, self.recv_msgs)
    }

    /// 收到的消息 tag 分布（诊断）：`(total, tag8_stock/PlayerCfg, tag16_roomstate)`。
    fn recv_tag_counts(&self) -> (u64, u64, u64) {
        (self.recv_msgs, self.recv_tag_skill, self.recv_tag_room)
    }

    fn send_to(&mut self, buf: &[u8], peer: &Peer) -> io::Result<usize> {
        // 先把上一轮“会话未建/暂不可发”而积压的可靠消息补发出去。
        self.flush_pending();
        match peer {
            Peer::Steam { id, .. } => {
                let packet;
                let wire = if let Some(lobby) = self.lobby_scope {
                    packet = lobby_packet(lobby, buf);
                    packet.as_slice()
                } else {
                    buf
                };
                // 若该 peer 还有未补发成功的历史可靠消息，此刻直接发新 buf 会乱序（RELIABLE 有序）；
                // 统一追加到队尾，让 flush 按 FIFO 顺序发出。
                if self.pending_sends.get(id).is_some_and(|q| !q.is_empty()) {
                    self.queued_sends += 1;
                    self.push_pending(*id, wire);
                    return Ok(buf.len());
                }
                match self.send_reliable(*id, wire) {
                    true => {
                        self.direct_sends += 1;
                        Ok(buf.len())
                    }
                    false => {
                        // 会话尚未建立 / 暂不可发 / 发送失败：入队待补发。
                        if self.send_fail_logs < 10 {
                            self.send_fail_logs += 1;
                            eprintln!("[steam-p2p] send_to {id}: not sendable yet (session establishing?) -> queued for re-send");
                        }
                        self.queued_sends += 1;
                        self.push_pending(*id, wire);
                        Ok(buf.len())
                    }
                }
            }
            Peer::Udp(_) => Err(io::Error::other("Peer::Udp 不适用于 SteamTransport")),
        }
    }

    fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<Option<(usize, Peer)>> {
        // 先推进会话/补发，再收帧。
        self.flush_pending();
        // 缓冲为空才取新一批（receive_messages_on_channel 一次出队一批；若只回第一条会丢同批次后续消息）。
        if self.recv_queue.is_empty() {
            self.recv_messages_into_queue(32);
        }
        while let Some((pid, data)) = self.recv_queue.pop_front() {
            // 诊断：按 tag 累计（确认 PlayerCfg(TAG_SKILL=8) 是否真的到达交付层）。
            if data.first() == Some(&8) {
                self.recv_tag_skill += 1;
            }
            if data.first() == Some(&16) {
                self.recv_tag_room += 1;
            }
            if data.len() <= buf.len() {
                buf[..data.len()].copy_from_slice(&data);
                return Ok(Some((data.len(), Peer::Steam { id: pid, conn: None })));
            }
            // S1：缓冲区过小则丢弃该包——此前是静默丢弃，迁移/重连会因此卡死且无从排查。
            // 现打印告警（含对端/大小/上限），并丢弃该包。上层 rcv 现统一为 256KiB，正常不应再触发。
            eprintln!(
                "[steam-p2p] DROP oversized packet from {pid}: {} bytes > rcv buf {} bytes (snapshot 过大？)",
                data.len(),
                buf.len()
            );
        }
        Ok(None)
    }

    fn local(&self) -> Peer {
        Peer::Steam {
            id: self.client.user().steam_id().raw(),
            conn: None,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn pending_outbox_can_evict_shop_config_before_it_reaches_steam() {
        use net::Packet;
        let lobby = 22;
        let mut queue = VecDeque::new();
        let config = lobby_packet(lobby, &Packet::PlayerCfg {
            index: 1, round: 3, bytes: vec![1, 2, 3],
        }.encode());
        let reconnect = lobby_packet(lobby, &Packet::ReconnectReq {
            identity: 2000, last_known_seq: 10,
        }.encode());
        let room_state = |seq| lobby_packet(lobby, &Packet::RoomState {
            index: 1, ready: true, build_done: false, input_bytes: (seq as u32).to_be_bytes().to_vec(),
        }.encode());

        assert_eq!(enqueue_pending(&mut queue, &config), None);
        for seq in 0..PENDING_MAX - 1 {
            assert_eq!(enqueue_pending(&mut queue, &room_state(seq)), None);
        }
        let dropped = enqueue_pending(&mut queue, &room_state(PENDING_MAX - 1)).unwrap();
        assert_eq!(dropped, config);
        assert_eq!(dropped_learning_cfg_round(Some(lobby), &dropped), Some(3));
        assert_eq!(dropped_learning_cfg_round(Some(lobby + 1), &dropped), None);
        assert_eq!(dropped_learning_cfg_round(Some(lobby), &reconnect), None);
        assert_eq!(dropped_learning_cfg_round(Some(lobby), &room_state(0)), None);
        assert_eq!(enqueue_pending(&mut queue, &reconnect), Some(room_state(0)));
        assert_eq!(queue.len(), PENDING_MAX);
        for (seq, message) in (1..PENDING_MAX).zip(&queue) {
            assert_eq!(message, &room_state(seq));
        }
        assert_eq!(queue.back(), Some(&reconnect));
        for seq in 1..PENDING_MAX {
            assert_eq!(enqueue_pending(&mut queue, &room_state(PENDING_MAX + seq)), Some(room_state(seq)));
        }
        assert_eq!(enqueue_pending(&mut queue, &room_state(2 * PENDING_MAX)), Some(reconnect));
    }

    #[test]
    fn steam_lobby_scope_discards_old_seq_zero_before_dispatch() {
        use super::{lobby_packet, lobby_payload};
        use net::Packet;
        let old = Packet::Frame { seq: 0, entries: vec![(1, vec![1])] };
        let fresh = Packet::Frame { seq: 0, entries: vec![(1, vec![2])] };
        let old = lobby_packet(11, &old.encode());
        let new = lobby_packet(22, &fresh.encode());
        assert!(lobby_payload(Some(22), &old).is_none());
        assert!(lobby_payload(None, &old).is_none()); // Session adopted by menu.
        assert!(lobby_payload(Some(22), &fresh.encode()).is_none());
        assert_eq!(Packet::decode(lobby_payload(Some(22), &new).unwrap()).unwrap().encode(), fresh.encode());
        // A change of authority *within* Lobby 22 does not alter the transport scope.
        let takeover = Packet::Takeover { seq: 5, participants: vec![200] }.encode();
        assert_eq!(lobby_payload(Some(22), &lobby_packet(22, &takeover)), Some(takeover.as_slice()));
    }
    use super::*;

    #[test]
    #[ignore = "需要真机 Steam 登录 + AppID(908660)，且每进程一个 Client"]
    fn init_and_read_own_steam_id() {
        let t = SteamTransport::init(908660, 1337).expect("Steam 初始化应成功");
        let sid = t.steam_id();
        assert!(sid != 0, "本机 SteamID 不应为 0");
        eprintln!("[net-steam] own SteamID={sid} (hex {sid:#x})");
        match t.local() {
            Peer::Steam { id, .. } => assert_eq!(id, sid),
            _ => panic!("local() 应为自己的 Peer::Steam"),
        }
    }
}
