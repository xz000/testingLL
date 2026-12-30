//! ggez 客户端 —— Circle Brawl（圆圈之战）：Warlock Brawl（098c）复刻的输入采集与渲染层。
//!
//! - 玩家圆：**右键**设置移动目标点，圆球匀速走过去，到达即停
//! - 场地逐渐收缩，出界扣血；球被挤到边缘/相互重叠会受压损血
//! - 单机模式下有确定性机器人 AI 陪练
//! - 联网：局域网（--host/--join）与 Steam 大厅（--steam-host/--steam-join）
//!
//! 玩法逻辑全部在 `game-core` 的 `World` 中，本文件只负责输入采集与渲染。

// 发布版在 Windows 上使用 GUI 子系统：不弹出黑色命令行窗口，改善玩家体验。
// 由 `gui` feature 控制（**只由 publish.ps1 开启**）——不能用 `not(debug_assertions)`：
// release profile 为帧同步确定性强制开了 `debug-assertions = true`，该判定恒假。
// 本地 debug / release 手动构建仍保留 console（便于看日志/调试）。
#![cfg_attr(all(windows, feature = "gui"), windows_subsystem = "windows")]

use game_core::fix::{cos, sin, Fix64, Vec2};
use game_core::meta::{MatchConfig, MatchPhase, MatchState};
use game_core::rng::Rng;
use game_core::skill::SkillId;
use game_core::world::{PlayerInput, World};
use ggez::event::{self, EventHandler as _};
use ggez::graphics::{self, Canvas, Color, DrawMode, Mesh};
// 让 `SteamTransport::send_stats()`（trait 默认实现由 net-steam 覆盖）在泛型代码里可直接调用。
#[cfg(feature = "steam")]
use net::transport::Transport as _;
use ggez::mint::Point2;
use ggez::{Context, GameResult};

mod netlink;
mod shop_input;
use shop_input::{Offers, ShopOrder};
use game_core::shop::ShopCommand;
#[cfg(feature = "bot-lab")]
mod bot_lab;

/// 可复用 UI 原语（U3）：主题 / 文本排版 / 面板 / 可点行 / 命中登记 / 滚动。
mod ui;
/// 诊断日志（带毫秒时间戳落盘）：联机延迟/卡顿分析用。
mod logging;

// Steam 联机逻辑（feature 门控，独立模块便于阅读维护；字段与方法均属 `Game`，纯逻辑分组）。
mod steam;
#[cfg(feature = "steam")]
mod lobby_chat_ui;
/// R5a：重连会话描述（崩溃重开后「重新加入上一局」用）。仅 Steam。
#[cfg(feature = "steam")]
mod rejoin;
#[cfg(feature = "steam")]
mod match_identity;
#[cfg(feature = "steam")]
mod replay;
/// 界面按键契约（确认键等）：文案与判定放一起，单测钉住两者一致。
mod keys;

mod local_settings;

/// Steam AppID 与版本能力开关（正式版 / demo 由 feature 区分）：编译期常量，见 `appid.rs`。
mod appid;

/// 多语言（i18n）：以中文原文为 key 查英文表；语言可由 Steam 设置或本地设置决定。
mod i18n;

mod audio;
/// 外部音频包（音效/BGM 的外部目录选择）：纯逻辑，见 `audio_pack.rs`。
mod audio_pack;
/// Steam 库 / 创意工坊内容目录探测（音频包与图标包共用的纯路径函数）。
mod steam_paths;
/// 外部图标包（HUD/商店图标的外部目录选择）：纯逻辑，见 `icon_pack.rs`。
/// I0 基础设施——I1 接入 HUD 后移除 `allow(dead_code)`。
#[allow(dead_code)]
mod icon_pack;
/// 图标图像缓存（ggez 侧）：按图标键懒加载 + 缓存。
mod icons;
/// 表现层 P3：客户端本地特效（命中闪光/火花）——纯客户端、不进快照。
mod fx;
#[cfg_attr(not(feature = "steam"), allow(dead_code))]
mod settings_ui;
/// 版面骨架（四带网格）：把"各界面手工摆坐标"改成"按带填充"，可单测。
/// 目前使用者均在大厅（Steam）界面，故非 steam 构建下允许未用；接入更多界面后可移除。
#[cfg_attr(not(feature = "steam"), allow(dead_code))]
mod layout;

/// 机器人数量（不含玩家本人）。当前 Solo/局域网均无本地 AI；保留该常量供将来“带 AI 测试”模式复用。
#[allow(dead_code)]
const BOTS: u32 = 7;
/// 固定步长模拟（帧率）
const TICK: f64 = 1.0 / 60.0;
/// 单次 `update` 最多追赶的模拟步数：卡顿后排空 accumulator 时，避免一帧内连续 step 十几步
/// （呈现为“卡一下 → 快进一下”）。固定节拍 host 启用后放宽到 8（~133ms），以更好追回本机长帧；
/// 超出部分直接丢弃；推进仍严格按收到的权威帧，不影响确定性。
const MAX_CATCHUP_STEPS: usize = 8;
/// 「右键移动目标」的到达判定半径（世界单位）：世界清掉 `move_target` 后，角色距目标在此半径内才视为“到达”，
/// 据此停止每帧重发。取值覆盖一帧最大位移（含冰面不吸附的滑行落点）。
const PLAYER_TARGET_ARRIVE_EPS: f64 = 12.0;

/// 当前 Unix 秒（取不到时返回 0）。仅 Steam（R5c 会话时间戳）。
#[cfg(feature = "steam")]
fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 固定步长累加器：加入本帧时间（上限 0.25s）并夹到 [`MAX_CATCHUP_STEPS`] 步以内。
/// 纯函数，便于单测。
fn accumulate_tick(acc: f64, dt: f64) -> f64 {
    (acc + dt.min(0.25)).min(MAX_CATCHUP_STEPS as f64 * TICK)
}

/// 网络时序统计窗口（每 5s 汇总一行后清零）：间隔分桶（≤25/≤42/≤59/>59ms）+ 最大间隔。
/// 桶边界对应 16.7/33/50ms 帧间隔的“正常/晚 1 帧/晚 2 帧/更多”。
#[cfg(feature = "steam")]
#[derive(Clone, Copy, Default)]
struct IntervalStats {
    b1: u32,
    b2: u32,
    b3: u32,
    b4: u32,
    max_ms: f32,
    count: u32,
}

#[cfg(feature = "steam")]
impl IntervalStats {
    fn record(&mut self, ms: f32) {
        self.count += 1;
        self.max_ms = self.max_ms.max(ms);
        if ms <= 25.0 {
            self.b1 += 1;
        } else if ms <= 42.0 {
            self.b2 += 1;
        } else if ms <= 59.0 {
            self.b3 += 1;
        } else {
            self.b4 += 1;
        }
    }

    fn summary(&self) -> String {
        format!(
            "16/33/50/67+={}/{}/{}/{} max={:.0}ms n={}",
            self.b1, self.b2, self.b3, self.b4, self.max_ms, self.count
        )
    }

    fn reset(&mut self) {
        *self = Self::default();
    }
}
/// 施法按键的「冷却预输入余量」（秒）：帧同步下客户端本地世界可能落后/领先权威若干帧，
/// 只在 CD 剩余 <= 该值时响应按键（显示瞄准/施法），避免 CD 中按字母出现瞄准线误导玩家。
const CAST_READY_LEAD_SECS: f64 = 0.2;
/// 玩家本人 = id 0
const PLAYER_ID: u32 = 0;

/// LAN host：客户端连续空闲这么多帧判定为掉线。
const HOST_DROP_TICKS: u32 = 180;
/// Steam host：有效输入或 RoomState 心跳连续缺失的单调时间上限。
#[cfg(feature = "steam")]
const STEAM_CLIENT_SILENT_SECS: f64 = 3.0;
/// host 配置同步的稳定等待帧数：`all_cfgs` 满足后再等这么多帧（期间继续收最新配置），
/// 避免上一局在途旧包让 `all_cfgs` 提前满足、广播旧配置（修复局间绑定被清空的竞态）。
const HOST_CFG_SETTLE_TICKS: u32 = 15;
#[cfg(feature = "steam")]
const STEAM_SHOP_TRANSITION_SECS: f64 = 3.0;
/// host：每隔多少帧保存一次世界快照（供重连）。约 0.5 秒。
const SNAPSHOT_EVERY: u64 = 30;
/// host（Steam）：每隔多少帧 **广播** 一次快照给各 client（供主机迁移/接管）。
/// 快照本地保存仍按 `SNAPSHOT_EVERY`（重连用），广播频率更低以避开「大包挤可靠频道」的卡顿；
/// 接管时取「缓存快照 vs 新 host 自己的 World」中 seq 更新的一份（`newer_snapshot`），故低频不会多回滚。
/// 必须为 `SNAPSHOT_EVERY` 的整数倍。约 2.5 秒。
#[cfg(feature = "steam")]
const SNAPSHOT_BROADCAST_EVERY: u64 = 150;
/// host：在线集（谁“已离开”）除变化时立即广播外，每隔多少帧**兜底重播**一次（约 2s）。
/// 重连端在归队握手期会丢掉非 Snapshot 包（`recv_snapshot` 只认 Snapshot），靠周期重播收敛。
#[cfg(feature = "steam")]
const ONLINE_BCAST_EVERY: u64 = 120;
/// 学习期：本机 `learn_remaining` 与 host 快照里的相差超过此值才对齐（秒）。
/// 阈值要 > 快照传输/广播延迟（~2.5s），避免正常倒数被反复回跳；只纠正显著不同步（如迁移后）。
#[cfg(feature = "steam")]
const LEARN_RESYNC_THRESHOLD_SECS: f64 = 3.0;
/// client：连续多少帧未收到权威帧判定为“掉线/等待重连”（进入重连 UI）。约 3 秒。
const CLIENT_STALE_TICKS: u64 = 180;
/// client：连续多少秒未收到 host 包（学习或暂停）/权威帧（正常战斗）后进入恢复探测。
/// 与 `CLIENT_STALE_TICKS`（≈3s）同义，但用**墙钟时间**——不受窗口失焦/卡帧导致的 update 频率漂移影响；
/// 两个条件取 **或**（时间为主，旧计数作兼容兼底）。
#[cfg(feature = "steam")]
const STEAM_HOST_SILENT_SECS: f64 = 3.0;

/// Host-silence timeout is wall-clock only. The old tick fallback fired at
/// 180 updates, which is only ~1.25s on a 144 Hz client and could trigger
/// migration while the host was still within the intended 3s window.
#[cfg(feature = "steam")]
fn host_silence_timed_out(elapsed: f64) -> bool {
    elapsed >= STEAM_HOST_SILENT_SECS
}

#[cfg(feature = "steam")]
fn send_learning_cfg_if_needed(
    cfg: Vec<u8>,
    last_sent: &mut Vec<u8>,
    cfg_evicted: bool,
    send: impl FnOnce(&[u8]) -> std::io::Result<()>,
) {
    if cfg_evicted {
        last_sent.clear();
    }
    if !cfg.is_empty() && *last_sent != cfg && send(&cfg).is_ok() {
        *last_sent = cfg;
    }
}
/// host（学习期）：在线集兜底重播间隔（秒）——兼作**下行心跳**（学习期没有帧可当心跳）。
/// 判活阈值 3s > 2s，故即使丢一个包也不会误判；原先“每帧广播”（~60 个可靠包/s）已无必要。
#[cfg(feature = "steam")]
const STEAM_ONLINE_BCAST_SECS: f64 = 2.0;
/// Steam（client）：进入迁移后，探测“host 是否还在”的帧数（发 ReconnectReq 等 Snapshot 应答）。约 1 秒。
/// 超时无应答则判定 host 掉线，开始选举新 host。
#[cfg(feature = "steam")]
const MIGRATE_PROBE_TICKS: u64 = 90;
/// S1：client 静默多少帧后显示「正在等待房主…」非模态提示（约 0.5s）。
#[cfg(feature = "steam")]
const STALE_HINT_TICKS: u64 = 30;
/// S4：迁移阶段 A 重发 `ReconnectReq` 的间隔帧数（约 0.25s；host 侧另有回包限速）。
#[cfg(feature = "steam")]
const RECONNECT_REQ_EVERY: u64 = 15;
/// R3'：owner 迟迟未移交（无法确定合法新 host）时的兜底拍数（**约 120s**）→ 回菜单。
/// 为什么是 120s：Step 0 真机实测——Steam 要等它判定断线房主超时（观测到 **~20–94s 波动**）才把房主移出大厅并自动移交 owner；
/// 因此必须等得够久（60s 仍不够）。
#[cfg(feature = "steam")]
const MIGRATE_NO_OWNER_BAIL_TICKS: u64 = 7200;
/// R5c：归队握手超时（帧，约 15s）→ 放弃并回主菜单。仅 Steam。
#[cfg(feature = "steam")]
/// Wall-clock budget for the recovery handshake. The old value was counted in
/// update ticks (900), which expired after ~6.25s on a 144 Hz client while the
/// host could legitimately wait for a shop commit. 25s covers the worst normal
/// HostGather+transition window while still returning to the menu eventually.
const STEAM_REJOIN_TIMEOUT_SECS: f64 = 25.0;
/// R8：client backlog 超过该帧数才触发追赶加速（避开平时抖动）。仅 Steam。
#[cfg(feature = "steam")]
const CATCHUP_BACKLOG_THRESHOLD: usize = 6;
/// R8：每个 update 最多推进的帧数上限（含正常步），防一帧内 step 过多卡顿。仅 Steam。
#[cfg(feature = "steam")]
const CATCHUP_MAX_PER_UPDATE: usize = 10;

/// R8：本 update 是否还应继续推进一帧？
/// - 正常：`accumulator >= TICK`（实时节奏）；
/// - 追赶：`pending_len` 超过阈值且本 update 步数未达上限 → 额外消费 backlog（有界）。
///
/// 纯函数，便于单测。仅 Steam。
#[cfg(feature = "steam")]
fn should_step_more(accumulator: f64, pending_len: usize, steps_done: usize) -> bool {
    accumulator >= TICK
        || (pending_len > CATCHUP_BACKLOG_THRESHOLD && steps_done < CATCHUP_MAX_PER_UPDATE)
}
/// 单机开局配置超时：等这么久没按开始就用默认配置自动开始第一轮（避免窗口没焦点/按键收不到导致卡死）。
const PRE_GAME_TIMEOUT_SECS: f64 = 60.0;
/// 配置同步开始后的判活宽限，随后按实际收到的房主消息判活。
#[cfg(feature = "steam")]
const CFG_SYNC_LIVENESS_GRACE_SECS: f64 = 10.0;
/// 房主分别限制提交阶段和核对阶段的等待时间。
#[cfg(feature = "steam")]
const STEAM_SHOP_HOST_STAGE_TIMEOUT_SECS: f64 = 15.0;
/// 客户端要给房主两段超时及开战过渡留出完整时间。
#[cfg(feature = "steam")]
const STEAM_SHOP_CLIENT_WAIT_SECS: f64 = 2.0 * STEAM_SHOP_HOST_STAGE_TIMEOUT_SECS + STEAM_SHOP_TRANSITION_SECS;
/// Steamworks 应用 AppID —— 由 `appid.rs` 按 **feature** 决定（正式版 908660 / demo 1042120）。
/// 曾经在这里写死 908660；demo 版必须换 AppID，否则会以正式版身份初始化（云/工坊/统计全作用到正式版上）。
#[cfg(feature = "steam")]
use appid::APP_ID;/// Steam P2P 虚拟端口（host/peer 约定一致）。
#[cfg(feature = "steam")]
const STEAM_VIRTUAL_PORT: i32 = 1337;
/// Steam 对局确定性世界种子（各端一致，重建 world 用）。
#[cfg(feature = "steam")]
const STEAM_SEED: u64 = 20260812;
/// Steam 房间：全员就绪后进入配置/开战的缓冲倒计时（秒）。
#[cfg(feature = "steam")]
const STEAM_READY_COUNTDOWN_SECS: f32 = 5.0;
/// Steam 房间：倒计时最后这么多秒**不允许取消就绪**（锁定），防止临界竞态（避免有人卡最后一瞬取消导致不同步）。
#[cfg(feature = "steam")]
const STEAM_COUNTDOWN_LOCK_SECS: f32 = 2.0;
/// Steam 建房：玩家人数上限允许的最大值（steamworks 支持到 250，这里给竞技场设实际可玩的上限）。
#[cfg(feature = "steam")]
const STEAM_MAX_PLAYERS: u8 = 64;
/// SteamSession 的时间预算单位是 1/60 秒，按单调时钟结算，与渲染速度无关。
#[cfg(feature = "steam")]
const STEAM_LOBBY_CREATE_BEATS: u32 = 25 * 60;
/// RequestLobbyList 的平台超时为 20 秒。
#[cfg(feature = "steam")]
const STEAM_LOBBY_LIST_BEATS: u32 = 20 * 60;
#[cfg(feature = "steam")]
const STEAM_LOBBY_JOIN_BEATS: u32 = 5 * 60;
#[cfg(feature = "steam")]
const STEAM_LOBBY_FIND_BEATS: u32 = STEAM_LOBBY_LIST_BEATS + STEAM_LOBBY_JOIN_BEATS;
/// Steam 按 id 加入：单次超时后的最大尝试次数（含首次）。超时会自动重试，不等同于明确拒绝。
#[cfg(feature = "steam")]
const STEAM_LOBBY_JOIN_ATTEMPTS: u32 = 3;
/// Steam 归队：一次失败后到下一次允许按 Y 重试的最小间隔（秒）。
/// Steam 对 `JoinLobby` 有速率限制（`RatelimitExceeded`），连按 Y / 内部重试连发会被直接拒。
#[cfg(feature = "steam")]
const STEAM_REJOIN_RETRY_COOLDOWN: f64 = 5.0;
/// Steam 建房：默认玩家数（创建房间界面的初始值）。
#[cfg(feature = "steam")]
const STEAM_DEFAULT_PLAYERS: u8 = 2;
/// Steam 建房：总轮数上限允许的最大值（256 基本无限制）。
#[cfg(feature = "steam")]
const STEAM_MAX_ROUNDS: u32 = 256;
/// Steam 建房：默认总轮数（创建房间界面的初始值，与 MatchConfig 默认一致）。
#[cfg(feature = "steam")]
const STEAM_DEFAULT_ROUNDS: u32 = 3;
/// Steam 建房：局间准备时间（秒）默认值。**必须与 `MatchConfig::default().between_rounds_time_secs` 一致**（098c uo=30）。
#[cfg(feature = "steam")]
const STEAM_DEFAULT_LEARN_SECS: u32 = 30;
/// Steam 建房：金币类字段的单档金额上限（初始金币 / 每轮金币 / 每档名次奖励）。
#[cfg(feature = "steam")]
const STEAM_MAX_GOLD: i32 = 99999;
/// Steam 建房：开局初始金币默认值。**必须与 `MatchConfig::default().starting_gold` 一致**（098c 全局 `Qo=20`）。
#[cfg(feature = "steam")]
const STEAM_DEFAULT_STARTING_GOLD: i32 = 20;
/// Steam 建房：每轮固定金币（参与奖）默认值。**必须与 `MatchConfig::default().gold_per_round` 一致**（098c 设置 17 `qo=10`）。
#[cfg(feature = "steam")]
const STEAM_DEFAULT_GOLD_PER_ROUND: i32 = 10;
/// 化身模式：击杀化身的奖励金（098c `AI` nn==3 的 `+lo`；`ed()` 默认 lo=1）。
const AVATAR_KILL_REWARD: i32 = 1;
/// 化身模式：化身本人的击杀奖励金（098c `AI` nn==3 的 `+1`）。
const AVATAR_SLAY_REWARD: i32 = 1;
/// 基础生命恢复默认值（HP/s；098c `In=.05`/0.1s）。
const STEAM_DEFAULT_REGEN: f64 = 0.5;
/// 单机试验场固定种子（世界生成确定性；与 `--solo` 一致）。
const SOLO_SEED: u64 = 20260812;
/// 单机试验场的开局金币：一次给足，便于把技能/物品试个遍（**不**每轮补回）。
const SOLO_STARTING_GOLD: i32 = 9999;
/// 训练场总轮数：设得足够大 = **不终局**（到顶会进终结结算画面，训练场不想要）。
const SOLO_TOTAL_ROUNDS: u32 = 9999;
/// 靶子重选目标的周期（帧，60Hz → 2.5s）：防卡柱子、防“到了/没到”抖动。
const BOT_RETARGET_FRAMES: u32 = 150;
const SPARRING_CAST_INTERVAL: u32 = 45;
const SPARRING_INITIAL_STAGGER: u32 = 12;

/// 单机训练场（Solo / 主菜单占位）的 World + MatchState。
///
/// **必须由全部入口共用**（`App::new` 启动、菜单「单机试验场」、`reset_to_main_menu` 退回菜单）：
/// 曾经「退回主菜单」用 `MatchConfig::default()`（`starting_gold = 20`）重建，
/// 而菜单入口又直接复用它 → **退回菜单再进 Solo 时金币变成 30**（而不是 9999）。
///
/// `bots` = **靶子数量**（玩家恒为 0 号位）。训练场**不用 `sandbox`**：
/// 出界/岩浆、缩圈、回合结算全走**真实对战机制**（这样熔岩靴/出界机制才能实测）；
/// 仅额外加一条规则：**玩家阵亡 → 本轮结束**（见 `training_round_over`）。
fn solo_world_and_meta(bots: u8) -> (game_core::world::World, game_core::meta::MatchState) {
    let bots = bots.clamp(
        local_settings::TRAINING_BOTS_MIN,
        local_settings::TRAINING_BOTS_MAX,
    ) as u32;
    let w = game_core::world::World::new(1 + bots, SOLO_SEED); // player0=你，其余=靶子
    let cfg = game_core::meta::MatchConfig {
        starting_gold: SOLO_STARTING_GOLD,
        total_rounds: SOLO_TOTAL_ROUNDS,
        ..Default::default()
    };
    let m = game_core::meta::MatchState::new(cfg, &[0], 8);
    (w, m)
}

/// 训练场：把本地设置里的开关应用到 solo world（仅单机；不影响联机/快照）。
fn apply_training_settings(world: &mut game_core::world::World, s: &local_settings::LocalSettings) {
    if !s.training_lava {
        world.lava_damage_mult = Fix64::ZERO;
    }
    if !s.training_shrink {
        // configure_shrink 会再乘以 √存活人数。留足 Fix64 的范围给所有训练场人数。
        const TRAINING_NO_SHRINK_DELAY_SECS: f64 = 1.0e8;
        world.configure_shrink(TRAINING_NO_SHRINK_DELAY_SECS, 1.0e9);
    }
    if !s.training_obstacles {
        world.obstacles.clear();
    }
}

/// 训练场入口：先按默认生成，再应用岩浆/缩圈/障碍开关。
fn solo_world_and_meta_with_settings(
    bots: u8,
    s: &local_settings::LocalSettings,
) -> (game_core::world::World, game_core::meta::MatchState) {
    let (mut w, m) = solo_world_and_meta(bots);
    apply_training_settings(&mut w, s);
    (w, m)
}

/// 靶子下一个目标点（纯函数，便于单测）：
///
/// - `out_of_arena = true`（自身已到场地边缘外）→ 指回内圈（半径 `0.25*arena`）→ **会被推回场内**；
/// - 否则在内圈随机取点（半径 ≤ `0.8*arena`，直接取半径会让点偏中心，故乘一次随机数保均匀）。
fn bot_pick_target(arena: Fix64, out_of_arena: bool, rng: &mut Rng) -> Vec2 {
    let (max_frac, scale_by_rng) = if out_of_arena { (0.25, false) } else { (0.8, true) };
    let mut r = arena * Fix64::from_num(max_frac);
    if scale_by_rng {
        r *= rng.next_fix();
    }
    let a = rng.next_fix() * Fix64::from_num(std::f64::consts::TAU);
    Vec2::new(r * cos(a), r * sin(a))
}

fn training_bot_cast(
    bot: &game_core::player::Player,
    target: &game_core::player::Player,
    rng: &mut Rng,
) -> Option<(SkillId, Option<Vec2>)> {
    if !bot.alive || !target.alive || target.stealth() || bot.tied()
        || bot.silenced() || bot.caster.is_busy() || bot.pos == target.pos
    {
        return None;
    }
    let distance_squared = (target.pos - bot.pos).length_squared();
    let ready = |skill: SkillId| {
        bot.caster.cooldown_remaining(skill) <= Fix64::ZERO
            && !bot.tree_silenced(skill.tree())
            && game_core::skill::cast_max_distance(
                skill, bot.form_of(skill), bot.skill_level(skill), u32::from(bot.mastery[2]),
            ).is_none_or(|range| distance_squared <= range * range)
    };
    let skill = if ready(SkillId::S000) {
        SkillId::S000
    } else {
        let mut alternatives = [SkillId::S002, SkillId::S008].into_iter().filter(|&skill| ready(skill));
        let first = alternatives.next()?;
        match alternatives.next() {
            Some(second) if rng.next_fix() >= Fix64::from_num(0.5) => second,
            _ => first,
        }
    };
    Some((skill, Some(target.pos)))
}

/// 训练场本轮是否结束：正常回合结束，**或玩家（0 号位）已阵亡**。
///
/// 为什么要后者：FFA 下每人自成一队 → `round_over()` 实际要求“只剩 ≤1 人”。
/// 玩家死了但仍有 2 个以上靶子存活时，靶子之间不会打，本轮将永远不结束 → 卡着干等。
fn training_round_over(world_over: bool, is_solo: bool, self_alive: bool) -> bool {
    world_over || (is_solo && !self_alive)
}


/// Apply the existing round results to the supplied simulation and match state.
fn settle_round(world: &mut World, meta: &mut MatchState) {
    // 诊断（本轮加）：把“为何判定本局结束”的状态完整打出来。
    // 最近双机实测出现过“两人都还活着却进了购买页”→ 需要确认是 round_over 的哪个条件满足。
    logging::log(&format!(
        "[round] settle_round: mode={} round={} phase={:?} round_forced={} avatar={:?} kings={:?} players={:?}",
        world.mode,
        meta.round,
        meta.phase,
        world.round_forced,
        world.avatar,
        world.kings,
        world
            .players
            .iter()
            .map(|p| (p.id, p.alive, p.team, p.hp.to_num::<f32>().round() as i32, p.last_hit_by))
            .collect::<Vec<_>>()
    ));
    // 击杀结算（D6）：击杀分/金 + 连杀播报 + 死者连杀清零 + 助攻（伤害矩阵）。
    let kills = world.take_kills();
    for &(killer, victim) in &kills {
        let free_for_all = world.mode == 1 && meta.config.team_count == 1;
        let is_first = meta.credit_kill(killer, !free_for_all || !world.eliminated_before(killer, victim));
        // 化身模式专属奖励（098c `AI` nn==3）：
        //   杀死化身 → 凶手 +`lo` 金（`ed()` 默认 1）；化身杀人 → 化身 +1 金。
        if world.mode == 3 {
            if world.avatar == Some(victim) {
                meta.grant_gold(killer, AVATAR_KILL_REWARD);
            } else if world.avatar == Some(killer) {
                meta.grant_gold(killer, AVATAR_SLAY_REWARD);
            }
        }
        if is_first {
            eprintln!("[blood] 玩家{killer} 发出 First Blood!");
        }
        let victim_streak = meta.register_death(victim);
        if let Some(label) = game_core::meta::MatchState::streak_label(victim_streak) {
            eprintln!("[streak] 玩家{killer} 终结了玩家{victim}的 {victim_streak} 连杀（{label}）");
        }
        if let Some(a) = world.assist_damager_of(victim, killer) {
            meta.register_assists(victim, killer, &[a]);
        }
        // 化身模式（098c `AI` nn==3）：击杀**非化身**者，凶手 +1 金（literal +1）。
        if world.mode == 3 && world.avatar != Some(victim) {
            if let Some(pr) = meta.profiles.iter_mut().find(|p| p.player_id == killer) {
                pr.gold += 1;
            }
        }
    }
    // FFA environmental deaths have no killer entry, but still end the victim's streak.
    if world.mode == 1 && meta.config.team_count == 1 {
        for player in world.players.iter().filter(|player| !player.alive) {
            if !kills.iter().any(|&(_, victim)| victim == player.id) {
                meta.register_death(player.id);
            }
        }
    }
    // 每人本轮伤害上报（098c `Rn[i]`）——**所有模式**都要报：
    //   · `meta` 端会累计 `damage_this_round`，供回合结算的**伤害金**（设置 16 `po`：最高伤害者得金）
    //   · 化身模式（mode 3）额外把它折算成化身计分（098c L12055：`本轮伤害/20`）
    // 此前这里被 `mode == 3` 包住，导致**伤害金在其它模式永远不会触发**（真 bug，已修）。
    for p in 0..world.players.len() {
        let dmg = world.round_damage_of(p as u32);
        meta.register_damage_score(p as u32, dmg);
    }
    // 累计伤害（098c `Rn[12+i]`）：本轮伤害并入总伤害（须在 finish_round 清矩阵前）。
    for p in 0..world.players.len() {
        let dmg = world.round_damage_of(p as u32);
        if let Some(pr) = meta.profiles.iter_mut().find(|pr| pr.player_id == p as u32) {
            pr.total_damage += dmg;
        }
    }
    let placement = world.placement();
    // 轮胜利分（D6，B2 队伍化）：存活方全员各 +2（098c mo；全员死光=平局不发）。
    for winner in world.round_winners() {
        meta.register_round_win(winner);
    }
    meta.finish_round(placement);
}

// Team count 1 denotes a free-for-all in the match configuration.
fn uses_steam_ffa_boundary(steam_active: bool, world: &World, meta: &MatchState) -> bool {
    steam_active && world.mode == 1 && meta.config.team_count == 1
}

fn uses_steam_round_boundary(steam_active: bool, world: &World, meta: &MatchState) -> bool {
    steam_active && (world.mode == 5 || uses_steam_ffa_boundary(true, world, meta))
}

#[cfg(feature = "steam")]
fn is_steam_round_terminal_frame(world: &World, meta: &MatchState) -> bool {
    uses_steam_round_boundary(true, world, meta) && meta.phase == MatchPhase::Fighting && world.round_over()
}

#[cfg(feature = "steam")]
fn settle_steam_round_frame(world: &mut World, meta: &mut MatchState, seq: u64) -> bool {
    if !is_steam_round_terminal_frame(world, meta) {
        return false;
    }
    let round = meta.round;
    let event = if world.mode == 5 { "steam_last_survivor_settled" } else { "steam_ffa_settled" };
    settle_round(world, meta);
    logging::log(&format!(
        "[round] {event} round={round} terminal_seq={seq} phase={:?} world_hash={:016x} scores={:?} placement={:?}",
        meta.phase,
        game_core::world_ser::state_hash(world),
        meta.profiles.iter().map(|p| (p.player_id, p.score)).collect::<Vec<_>>(),
        meta.round_placements.last(),
    ));
    true
}

// Keep the v116 caller's mode and regen overrides explicit. The offline
// timeline gets both from the same committed settings as its MatchState.
#[cfg(feature = "steam")]
fn initial_steam_state(
    players: usize,
    seed: u64,
    mode: u8,
    regen: f64,
    cfg: MatchConfig,
) -> (World, MatchState) {
    let count = players.max(1) as u32;
    let mut world = World::new(count, seed);
    world.configure_mode(mode);
    world.configure_shrink(cfg.shrink_delay_secs, cfg.shrink_total_secs);
    world.configure_regen(regen);
    world.configure_mults(cfg.damage_mult, cfg.knockback_mult, cfg.lava_damage_mult);
    world.configure_terrain(cfg.pillar_mode, cfg.ice_mode);
    let meta = MatchState::new(cfg, &(0..count).collect::<Vec<_>>(), 8);
    (world, meta)
}

fn prepare_battle_world(world: &mut World, meta: &MatchState) {
    for (profile, player) in meta.profiles.iter().zip(&mut world.players) {
        player.apply_profile_sync(profile);
    }
    world.round_number = meta.round;
    world.reset_round();
}

#[cfg(feature = "steam")]
fn refresh_provisional_slots(roster: &[(u8, String, u64)], participants: &mut Vec<u64>, online: &mut Vec<u64>) {
    if !roster.is_empty() && !participants.iter().copied().eq(roster.iter().map(|(_, _, id)| *id)) {
        *participants = roster.iter().map(|(_, _, id)| *id).collect();
        online.clone_from(participants);
    }
}

#[cfg(feature = "steam")]
fn authority_inputs(count: usize, entries: net::proto::FrameData) -> Vec<PlayerInput> {
    let mut inputs = vec![PlayerInput::default(); count];
    for (slot, bytes) in entries {
        if let Some(input) = inputs.get_mut(usize::from(slot)) {
            *input = game_core::netcode::decode_player_input(&bytes).unwrap_or_default();
        }
    }
    inputs
}

#[cfg(feature = "steam")]
fn service_finished_steam_recovery<T: net::Transport>(
    phase: MatchPhase,
    host: Option<&mut net::lockstep::HostLockstep<T>>,
) {
    if let Some(host) = host.filter(|_| phase == MatchPhase::Finished) {
        // Serve cached frames and the settled snapshot while the results screen is open.
        host.poll(&mut vec![0; 256 * 1024]);
    }
}

/// 由房间设置（`match_cfg`，**唯一真值源**）派生「本局使用的 `MatchConfig`」。
///
/// 唯一额外派生：国王模式（`game_mode==4`）强制两队（098c `kX`）；其余字段原样沿用房间设置，
/// 不再从 `match_*` 标量逐项重建（那会丢掉未逐项搬运的字段，是 S1 的根因）。
#[cfg(feature = "steam")]
fn authored_match_cfg(
    cfg: &game_core::meta::MatchConfig,
    fallback_teams: u8,
) -> game_core::meta::MatchConfig {
    let mut c = cfg.clone();
    c.team_count = if c.game_mode == 4 {
        2
    } else if c.team_count >= 1 {
        c.team_count
    } else {
        fallback_teams.max(1)
    };
    c
}

/// Steam 房间列表：两次刷新（`request_lobby_list`）之间的最小间隔（秒）。
/// Steam 对大厅搜索接口有限速（Steam 官方建议每秒至多一次）；频繁触发会拿到空/陈旧结果（今实测 `1->0->1` 漂忽）。
#[cfg(feature = "steam")]
const LOBBY_REFRESH_COOLDOWN_SECS: f64 = 4.0;
/// Rich Presence：相同内容的最小重写间隔（秒）。内容变化时立即写，否则节流（Steam 对频繁 set 有限速）。
#[cfg(feature = "steam")]
const STEAM_PRESENCE_INTERVAL_SECS: f64 = 3.0;

/// 学习页里**系统固定占用**的字符（页签 `k/l`、数字选行）。
/// 技能键不再固定占用 `j`；若玩家把技能键改到 `k/l`/数字上，**学习页固定键会优先**
/// （选树会跳过该字符），因此绑定时会给出一条明确提醒（见 `keybinds_update`）。
/// 注：`b/n/m` 已不再是“固定键”，而是 **学习期动作的默认绑定**（形态切换 / 商店三类）；
/// 它们与技能键的重叠由 `learn_key_taken` 动态判断。
const LEARN_RESERVED: &[char] =
    &['k', 'l', '0', '1', '2', '3', '4', '5', '6', '7', '8', '9'];

/// 学习期字符 → 技能树（纯函数，供输入路由与单测共用）。
/// `K/L` 与数字是固定页签/选行键；`J` 已不再保留，可自由绑定为技能键。
fn learn_tree_for_letter(c: char, skill_keys: &[char; 8]) -> Option<game_core::skill::CastKey> {
    if LEARN_RESERVED.contains(&c) {
        return None;
    }
    game_core::skill::CastKey::ALL
        .into_iter()
        .find(|key| skill_keys.get(key.as_u32() as usize).copied() == Some(c))
}

/// 联网多局：学习阶段结束后、进入下一局前的“配置同步”阶段。
#[derive(Clone, Copy, Debug, PartialEq)]
enum NetCfgSync {
    /// 不处于同步（单机 / Fighting / Finished）。
    Idle,
    /// host：正在收齐各端配置（含自身），齐后广播 PlayerCfgAll 并完成。
    HostGather,
    /// client：已上传配置，正在等 host 广播 PlayerCfgAll。
    ClientWait,
    #[cfg(feature = "steam")]
    HostVerify(f64),
    #[cfg(feature = "steam")]
    ClientVerify(u64),
}

#[cfg(feature = "steam")]
#[derive(Default)]
struct ShopPauseTime {
    started: Option<f64>,
    elapsed: f64,
}

#[cfg(feature = "steam")]
impl ShopPauseTime {
    fn active_wait(&mut self, now: f64, since: f64, paused: bool) -> f64 {
        if paused {
            self.started.get_or_insert(now);
        } else if let Some(started) = self.started.take() {
            self.elapsed += now - started;
        }
        let ongoing = self.started.map_or(0.0, |started| now - started);
        (now - since - self.elapsed - ongoing).max(0.0)
    }
}

#[cfg(any(feature = "steam", test))]
fn shop_configs_match(meta: &MatchState, entries: &[(u8, Vec<u8>)]) -> bool {
    use game_core::progress::PlayerConfig;
    let mut seen = [false; 256];
    entries.len() == meta.profiles.len() && entries.iter().all(|(index, bytes)| {
        if std::mem::replace(&mut seen[usize::from(*index)], true) { return false; }
        let Some(profile) = meta.profiles.iter().find(|p| p.player_id == u32::from(*index)) else { return false; };
        PlayerConfig::decode(bytes).is_some_and(|cfg| cfg == PlayerConfig::from_profile(profile))
    })
}

#[cfg(any(feature = "steam", test))]
fn assign_steam_shop_teams(meta: &MatchState, entries: &mut [(u8, Vec<u8>)]) {
    for (slot, bytes) in entries {
        if let Some(profile) = meta.profiles.iter().find(|p| p.player_id == u32::from(*slot)) {
            if let Some(mut config) = game_core::progress::PlayerConfig::decode(bytes) {
                config.team = profile.team;
                *bytes = config.encode();
            }
        }
    }
}

/// 顶层应用状态（主菜单 / 各对战模式）。命令行可直通某模式，也可进主菜单选择。
#[derive(Clone, Copy, PartialEq, Debug)]
enum AppState {
    /// 主菜单：从三大入口选择。
    MainMenu,
    /// 单机技能试验场（无 AI，一个玩家自由测技能/数值）。
    Solo,
    /// 局域网：开房间（host，自身=player0）。
    LanHost { port: u16, total: u8 },
    /// 局域网：加入（client）。
    LanJoin { addr: std::net::SocketAddr },
    /// Steam：开厅作 host（自身=player0，其余由大厅成员按 SteamID 排序）。
    #[cfg(feature = "steam")]
    SteamHost { players: u8 },
    /// Steam：按 matchkey 自动加入 host 大厅（client）；`Some(lobby_id)` = 手动指定 host 打印的 LobbyId（fallback）。
    #[cfg(feature = "steam")]
    SteamJoin { lobby_id: Option<u64> },
}

/// 对局内 Esc 菜单的选项（EXIT_MENU_RECONNECT_PLAN.md E1；重连入口留给 E3）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum EscapeChoice {
    /// 继续游戏（关掉菜单）。
    Continue,
    /// R7b：暂停 / 恢复本局（联机；文案随当前状态切换）。
    TogglePause,
    /// 返回主菜单（离开本局）。
    LeaveMatch,
    /// 退出游戏。
    QuitGame,
}

/// 是否处于「对局内」（可打开 Esc 菜单）：排除主菜单；Steam 房间/就绪由更早的 `steam_in_lobby` 分支处理。
fn is_in_match(app: AppState) -> bool {
    match app {
        AppState::MainMenu => false,
        AppState::Solo | AppState::LanHost { .. } | AppState::LanJoin { .. } => true,
        #[cfg(feature = "steam")]
        AppState::SteamHost { .. } | AppState::SteamJoin { .. } => true,
    }
}

/// 退出菜单的选项（E1：继续/离开/退出；R7b 在联机对局中增暂停/恢复）。
/// `allow_pause` = 是否是支持暂停的联机对局（Steam）；单机/LAN 不显示该项。
fn escape_menu_items(allow_pause: bool) -> Vec<EscapeChoice> {
    let mut v = vec![EscapeChoice::Continue];
    if allow_pause {
        v.push(EscapeChoice::TogglePause);
    }
    v.push(EscapeChoice::LeaveMatch);
    v.push(EscapeChoice::QuitGame);
    v
}

/// 退出菜单选择的循环步进（纯函数，便于单测）。
fn next_escape_selection(cur: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    ((cur as isize + delta).rem_euclid(len as isize)) as usize
}

#[derive(Default)]
struct MatchMenuKeys {
    escape: bool,
    up: bool,
    down: bool,
    enter: bool,
}

#[derive(PartialEq, Eq)]
enum MatchInput {
    Gameplay,
    Overlay,
    LeftMatch,
}

impl MatchMenuKeys {
    // The Esc menu is drawn above migration. Only the uncovered migration
    // screen owns its direct Esc-to-leave shortcut.
    #[cfg(feature = "steam")]
    fn migration_input(&self, migrating: bool, menu_open: bool) -> Option<MatchInput> {
        (migrating && !menu_open).then_some(if self.escape {
            MatchInput::LeftMatch
        } else {
            MatchInput::Overlay
        })
    }

    fn press(&mut self, key: &winit::keyboard::Key) {
        use winit::keyboard::{Key, NamedKey};
        match key {
            Key::Named(NamedKey::Escape) => self.escape = true,
            Key::Named(NamedKey::ArrowUp) => self.up = true,
            Key::Named(NamedKey::ArrowDown) => self.down = true,
            Key::Named(NamedKey::Enter) => self.enter = true,
            Key::Character(text) if text == "\r" => self.enter = true,
            _ => {}
        }
    }
}

/// R7：暂停确认框的按键解析结果。
#[cfg_attr(not(feature = "steam"), allow(dead_code))]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum PauseConfirmKey {
    /// 忽略（本帧无相关按键）。
    Ignore,
    /// 取消确认框。
    Cancel,
    /// 确认（发出暂停/恢复请求）。
    Confirm,
}

/// R7：解析暂停确认框按键（纯函数，便于单测）。
/// `Esc` 或**再次按暂停键**=取消；回车/`=`=确认（`Esc` 优先级最高，确保“一键关掉最上层浮层”）。
#[cfg_attr(not(feature = "steam"), allow(dead_code))]
fn resolve_pause_confirm_key(esc: bool, pause_key: bool, confirm: bool) -> PauseConfirmKey {
    if esc || pause_key {
        PauseConfirmKey::Cancel
    } else if confirm {
        PauseConfirmKey::Confirm
    } else {
        PauseConfirmKey::Ignore
    }
}


/// `enter_steam_mode` / CLI 启动只发起操作（`start_*`）并记下类型，真正「进房」由 `update` 每帧
/// `run_callbacks` 后 `tick_lobby` 完成、再调用 `finish_enter_steam_mode` 落地（建 lockstep/世界/战绩）。
#[cfg(feature = "steam")]
enum SteamLobbyPending {
    /// 建房（host）。`players` = 请求的玩家总数（含 host），进房后据此建 HostLockstep。
    Host { players: u8, from_menu: bool },
    /// 指定房号时先查元数据，避免实际占用离线玩家的席位。自动匹配在搜索时过滤。
    Join { inspect: Option<(u64, std::time::Instant)> },
}

#[cfg(feature = "steam")]
impl SteamLobbyPending {
    fn join(sess: &mut net_steam::session::SteamSession, id: Option<u64>) -> std::io::Result<Self> {
        let Some(id) = id else {
            sess.start_find_and_join(STEAM_LOBBY_FIND_BEATS)?;
            return Ok(Self::Join { inspect: None });
        };
        // Ignore data already queued by a previous search or rejoin probe.
        sess.take_lobby_data_updates();
        if !sess.transport.request_lobby_data(id) {
            return Err(std::io::Error::other(i18n::t("无法确认房间状态，请刷新后重试").to_string()));
        }
        Ok(Self::Join { inspect: Some((id, std::time::Instant::now())) })
    }
}

/// 房间列表界面的鼠标动作（绘制时登记命中盒，`update` 里派发；与键盘动作同路径）。
#[cfg(feature = "steam")]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum LobbyListAction {
    /// 点击第 i 行：**仅选中**（不再直接加入；加入走 `Join` / 回车）。
    Row(usize),
    /// 点击「加入」按钮（同回车）：加入当前选中房间。
    Join,
    /// 刷新列表（同 `R`）。
    Refresh,
    /// 切换模式筛选（同 `F`）。
    Filter,
    /// 返回大厅主界面（同 `Q`）。
    Back,
    /// 大厅主界面：创建房间（同 `H`）。
    MenuCreate,
    /// 大厅主界面：加入房间（同 `J`）。
    MenuJoin,
    /// 大厅主界面：返回主菜单（同 `Q`）。
    MenuBack,
}

/// 创意工坊发布状态机（仅 `steam` 构建）。
#[cfg(feature = "steam")]
enum WorkshopPublish {
    /// 等待 `create_item` 回调返回物品 id。
    Creating {
        rx: std::sync::mpsc::Receiver<Result<(u64, bool), String>>,
        pack_id: String,
        content: std::path::PathBuf,
        title: String,
        description: String,
        tags: Vec<String>,
        preview: Option<std::path::PathBuf>,
        public: bool,
    },
    /// 上传中（轮询 `progress`）。
    Uploading {
        handle: net_steam::steamworks::UpdateWatchHandle,
        done: std::sync::mpsc::Receiver<Result<u64, String>>,
        pack_id: String,
        text: String,
    },
    /// 结束（成功/失败/需同意协议），保留文本供设置页显示。
    Finished(String),
}

/// 发布目标选择值：自动（音效包优先，否则 BGM 包）。
const PUBLISH_AUTO: &str = "auto";

/// 发布时是否附带创意工坊 tag（`Sound` / `Music`）。
///
/// **现为开启**：Steamworks 的 Workshop 标签配置可要求“至少一个 tag”；未带 tag 时
/// `SubmitItemUpdate` 会返回 `k_EResultInvalidParam`（“a parameter is invalid”）。
/// 前提：后台已在「立即可用项目标签」里定义 `Sound` / `Music`（字面一致）。
#[cfg(feature = "steam")]
const SEND_WORKSHOP_TAGS: bool = true;

/// 主菜单「设置」（本机音量/静音）界面的鼠标动作。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum SettingsAction {
    /// 点击第 i 行：选中并调整（音量行 +步进，静音行切换）。
    Row(usize),
    /// 点击底部「返回」。
    Back,
}

/// 「按键设置」子界面的鼠标动作。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum KeybindsAction {
    /// 点击第 i 个可绑动作（`BIND_ACTIONS` 下标）：选中；再点一次已选行则开始改键。
    Row(usize),
    /// 点击底部「返回」。
    Back,
}

/// 设置页反馈提示的显示帧数（≈3s @60fps）。
const SETTINGS_MSG_FRAMES: u64 = 180;

/// 「训练场设置」面板的鼠标动作。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum TrainingAction {
    /// 点击第 i 行（0=靶子数量，1=靶子移动）。
    Row(usize),
    /// 点击「开始训练」。
    Start,
    /// 点击底部「返回」。
    Back,
}

/// 训练场设置面板的行数（靶子数量 / 靶子移动）。
const TRAINING_ROWS: usize = 5;

/// 主菜单卡片数（单机 / 局域网 / Steam / 设置）。
const MENU_COUNT: usize = 4;

/// 设置界面行：`(行类型, 标签 key)`。标签为中文原文，绘制时过 [`i18n::t`]。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum SetRow {
    Master,
    Sfx,
    SfxPack,
    Music,
    MusicPack,
    IconPack,
    Workshop,
    PublishTarget,
    PublishPack,
    PublishReuse,
    PublishVisibility,
    PublishIconTarget,
    PublishIconPack,
    OpenAudioDir,
    OpenIconDir,
    Audition,
    AuditionBgm,
    GenerateExample,
    Keybinds,
    Mute,
    Lang,
    CamPanSpeed,
    Resolution,
    Fullscreen,
    EdgeScroll,
    RejoinWindow,
    RecordReplay,
    RecordReplayChat,
    RememberRoomRules,
}

impl SetRow {
    fn is_action(self) -> bool {
        matches!(self, Self::Workshop | Self::PublishPack | Self::PublishIconPack
            | Self::OpenAudioDir | Self::OpenIconDir | Self::Audition
            | Self::AuditionBgm | Self::GenerateExample | Self::Keybinds)
    }
}

const SETTINGS_ROWS: [(SetRow, &str); 29] = [
    (SetRow::Master, "主音量"),
    (SetRow::Sfx, "音效音量"),
    (SetRow::SfxPack, "音效包"),
    (SetRow::Music, "音乐音量"),
    (SetRow::MusicPack, "BGM 包"),
    (SetRow::IconPack, "图标包"),
    (SetRow::Workshop, "创意工坊物品"),
    (SetRow::PublishTarget, "要发布的包"),
    (SetRow::PublishPack, "发布本地包"),
    (SetRow::PublishReuse, "发布时复用物品 id"),
    (SetRow::PublishVisibility, "发布可见性"),
    (SetRow::PublishIconTarget, "要发布的图标包"),
    (SetRow::PublishIconPack, "发布本地图标包"),
    (SetRow::OpenAudioDir, "打开音频包目录"),
    (SetRow::OpenIconDir, "打开图标包目录"),
    (SetRow::Audition, "试听当前音效包"),
    (SetRow::AuditionBgm, "试听 BGM 场景"),
    (SetRow::GenerateExample, "生成示例包"),
    (SetRow::Keybinds, "按键设置"),
    (SetRow::Mute, "静音"),
    (SetRow::Lang, "语言"),
    (SetRow::CamPanSpeed, "相机平移速度"),
    (SetRow::Resolution, "分辨率"),
    (SetRow::Fullscreen, "全屏模式"),
    (SetRow::EdgeScroll, "边缘滚屏"),
    (SetRow::RememberRoomRules, "记住我的建房规则"),
    (SetRow::RejoinWindow, "归队会话时长"),
    (SetRow::RecordReplay, "录制对局"),
    (SetRow::RecordReplayChat, "录制对战聊天"),
];

/// 设置界面一屏可见行数（超出则滚动；行高 = 内容带 / 可见行数）。
const SETTINGS_VISIBLE: usize = 12;

/// 让 `row` 落在 `[scroll, scroll+visible)` 内，返回新的 scroll（纯函数，便于单测）。
fn scroll_to_show(row: usize, scroll: usize, visible: usize, len: usize) -> usize {
    let visible = visible.max(1);
    let out = if row < scroll {
        row
    } else if row >= scroll + visible {
        (row + 1).saturating_sub(visible)
    } else {
        scroll
    };
    out.min(len.saturating_sub(visible))
}

/// 用系统文件管理器打开目录（跨平台；失败静默）。
#[cfg(target_os = "windows")]
fn open_in_file_manager(path: &std::path::Path) {
    let _ = std::process::Command::new("explorer").arg(path).spawn();
}

/// 用系统文件管理器打开目录（macOS）。
#[cfg(target_os = "macos")]
fn open_in_file_manager(path: &std::path::Path) {
    let _ = std::process::Command::new("open").arg(path).spawn();
}

/// 用系统文件管理器打开目录（其他 Unix）。
#[cfg(all(unix, not(target_os = "macos")))]
fn open_in_file_manager(path: &std::path::Path) {
    let _ = std::process::Command::new("xdg-open").arg(path).spawn();
}

/// BGM 场景的中文标签 key（供 i18n）。
fn music_scene_label(s: audio_pack::MusicScene) -> &'static str {
    use audio_pack::MusicScene::*;
    match s {
        Menu => "菜单",
        Lobby => "大厅",
        Battle => "对局",
        Result => "结算",
    }
}

/// 工坊物品状态文本（纯函数，便于单测）。非 Steam 构建下暂未使用。
#[cfg_attr(not(feature = "steam"), allow(dead_code))]
fn workshop_state_text(
    installed: bool,
    needs_update: bool,
    downloading: bool,
    downloaded: u64,
    total: u64,
) -> String {
    if downloading {
        let pct = if total > 0 { downloaded * 100 / total } else { 0 };
        i18n::tf("下载中 {pct}%", &[("pct", pct.to_string())])
    } else if needs_update {
        i18n::t("需更新（回车下载）").to_string()
    } else if installed {
        i18n::t("已就绪").to_string()
    } else {
        i18n::t("已订阅（等待下载）").to_string()
    }
}

/// 房间设置编辑器（建房 / 房内 `O`）的鼠标动作。
#[cfg(feature = "steam")]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum RoomCfgAction {
    /// 点击分组页签。
    Group(settings_ui::Group),
    /// 点击第 `i` 行：选中并激活（等同该行的回车/T 操作）。
    Row(usize),
    /// 保存并关闭（房内：发布设置；同 `O`）。
    Save,
    /// 不保存并关闭（房内：回滚到打开时的快照；同 `Esc`）。
    Discard,
    /// 建房模式下确认建房（同裸回车）。
    Build,
    /// 建房模式下取消建房（同 `Esc`）。
    Cancel,
}

/// 文本输入焦点（`InputMode::TextInput` 的具体字段）。
///
/// **这是 IME 提交的唯一去处**：`on_text_input` 由 `text_focus()` 决定写入哪个缓冲，
/// 因此中文输入法确认提交的文本能进任意文本框（此前只覆盖部分界面，设置编辑器完全收不到）。
/// 同时，处于文本态时各界的字母快捷键被屏蔽（避免打字被快捷键抢走）。
#[cfg(feature = "steam")]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum TextField {
    /// 房间设置编辑器（`O`）：当前行的自定义输入（房名/备注/数值）。
    CfgCustom,
    Chat,
}

/// 文本字段长度上限（字符数，不是字节——中文一个字算 1）。
#[cfg(feature = "steam")]
const TEXT_FIELD_MAX_CHARS: usize = 40;

#[cfg(feature = "steam")]
fn append_room_keys(
    buf: &mut String,
    keyboard: &ggez::input::keyboard::KeyboardContext,
    is_text_row: bool,
) {
    use winit::keyboard::{Key, NamedKey};
    let charset = if is_text_row {
        " abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789.(),;:!?'\"-_#@%&*+=/"
    } else {
        "0123456789.-"
    };
    for c in charset.chars() {
        // Match text exactly. A case-insensitive shortcut check would insert both y and Y.
        let mut bytes = [0; 4];
        let text: &str = c.encode_utf8(&mut bytes);
        let pressed = keyboard.is_logical_key_just_pressed(&Key::Character(text.into()))
            || (c == ' ' && keyboard.is_logical_key_just_pressed(&Key::Named(NamedKey::Space)));
        if pressed && buf.chars().count() < TEXT_FIELD_MAX_CHARS {
            buf.push(c);
        }
    }
}

/// 把 IME 提交的文本并入缓冲：剔除控制字符、按**字符数**限长（中文一字算 1）。
/// 抽成纯函数便于单测（多字提交/控制字符/限长）。
#[cfg(feature = "steam")]
fn append_text_limited(buf: &mut String, text: &str, max_chars: usize) {
    for ch in text.chars().filter(|c| !c.is_control()) {
        if buf.chars().count() >= max_chars {
            break;
        }
        buf.push(ch);
    }
}

// ---------- 主菜单卡片布局（绘制与点击命中共用同一份几何） ----------
//
// ⚠ 卡片矩形曾在 `draw_menu`（绘制）与 `update`（点击命中）各写一份且常量不同步，
// 调整开屏布局后「点到的卡片」与「看到的卡片」对不上。统一由此处提供。

/// 主菜单卡片高度。
const MAIN_MENU_CARD_H: f32 = 84.0;
/// 主菜单第一张卡片的顶部 y。
const MAIN_MENU_CARD_Y0: f32 = 168.0;
/// 主菜单卡片间距。
const MAIN_MENU_CARD_GAP: f32 = 16.0;

/// 主菜单卡片宽度（随设计宽度缩放，上限 560）。
fn main_menu_card_w(sw: f32) -> f32 {
    (sw * 0.62).min(560.0)
}

/// 主菜单第 `i` 张卡片的矩形（**绘制与命中盒必须共用此函数**）。
fn main_menu_card_rect(sw: f32, i: usize) -> graphics::Rect {
    let card_w = main_menu_card_w(sw);
    let x = sw / 2.0 - card_w / 2.0;
    let y = MAIN_MENU_CARD_Y0 + i as f32 * (MAIN_MENU_CARD_H + MAIN_MENU_CARD_GAP);
    graphics::Rect::new(x, y, card_w, MAIN_MENU_CARD_H)
}

/// 对局内 Esc 菜单的面板矩形（**绘制与鼠标命中必须共用**）。
fn escape_menu_panel(sw: f32, sh: f32) -> graphics::Rect {
    layout::centered_panel(sw, sh, 0.44, 0.52)
}

/// 对局内 Esc 菜单各行的矩形（**绘制与鼠标命中必须共用**）。
fn escape_menu_rows(sw: f32, sh: f32, allow_pause: bool) -> Vec<graphics::Rect> {
    let panel = escape_menu_panel(sw, sh);
    let content = graphics::Rect::new(panel.x + 24.0, panel.y + 58.0, panel.w - 48.0, panel.h - 100.0);
    let n = escape_menu_items(allow_pause).len();
    (0..n).map(|i| layout::row_in(content, i, n)).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AimMode {
    Immediate,
    Queued,
}

#[derive(Default)]
struct SkillAim(Option<(SkillId, AimMode)>);

impl SkillAim {
    fn select(&mut self, skill: SkillId, shift: bool) {
        self.0 = Some((skill, if shift { AimMode::Queued } else { AimMode::Immediate }));
    }

    fn cancel(&mut self) {
        self.0 = None;
    }

    fn take(&mut self) -> Option<(SkillId, AimMode)> {
        self.0.take()
    }
}

// Windows IME can replace the logical key with Process while preserving
// its scan code. Use the fallback only for shortcuts outside text editing.
fn ime_shortcut_binding(
    logical: &winit::keyboard::Key,
    physical: winit::keyboard::PhysicalKey,
) -> Option<char> {
    use winit::keyboard::{Key, KeyCode::*, NamedKey, PhysicalKey};
    if *logical != Key::Named(NamedKey::Process) {
        return None;
    }
    let PhysicalKey::Code(code) = physical else { return None };
    let keys = [
        KeyA, KeyB, KeyC, KeyD, KeyE, KeyF, KeyG, KeyH, KeyI, KeyJ, KeyK, KeyL, KeyM,
        KeyN, KeyO, KeyP, KeyQ, KeyR, KeyS, KeyT, KeyU, KeyV, KeyW, KeyX, KeyY, KeyZ,
        Digit0, Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9,
        Equal, Minus, BracketLeft, BracketRight, Semicolon, Quote, Comma, Period, Slash,
    ];
    let index = keys.iter().position(|&key| key == code)?;
    Some(char::from(b"abcdefghijklmnopqrstuvwxyz0123456789=-[];',./"[index]))
}

#[derive(Default)]
struct ImeShortcutInput {
    presses: Vec<char>,
    stop: Option<(char, winit::keyboard::PhysicalKey)>,
}

impl ImeShortcutInput {
    fn press(&mut self, binding: char, physical: winit::keyboard::PhysicalKey, stop: local_settings::BindKey) {
        if !self.presses.contains(&binding) {
            self.presses.push(binding);
        }
        if stop == local_settings::BindKey::Char(binding) {
            self.stop = Some((binding, physical));
        }
    }

    fn stop_pressed(&self, stop: local_settings::BindKey) -> bool {
        match stop {
            local_settings::BindKey::Char(binding) => {
                self.presses.contains(&binding) || self.stop.is_some_and(|(held, _)| held == binding)
            }
            _ => false,
        }
    }

    fn release(&mut self, physical: winit::keyboard::PhysicalKey) {
        if self.stop.is_some_and(|(_, held)| held == physical) {
            self.stop = None;
        }
    }
}

struct Game {
    /// 当前小局的战斗世界
    world: World,
    /// 多局 meta 状态（经济/升级/周期）
    meta: MatchState,
    /// 本机设置（音量/静音/语言）：纯本地，不进同步/快照。
    local_settings: local_settings::LocalSettings,
    /// 本机设置存储路径（启动读、改动写回）。
    local_settings_path: std::path::PathBuf,
    /// Steam 报告的游戏语言（Steam 未初始化/读取失败时为 `None`）。
    /// 只用于 `LangPref::Auto` 的解析；不持久化。
    steam_lang: Option<i18n::Lang>,
    /// `--lang` 命令行覆盖（仅本次启动生效，不写回 `settings.txt`；
    /// 玩家在设置界面改语言时清除覆盖并持久化）。
    lang_override: Option<i18n::LangPref>,
    /// 音效播放（缺素材/无声卡静默降级）。
    audio: audio::AudioBank,
    /// 已发现的音频包（本地 + 创意工坊目录；启动与改包时重扫）。
    audio_packs: Vec<audio_pack::Pack>,
    /// 已发现的图标包（本地 + 创意工坊目录；启动与改设置时重扫）。
    icon_packs: Vec<icon_pack::IconPack>,
    /// 图标图像缓存（当前选择的图标包；`none` = 纯文字）。
    icon_bank: icons::IconBank,
    /// 待重载音频（改包后置位，`update` 里带 `ctx` 重载）。
    pending_audio_reload: bool,
    /// 待应用显示设置（改分辨率/全屏后置位，`update` 里带 `ctx` 应用）。
    pending_display_apply: bool,
    /// 创意工坊订阅状态缓存（`(已订阅, 已就绪)`；`None` = Steam 不可用）。打开设置时刷新。
    workshop_counts: Option<(usize, usize)>,
    /// 设置页「试听 BGM 场景」的临时场景覆盖（`None` = 跟随游戏状态）；关设置时清除。
    audition_scene: Option<audio_pack::MusicScene>,
    /// 设置页内是否打开「按键设置」子界面。
    keybinds_open: bool,
    /// 按键设置选中槽。
    keybinds_sel: usize,
    /// 是否处于“按新键”捕获态。
    keybinds_capture: bool,
    /// 按键设置提示（已改 / 冲突 / 无效）。
    keybinds_msg: String,
    /// 键位/显示偏好是否已从 Steam Cloud 同步过一次。
    #[cfg_attr(not(feature = "steam"), allow(dead_code))]
    cloud_settings_synced: bool,
    /// 设置页内是否打开「创意工坊物品」一屏概览。
    workshop_open: bool,
    /// 概览选中行。
    workshop_sel: usize,
    /// 已订阅工坊物品状态快照（仅 Steam 构建）。
    #[cfg(feature = "steam")]
    workshop_items: Vec<net_steam::WorkshopItemInfo>,
    /// 创意工坊发布状态（仅 Steam 构建）。
    #[cfg(feature = "steam")]
    workshop_publish: Option<WorkshopPublish>,
    /// 本机设置界面是否打开（主菜单 4 号入口）。
    settings_open: bool,
    /// 设置界面当前选中行。
    settings_row: usize,
    /// 设置界面滚动偏移（顶部可见行号）。
    settings_scroll: usize,
    /// 设置界面鼠标命中盒。
    settings_hitboxes: ui::HitRegistry<SettingsAction>,
    /// 「按键设置」子界面的可点区域（鼠标支持）。
    keybinds_hitboxes: ui::HitRegistry<KeybindsAction>,
    /// 玩家本人待发送的移动目标（右键设置；成功发给 World 后由 World 保留）
    player_target: Option<Vec2>,
    /// 世界是否已接受当前 `player_target`（本机角色的 `move_target` 曾等于它）。
    /// 用于「到位即清除」：只有世界先接受、后来又清掉（到达/被定身/停止）时，本端才停止重发，
    /// 避免「刚下达目标、世界尚未应用（尤其 client 有 RTT）」时被误清而丢指令。
    player_target_accepted: bool,
    /// 待发送的施法命令（左键确认后产生，直到世界进入前摇才清）
    pending_cast: Option<(SkillId, Option<Vec2>)>,
    /// 本机角色上一帧是否处于施法中（`note_self_cast` 用：检测"刚进入施法"的边沿来清移动目标）。
    self_was_busy: bool,
    /// 当前等左键确认的点目标技能（技能键按下后稳定保持，直到左键确认/右键/S 取消）
    skill_aim: SkillAim,
    /// shift 键按住时压入的待执行指令队列（每帧把队首注入 PlayerInput.queued）
    queued_cmds: std::collections::VecDeque<game_core::player::Cmd>,
    /// 本帧是否要给 World 下发"清空命令队列"信号（S / 普通即时操作打断）
    pending_clear_signal: bool,
    /// 本帧是否要给 World 下发"停止移动"信号（S 停手）
    pending_stop_signal: bool,
    /// 本帧是否有新的点地指令（S012B 凤凰转向；右键时置 true，下一帧取走）。
    pending_phoenix_order: bool,
    /// 学习阶段当前选中的键（用于从该键的树里选技能/升级）
    learn_tree_key: Option<game_core::skill::CastKey>,
    /// 学习阶段当前选中的技能下标（树内第 i 个）；点击技能名称=选中查看详情，不直接购买。
    learn_skill_index: Option<usize>,
    /// 商店页当前选中项（ItemId；None=未选）。单击只选中看详情，`=`/回车 才购买/卖出。
    learn_shop_sel: Option<game_core::item::ItemId>,
    shop_trade_frame: Option<u64>,
    /// 成长页当前选中（0..3=精通类；None=未选）。单击只选中，`=`/回车 才购买。
    /// （技能上限突破已移到「技能」页详情的乔丹之石按钮，不再占成长页的一行。）
    learn_growth_sel: Option<usize>,
    /// 学习界面分页（U0）：0=技能详情 1=商店 2=成长；技能详情不是页签，
    /// 由技能键 / 左栏技能槽进入；数字键只在当前页生效。
    learn_page: u8,
    /// 商店页当前选中大类（§3）：0=机动 1=防御续航 2=攻击特殊（B/N/M 切换）。
    shop_category: u8,
    /// 商店页右栏滚动偏移（§3）：防御续航类 13 项会超屏，用滚轮/↑↓ 滚动。
    shop_scroll: usize,
    /// 学习界面鼠标命中盒（U2）：绘制时写入，update 里左键命中派发（1 帧延迟可忽略）。
    /// 学习界面命中登记（U3：泛型原语 `ui::HitRegistry`，替代裸 `Vec<(Rect, Action)>`）。
    learn_hitboxes: ui::HitRegistry<LearnAction>,
    /// 房间列表界面鼠标命中盒（U1）：绘制时写入，`update` 里左键派发（与键盘同路径）。
    #[cfg(feature = "steam")]
    lobby_hitboxes: ui::HitRegistry<LobbyListAction>,
    /// 房间设置编辑器的鼠标命中盒（绘制时登记，输入时派发）。
    #[cfg(feature = "steam")]
    room_cfg_hitboxes: ui::HitRegistry<RoomCfgAction>,
    /// 只有房主有未发布草稿，查看设置不保存旧规则。
    #[cfg(feature = "steam")]
    room_edits: steam::room_edit::RoomEdits,
    /// 机器人的当前目标点
    bot_targets: Vec<Option<Vec2>>,
    /// 机器人的确定性随机源
    bot_rngs: Vec<Rng>,
    /// 靶子重选目标的倒计时（帧）；与 `bot_targets` 同长。
    bot_retarget: Vec<u32>,
    /// 训练场陪练的最短出招间隔和初次错峰，单位为模拟帧。
    bot_cast_wait: Vec<u32>,
    /// 「训练场设置」面板是否打开（主菜单「单机试验场」先经过它）。
    training_open: bool,
    /// 训练场设置面板当前选中行。
    training_row: usize,
    /// 设置页底部一闪而过的反馈（demo 拦截提示等）。
    settings_msg: String,
    /// 上述提示的过期帧号（`frame` 超过它就不再画）。
    settings_msg_until: u64,
    /// 训练场设置面板鼠标命中盒。
    training_hitboxes: ui::HitRegistry<TrainingAction>,
    /// 累计未消费的模拟时间
    accumulator: f64,
    /// 每帧递增的帧计数（用于 IME 去重，见 `last_ime_commit_frame`）。
    frame: u64,
    /// IME 去重：最近一次 `Ime::Commit` 提交的帧（置为当时 `frame+1`，即 `just(c)` 将要运行的下一帧）。
    /// `just(c)` ASCII 白名单在该帧跳过，避免同一物理键重复插入（C8，需真机验证）。
    last_ime_commit_frame: u64,
    /// 诊断（本轮加）：上一帧推进的墙钟时刻（秒）；用于打印模拟帧间隔异常（卡顿来源定位）。
    last_step_wall: f64,
    /// 诊断：上一次“不推帧”的原因（`plain`/`paused`/`migrating`/`cfg-sync`/`rejoin`/`takeover`/`gather`）。
    /// 供 `[jit] … sim gap` 标注原因——否则每次排查都要人肉对齐暂停/轮次/迁移三类来源（本轮教训）。
    /// 只在 Steam 分支赋值/读取（LAN 路径暂无此需求），故按 feature 门控，避免非 steam 构建报 dead_code。
    #[cfg(feature = "steam")]
    jit_stall_reason: &'static str,
    /// 诊断：host 产帧间隔统计窗口（每 5s 汇总一行）。
    #[cfg(feature = "steam")]
    host_emit_stats: IntervalStats,
    /// 诊断：client 推进帧间隔统计窗口。
    #[cfg(feature = "steam")]
    client_frame_stats: IntervalStats,
    /// 诊断：client 上行输入间隔统计窗口。
    #[cfg(feature = "steam")]
    client_input_stats: IntervalStats,
    /// 诊断：client 已收未推进帧数的窗口内峰值（区分“帧未到”与“本地落后”）。
    #[cfg(feature = "steam")]
    client_pending_max: usize,
    /// 诊断：client 上次上行输入的墙钟（秒）。
    #[cfg(feature = "steam")]
    last_input_send_wall: f64,
    /// IME 预编辑（拼音组合）进行中：为真时屏蔽 ASCII 白名单手工插入，
    /// 否则组合期间的物理键会被当成普通字母直接拼进去（与提交的中文重复/乱码）。
    ime_composing: bool,
    ime_shortcuts: ImeShortcutInput,
    /// 表现层（纯客户端）：伤害/治疗飘字。
    float_texts: Vec<FloatText>,
    /// 表现层（纯客户端）：命中闪光/火花等世界层特效。
    fx: fx::FxSystem,
    /// 表现层（纯客户端）：首杀/连杀等顶部横幅。
    banners: Vec<Banner>,
    /// 表现层采样：上一帧各玩家 hp（索引 = player id）。
    present_prev_hp: Vec<f32>,
    /// 持续伤害（DoT）飘字累加：每帧血量差低于阈值（1.0）时先攒着，攒够再飘一次。
    /// 否则引力场/力场这类每帧只掉 0.005 的小额伤害永远不显示。
    present_dmg_accum: Vec<f32>,
    /// 表现层采样：上一帧各玩家存活（推死亡/击杀）。
    present_prev_alive: Vec<bool>,
    /// 表现层采样：上一帧轮号（变 = 新一局 → 清表现并重新采样）。
    present_round: u32,
    /// 表现层：本场是否已播报 First Blood。
    present_first_blood: bool,
    /// 表现层：本场各玩家**当前连杀**（击杀 +1、阵亡清零）。
    present_streak: Vec<u32>,
    /// 表现层音效：命中音最小间隔（避免 DoT / 多目标同帧刷屏）。
    present_hit_cooldown: f32,
    /// P4-1 技能就绪脉冲：各槽（`CastKey::ALL` 下标）剩余高亮秒数。
    present_ready_pulse: [f32; 8],
    /// P4-1 就绪边沿检测：上一帧各槽是否就绪。
    present_slot_ready: [bool; 8],
    /// P4-1 就绪边沿检测：上一帧各槽绑定技能 id（换绑不触发脉冲）。
    present_slot_bound: [Option<u32>; 8],
    /// P4-2 施法条：本机当前前摇的（技能 id, 总时长秒）。
    present_cast: Option<(u32, f32)>,
    /// 表现层音效：本场是否已播终局音效。
    present_result_played: bool,
    /// 表现层音效：本场是否已播「开局」（098c `Vo` GameFound，首局开始时）。
    present_match_started: bool,
    /// 表现层：本场累计表现时钟（秒），用于多重击杀窗口判定。
    present_clock: f32,
    /// 表现层：各玩家上次击杀时刻（098c `Cn`；窗口 = `Wn` = 9s）。
    present_last_kill_at: Vec<f32>,
    /// 表现层：各玩家窗口内连续击杀数（098c `dn[VI+$C]`）。
    present_multikill: Vec<u32>,
    /// 表现层：各玩家上一帧是否在出界（危险）区，用于 Last Second Save 判定。
    present_prev_oob: Vec<bool>,
    /// P5: bitmask of shrink-warning thresholds already played (bit0=5s, bit1=3s, bit2=1s).
    present_shrink_warn_mask: u8,
    /// P5: minimum interval between own out-of-bounds warning sounds (seconds).
    present_oob_warn_cooldown: f32,
    /// P5/training: max single-frame damage dealt by self this round.
    present_max_hit: f32,
    /// 表现层：屏幕右上角的击杀信息流（最近几条，数秒后淡出）。
    kill_feed: Vec<KillFeedEntry>,
    /// 渲染插值：上一 sim 步的各玩家位置（索引 = player id）。绘制时在 `prev → cur` 间按 alpha 插值，
    /// 消除帧到达抖动带来的画面跳动（纯渲染，不进快照）。
    prev_player_pos: Vec<Vec2>,
    /// 世界坐标 → 屏幕坐标的缩放
    scale: f32,
    /// 相机偏移（世界原点 (0,0) 在屏幕上的位置）：每帧由 `cam` 推算，绘制时世界点 = world*scale + offset。
    offset: Point2<f32>,
    /// 相机中心（屏幕中心所对应的世界坐标）；平移方向键/中键拖拽改它，缩放自适应。
    cam: Point2<f32>,
    /// 中键拖拽平移时的上一帧鼠标位置（`None` = 未拖拽）。
    pan_drag: Option<Point2<f32>>,
    /// 镜头跟随自身开关（`2` 切换；手动平移/回中心解除，缩放不解除）。
    cam_follow: bool,
    /// 用户缩放倍数（1.0 = 基准缩放；滚轮调整，持久化；窗口 resize 不影响）。
    zoom: f32,
    /// 本帧累积的滚轮增量（对战阶段用于光标锚点缩放），`update_camera` 消费后清零。
    wheel: f32,
    /// 联网模式：加入 host 后用于每帧收发/喂 World；`None` = 单机（含本地 AI 机器人）。
    net_link: Option<netlink::NetLinkUdp>,
    /// 局域网模式：本机在对局中的玩家序号（握手分配）。`net_link` 被 `mem::take` 临时置 None 时用它，
    /// 避免 `self_index` 回落到 `PLAYER_ID=0`、导致配置同步上报错 profile（同 steam_active 的用意）。
    lan_my_index: u8,
    /// Steam 联机：host 端帧同步（feature=steam）。
    #[cfg(feature = "steam")]
    steam_host_ls: Option<net::lockstep::HostLockstep<net_steam::SteamTransport>>,
    #[cfg(feature = "unified-ffa")]
    unified_gate: steam::timeline::gui::Gate,
    #[cfg(feature = "unified-ffa")]
    unified: Option<steam::timeline::gui::Running>,
    #[cfg(feature = "unified-ffa")]
    unified_away: Option<steam::timeline::gui::Away>,
    /// Steam 联机：client 端帧同步（feature=steam）。
    #[cfg(feature = "steam")]
    steam_cli_ls: Option<net::lockstep::ClientLockstep<net_steam::SteamTransport>>,
    /// Steam 联机：本机在大厅里的玩家槽位（`self_index` 用）。
    #[cfg(feature = "steam")]
    steam_my_index: u8,
    /// Steam 联机：是否处于 Steam 对局（进入房间即 true，回主菜单 false）。
    /// 用于 `self_index`/`steam_active` 判断——**不能**依赖 `steam_cli_ls`/`steam_host_ls`
    ///（它们会被 `mem::take` 临时置 None，导致取 `PLAYER_ID=0`、配置上报用错 profile）。
    #[cfg(feature = "steam")]
    steam_active: bool,
    /// Steam 联机：本机 SteamID（重连时作稳定身份发给 host 找回槽位）。
    #[cfg(feature = "steam")]
    steam_my_id: u64,
    /// Steam（client）：连续未收到权威帧的 tick 数（Steam 战斗端掉线探测；对齐局域网 stale_ticks）。
    #[cfg(feature = "steam")]
    steam_cli_stale_ticks: u64,
    /// 学习期：上次已上报 host 的本机配置（`PlayerConfig` 字节）。变则重发，避免崩溃/掉线时丢购买。
    #[cfg_attr(not(feature = "steam"), allow(dead_code))]
    steam_last_sent_cfg: Vec<u8>,
    /// Steam：本局参与玩家的稳定身份（SteamID）按 new index 排列（host 广播 `Participants` 后保存，**原始、不变**）。
    /// world index → SteamID 的映射：对局开始时确定，迁移时据此定位本端 world index 与掉线 host 的 index。
    #[cfg(feature = "steam")]
    steam_participants: Vec<u64>,
    /// Steam：当前**在线**参与玩家 SteamID 集（初始 = steam_participants；每次迁移排除掉线 host，并随 Takeover 同步）。
    /// 用于选举新 host（排除已掉线的 host，避免把已掉线的旧 host 再选出）。
    #[cfg(feature = "steam")]
    steam_online: Vec<u64>,
    /// Steam（client）：是否正处于「主机迁移」流程中（host 掉线 → 选举/接管/重定向）。
    #[cfg(feature = "steam")]
    steam_migrating: bool,
    /// Steam（client）：迁移流程累计 tick（探测 host 存活 / 等待 Takeover）。
    #[cfg(feature = "steam")]
    steam_migrate_ticks: u64,
    /// Steam（client）：选举出的新 host SteamID（0 = 尚未决定）。
    #[cfg(feature = "steam")]
    steam_new_host_id: u64,
    #[cfg(feature = "steam")]
    steam_migration_origin: Option<steam::SteamMigrationOrigin>,
    /// Steam（host）：接管后是否仍在「持续广播 Takeover」（直到首个在线 client 连上、产出首帧才停）。
    /// 避免晚进入迁移的 client 错过单次 Takeover 广播。
    #[cfg(feature = "steam")]
    steam_host_broadcasting_takeover: bool,
    /// Steam：全体就绪后的倒计时（秒）。
    #[cfg(feature = "steam")]
    steam_countdown: f32,
    /// Steam：是否仍在「房间/就绪」阶段（进配置菜单前）。
    #[cfg(feature = "steam")]
    steam_in_lobby: bool,
    /// Steam：本机是否已就绪（按 o toggle，可撤销）。
    #[cfg(feature = "steam")]
    steam_local_ready: bool,
    /// Steam：房间成员名单（槽位, 昵称, SteamID）。host 每 ~0.5s 经 `steam_refresh_roster` 刷新（显示新进成员），
    /// client 加入时构建；房间就绪界面按此列出成员。
    #[cfg(feature = "steam")]
    steam_roster: Vec<(u8, String, u64)>,
    /// Steam：本机最近一次收到的 host 房间「就绪状态快照」（多人一致界面；client 侧显示各成员就绪用）。
    #[cfg(feature = "steam")]
    steam_roster_ready: Vec<(u8, bool)>,
    /// Steam（client）：最近一次 host 广播快照是否为「全员就绪」。**持久记录**：
    /// 只在收到新快照时更新，避免“本帧恰好没收到广播”就回退 false 导致界面在“按 U 就绪/倒计时”间闪烁。
    #[cfg(feature = "steam")]
    steam_roster_all_ready: bool,
    /// Steam：全体就绪是否为真（host 计算；房间/就绪界面显示用）。
    #[cfg(feature = "steam")]
    steam_all_ready: bool,
    /// Steam：本机最近一次上报给 host 的就绪值（用于节流打印发送结果/变更）。
    #[cfg(feature = "steam")]
    steam_last_sent_ready: Option<bool>,
    /// Steam（host）：房间阶段是否已经历过「全员就绪」状态（用于倒计时只在真正全员就绪后才开始，避免边界"秒进/永不进"）。
    #[cfg(feature = "steam")]
    steam_was_all_ready: bool,
    /// Steam：主菜单内是否处于「大厅选择」子菜单（H 创建 / J 加入 / Q 返回）。
    #[cfg(feature = "steam")]
    steam_lobby_menu: bool,
    /// Steam 大厅子菜单（创建/加入/返回）的选中项（支持上下箭头 + 鼠标）。
    #[cfg(feature = "steam")]
    steam_lobby_selection: usize,
    /// Steam：是否处于「建房设置」界面（房间名/备注/人数，回车创建 / Q 取消）。
    #[cfg(feature = "steam")]
    steam_lobby_create: bool,
    /// Steam：是否处于「房间列表」界面（浏览公开大厅，方向键选中+回车加入 / R 刷新 / Q 返回）。
    #[cfg(feature = "steam")]
    steam_lobby_list: bool,
    /// Steam：房间列表（缓存的公开大厅信息，供浏览选房）。
    #[cfg(feature = "steam")]
    steam_list_lobbies: Vec<net_steam::session::LobbyInfo>,
    /// Steam：房间列表**未筛选**的全量（供模式筛选重新过滤）。
    #[cfg(feature = "steam")]
    steam_list_all: Vec<net_steam::session::LobbyInfo>,
    /// Steam：房间列表模式筛选（0=全部，1..5=对应模式）。
    #[cfg(feature = "steam")]
    steam_list_mode_filter: u8,
    /// Steam：房间列表当前选中项。
    #[cfg(feature = "steam")]
    steam_list_selection: usize,
    /// Steam：房间列表滚动偏移（列表超过可见行数时使用）。
    #[cfg(feature = "steam")]
    steam_list_scroll: usize,
    /// Steam：房间列表上次刷新的时间戳（秒，用于刷新节流，避免 Steam 搜索限速）。
    #[cfg(feature = "steam")]
    steam_list_last_refresh: f64,
    #[cfg(feature = "steam")]
    steam_search: steam::RoomSearch,
    /// Steam：大厅操作失败提示（加入失败/房间已满等），返回菜单后用红字展示，避免只 eprintln 用户看不到。
    #[cfg(feature = "steam")]
    steam_lobby_error: Option<String>,
    #[cfg(feature = "steam")]
    steam_room_clock: steam::room_time::RoomClock,
    // Legacy configuration / battle diagnostics only, never a deadline.
    #[cfg(feature = "steam")]
    steam_lobby_wait_ticks: u32,
    /// Steam：整个大厅流程持有的一次性 Steam 会话（进入大厅时 init 一次，建房/加入消费之；避免重复 init 单实例 steamworks）。
    #[cfg(feature = "steam")]
    steam_sess: Option<net_steam::session::SteamSession>,
    /// Steam：本机昵称（建房默认房间名/大厅展示用；进入大厅时读取并缓存）。
    #[cfg(feature = "steam")]
    steam_my_display_name: String,
    /// Steam：客户端要加入的指定大厅 LobbyId（从房间列表选中时设置；`enter_steam_mode` client 分支优先用其加入）。
    #[cfg(feature = "steam")]
    steam_join_lobby_id: Option<u64>,
    /// Steam：进行中的大厅操作（S12 异步）。`Some` = 已 `start_*` 发起、等待 `update` 每帧 `tick_lobby` 完成；
    /// 同时充当「连接中」状态（`draw`/`update` 据此显示「连接中…」并跳过菜单/房间输入）。`None` = 空闲/已进房。
    #[cfg(feature = "steam")]
    steam_lobby_pending: Option<SteamLobbyPending>,
    /// Steam：进入「连接中」那一帧的时刻（用于连接界面显示已等待时长）；取消/完成即清零。
    #[cfg(feature = "steam")]
    steam_lobby_pending_since: Option<f64>,
    /// Steam：当前所在房间的 LobbyId（编辑房间信息/锁房用；host/client 进入房间后设置）。
    #[cfg(feature = "steam")]
    steam_lobby_id: Option<u64>,
    #[cfg(feature = "steam")]
    lobby_chat: lobby_chat_ui::RoomChat,
    /// 仅在等待室显示。开局后由固定参赛名单控制归队。
    #[cfg(feature = "steam")]
    steam_room_lock: steam::WaitingLock,
    /// Steam：host 上次刷新 roster 看到的成员数（用于检测“有玩家离开”并提示 host，避免误以为卡住）。
    #[cfg(feature = "steam")]
    steam_last_roster_len: usize,
    /// Steam（host）：当前是否处于“不满员但在线者都已就绪、等待 host 手动开始”的状态（供界面提示）。
    #[cfg(feature = "steam")]
    steam_manual_start_pending: bool,
    /// Steam（host）：不满员时 host 已按回车确认，正在走与满员相同的开战倒计时。
    /// 单独存一个标志是因为倒计时的复位条件是「满员全员就绪」，而手动路径**永远不满员**，
    /// 若不额外记录，倒计时会在下一帧被复位条件立刻清掉。
    #[cfg(feature = "steam")]
    steam_manual_countdown: bool,
    /// Steam：host 广播的「不满员手动倒计时」剩余毫秒（client 端显示倒计时/最后 LOCK 秒锁定取消用）。
    /// 0=未激活。随 RosterReady 心跳每帧下发，client 持久记录，避免没收包那一帧回退闪烁。
    #[cfg(feature = "steam")]
    steam_manual_ms: u16,
    /// 联网模式：开房作 host，建连/握手阶段（自身=player 0）。
    net_host: Option<net::handshake::HostHandshake<net::transport::StdUdpTransport>>,
    /// 联网模式：开房作 host，运行阶段。
    net_host_ls: Option<net::lockstep::HostLockstep<net::transport::StdUdpTransport>>,
    /// host 配置同步稳定等待计数（见 HOST_CFG_SETTLE_TICKS）。
    host_cfg_settle: u32,
    /// host 配置同步首次进入标记：本轮 HostGather 是否已清空在途旧包（`drain_cfg`+`reset_cfgs`）。
    host_cfg_drained: bool,
    /// 联网多局：学习结束后「配置同步」阶段（见 `NetCfgSync`）。
    net_cfg: NetCfgSync,
    /// 开局前的技能配置阶段（第一局开始前先选/升级技能）。
    pre_game_config: bool,
    /// 对局内 Esc 菜单是否打开（本地 UI 覆盖；多人**不暂停世界**，仅门控本地输入）。
    escape_menu: bool,
    /// 退出菜单当前选中项（索引到 `escape_menu_items()`）。
    escape_menu_selection: usize,
    match_menu_keys: MatchMenuKeys,
    /// 危险项（离开/退出）的二次确认挂起：`Some(选择索引)` = 等待再次确认。
    escape_menu_confirm: Option<usize>,
    /// 顶层应用状态（主菜单 / 各模式）。
    app: AppState,
    /// 客户端是否已因长时间收不到帧而进入“掉线/重连”状态（显示重连界面）。
    conn_dropped: bool,
    /// 是否检测到帧同步分歧（本端世界哈希与 host 广播不一致）；置位后 HUD 显示警示。
    desync_detected: bool,
    /// 客户端是否正在发起重连（已按 R，正等 host 快照）。仅局域网路径使用。
    reconnect_attempting: bool,
    /// 主机端累计产帧数（用于周期保存快照）。
    host_frame_count: u64,
    /// 单机开局配置剩余的等待秒数（超时自动用默认配置开始，避免“按键无反应卡死”）。
    pre_game_timer: f64,
    /// 主菜单当前选中项（方向键 ↑/↓ 移动 + 回车确认；数字键直选同步更新）。
    menu_selection: usize,
    /// 主菜单底部提示行（如「局域网需命令行启动」），拾取局域网项后显示，避免只 eprintln 用户看不到。
    menu_hint: String,
    /// 当前场次局间准备时间（秒；host 建房设定 / client 从大厅元数据读取，两端一致）。
    #[cfg(feature = "steam")]
    match_learn_secs: u32,
    /// 当前场次开局初始金币（host 建房设定 / client 从大厅元数据读取，两端一致）。
    #[cfg(feature = "steam")]
    match_starting_gold: i32,
    /// 当前场次每轮固定金币（参与奖；host 建房设定 / client 从大厅元数据读取，两端一致）。
    #[cfg(feature = "steam")]
    match_gold_per_round: i32,
    /// 当前场次的总轮数（host 建房设定 / client 从大厅元数据读取，两端一致）。
    #[cfg(feature = "steam")]
    match_rounds: u32,
    /// 游戏模式（098c nn，B3）：1 轮次/2 死亡竞赛/3 化身/4 国王/5 最后生还。
    /// Steam host 房间界面 1-5 并写大厅元数据；solo/LAN 用 --mode 参数。
    match_mode: u8,
    /// **完整房间设置**（`MatchConfig`）：建房时经 `host_set_cfg` 写入大厅元数据，
    /// 入房时读出对齐。含经济/玩法/地图全部可配项（见 `ROOM_SETTINGS_PLAN.md`）。
    match_cfg: game_core::meta::MatchConfig,
    /// 启动时的默认值（包括命令行选项）。不会被房间广播、归队或换主改写。
    #[cfg(feature = "steam")]
    startup_rules: MatchConfig,
    /// 房间设置编辑器是否打开（建房/房间内均可，`O` 切换）。仅 Steam 大厅路径使用。
    #[cfg(feature = "steam")]
    room_cfg_edit: bool,
    /// 当前分组页签与行号（编辑器内导航）。
    #[cfg(feature = "steam")]
    room_cfg_group: settings_ui::Group,
    #[cfg(feature = "steam")]
    room_cfg_row: usize,
    /// 自定义数值输入缓冲（编辑器内按回车/T 开始输入；回车提交、Esc 取消）。
    #[cfg(feature = "steam")]
    room_cfg_input: Option<String>,
    /// 编辑器的一行提示（只读/非法输入等）；非空时覆盖底部键位提示显示。
    #[cfg(feature = "steam")]
    room_cfg_hint: String,
    /// **房间元数据**（房名/备注/人数上限）：与 `match_cfg` 分开 —— 它不进设置串、不影响模拟，
    /// 只作为大厅展示信息（见 `settings_ui::RoomMeta` 的说明）。
    #[cfg(feature = "steam")]
    room_meta: settings_ui::RoomMeta,
    /// 设置编辑器处于**创建模式**（建房前，底部显示 `[创建房间]`；人数上限此时可改）。
    /// 非创建模式即**编辑模式**（建房后，关闭时发布、人数只读）。
    #[cfg(feature = "steam")]
    room_cfg_create_mode: bool,
    /// 鼠标点了「创建房间」——延迟到本帧输入处理末尾再执行
    /// （`steam_create_confirm` 需要 `&mut ctx`，而按键闭包此刻还借着 `ctx`）。
    #[cfg(feature = "steam")]
    create_confirm_pending: bool,
    /// 当前房间上次成功应用的设置串。重新入房不能沿用旧房间的缓存。
    #[cfg(feature = "steam")]
    room_rules: steam::room_edit::RoomRules,
    /// 本局生效的基础回血（HP/s）。
    #[cfg(feature = "steam")]
    match_regen: f64,
    /// 队伍数（B2）：1=FFA；国王模式强制 2。
    #[cfg(feature = "steam")]
    match_teams: u8,
    /// Steam：房间界面是否展开「邀请好友」面板（I 开关；不是模态，房间网络逻辑照常每帧跑）。
    #[cfg(feature = "steam")]
    steam_friend_list: bool,
    /// Steam：好友列表（展开面板时刷新一次；R 手动刷新）。
    #[cfg(feature = "steam")]
    steam_friends: Vec<net_steam::session::FriendInfo>,
    /// Steam：好友列表当前选中项。
    #[cfg(feature = "steam")]
    steam_friend_selection: usize,
    /// Steam：上次邀请动作的反馈文案（界面提示，如「已邀请 xxx」）。
    #[cfg(feature = "steam")]
    steam_friend_hint: String,
    /// Steam：Rich Presence 上次写入的时刻（秒，用于节流）。
    #[cfg(feature = "steam")]
    steam_presence_last: f64,
    /// Steam：Rich Presence 上次写入的内容（`状态|connect`），内容不变则不重复写。
    #[cfg(feature = "steam")]
    steam_presence_text: String,
    /// Steam：上次已标记「近期一起玩过」的玩家集合；成员集合变化时才重新调 `SetPlayedWith`（避免每帧刷 Steam）。
    #[cfg(feature = "steam")]
    steam_played_with: Vec<u64>,
    /// R5c / H2：启动时读到的「上一局」归队描述（主菜单提示用；已过期/版本不符则为 None）。
    #[cfg(feature = "steam")]
    steam_rejoin_prompt: Option<rejoin::RejoinSession>,
    /// H2：归队提示的附加说明（如“上一局版本不同，无法连回”）；无则 None。
    #[cfg(feature = "steam")]
    steam_rejoin_note: Option<String>,
    #[cfg(feature = "steam")]
    steam_rejoin_probe: steam::room_time::RejoinProbe,
    /// R5c：玩家确认归队时暂存的目标（进房成功后据此走归队而非新开局）。
    #[cfg(feature = "steam")]
    steam_rejoin_target: Option<rejoin::RejoinSession>,
    /// R5c：当前是否处于「归队握手」中（等 host 快照）。
    #[cfg(feature = "steam")]
    steam_rejoin_handshaking: bool,
    /// R5c：归队握手已进行的帧数（节流重发 + 超时判定）。
    #[cfg(feature = "steam")]
    steam_rejoin_ticks: u32,
    /// Wall-clock start of the current recovery handshake (0.0 = not active).
    #[cfg(feature = "steam")]
    steam_rejoin_started_at: f64,
    /// R7：暂停确认框是否打开（避免一键误触）。
    #[cfg(feature = "steam")]
    pause_confirm: bool,
    /// R7：本帧待发送的暂停动作（Some(true)=请求暂停，Some(false)=请求恢复）。
    #[cfg(feature = "steam")]
    pause_pending: Option<bool>,
    /// R7：暂停相关提示（文案, 剩余秒）。
    #[cfg(feature = "steam")]
    pause_toast: (String, f64),
    /// Steam：主菜单上是否已尝试过初始化会话（失败也不再每帧重试，避免刷屏 + 反复 SteamAPI_Init）。
    #[cfg(feature = "steam")]
    steam_session_tried: bool,
    /// Fix2：进入配置同步（Steam `ClientWait`）的起点时刻（秒）；`<= 0.0` = 不在同步中。
    #[cfg(feature = "steam")]
    steam_cfg_wait_since: f64,
    #[cfg(feature = "steam")]
    steam_cfg_pause_time: ShopPauseTime,
    /// Steam：各成员的 ping（毫秒），键 = SteamID；每 ~0.5s 刷新一次（帧同步对延迟敏感，值得显性展示）。
    #[cfg(feature = "steam")]
    steam_pings: Vec<(u64, i32)>,
    /// Steam：头像缓存（SteamID → 64x64 贴图，已裁成内切圆）。拉过一次就缓存，Steam 首次常拉不到，下次自动重试。
    #[cfg(feature = "steam")]
    steam_avatars: Vec<(u64, graphics::Image)>,
    /// Steam：ping/头像刷新的节流计数（每 30 帧一次）。
    #[cfg(feature = "steam")]
    steam_net_ticks: u32,
    /// Steam：上一次归队尝试失败的时间戳——在此之前忽略 Y（避免 `JoinLobby` 突发触发速率限制）。
    #[cfg(feature = "steam")]
    steam_rejoin_retry_at: f64,
    /// Steam：#4 诊断——上次记录的暂停状态（变化时打一行 `[steam-pause]` 日志）。
    #[cfg(feature = "steam")]
    steam_pause_logged: bool,
    /// Steam（client）：上一次**收到 host 包/权威帧**的墙钟时间；`0.0` = 未开始计时。
    /// 判活用**时间**而非帧数（不受窗口失焦/卡帧导致的 update 频率变化影响）。
    #[cfg(feature = "steam")]
    steam_last_host_pkt_at: f64,
    /// Steam（host，学习期）：上一次广播在线集（兼作下行心跳）的墙钟时间。
    #[cfg(feature = "steam")]
    steam_last_online_bcast_at: f64,
    /// Steam：排行榜句柄槽（查找是异步回调，结果由 `run_callbacks` 推进后写回）。
    #[cfg(feature = "steam")]
    steam_lb_slot: net_steam::session::Shared<Option<net_steam::steamworks::Leaderboard>>,
    /// Steam：榜单前几名（下载同样是异步回调写回）。
    #[cfg(feature = "steam")]
    steam_lb_rows: net_steam::session::Shared<Vec<net_steam::session::LeaderboardRow>>,
    /// Steam：是否已对本场发起过排行榜查找（每会话只找一次）。
    #[cfg(feature = "steam")]
    steam_lb_requested: bool,
    /// Steam：本场战绩是否已上报（进入 Finished 只上报一次，避免每帧重复写）。
    #[cfg(feature = "steam")]
    steam_stats_attempt: match_identity::StatsAttempt,
    #[cfg(feature = "steam")]
    steam_replay: Option<replay::Recorder>,
    #[cfg(feature = "steam")]
    steam_replay_chat: Option<(std::path::PathBuf, replay::ChatCapture)>,
    #[cfg(feature = "steam")]
    steam_replay_chat_advertised: bool,
    /// Steam：结算界面展示的统计快照（场次/胜场/击杀）。
    #[cfg(feature = "steam")]
    steam_stats_snapshot: Option<net_steam::session::StatsSnapshot>,
    /// Steam：成就/榜单提示条（文案 + 到期时刻，秒）。
    #[cfg(feature = "steam")]
    steam_toast: (String, f64),
    /// 诊断（R0）：`--netdiag` 开启网络诊断日志（大厅 owner/成员、peer 连接状态、大厅聊天可达性）。
    /// 默认关；不影响默认行为。用于真机验证 V1/V2。
    #[cfg(feature = "steam")]
    net_diag: bool,
}

/// 外置 CJK 字体文件名候选（按优先级）；发布时随 exe 分发，开发期在仓库 `assets/fonts/` 下。
/// 主字体 = **LXGW 文楷 Mono Lite（Medium）**（SIL OFL-1.1）；`cjk.ttf` 保留为兼容别名。
const CJK_FONT_FILES: &[&str] = &["LXGWWenKaiMonoLite-Medium.ttf", "cjk.ttf"];

/// 从磁盘加载完整 CJK 字体并注册为 "cjk"（ggez 字体键名），避免把十几 MB 的字体内联进二进制。
///
/// 候选目录依次尝试：exe 同目录、exe 同目录的 `assets/fonts/`、以及相对 cwd 的仓库布局
/// （开发期 cwd 通常为 `client/`，仓库字体在 `../../assets/fonts/`）。
/// **只使用外置字体**：找不到时返回错误（不再回退内联子集），以免静默渲染成豆腐块。
fn load_cjk_font(ctx: &mut Context) -> GameResult<()> {
    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            dirs.push(dir.to_path_buf());
            dirs.push(dir.join("assets").join("fonts"));
        }
    }
    dirs.push(std::path::PathBuf::from("assets/fonts"));
    dirs.push(std::path::PathBuf::from("../assets/fonts"));
    dirs.push(std::path::PathBuf::from("../../assets/fonts"));

    for dir in &dirs {
        for name in CJK_FONT_FILES {
            let path = dir.join(name);
            if let Ok(bytes) = std::fs::read(&path) {
                match ggez::graphics::FontData::from_vec(bytes) {
                    Ok(font) => {
                        ctx.gfx.add_font("cjk", font);
                        eprintln!("[font] 已加载 CJK 字体：{}", path.display());
                        return Ok(());
                    }
                    Err(e) => eprintln!("[font] 解析失败 {}: {:?}", path.display(), e),
                }
            }
        }
    }
    Err(ggez::GameError::ResourceLoadError(format!(
        "未找到 CJK 字体（{}）；请放到 exe 同目录或 assets/fonts/（已移除内联回退）",
        CJK_FONT_FILES.join(" / ")
    )))
}

/// C8 去重判定（纯函数，便于单测）：本帧是否应抑制 ASCII 白名单插入。
///
/// `update` 开头 `frame = frame.wrapping_add(1)`；`on_text_input` 把 `last_ime_commit_frame`
/// 设为当时的 `frame+1`。若同一物理键在同一帧既触发 IME 提交（`last = frame_before+1`）又在该帧
/// `update` 时 `just(c)` 命中（此时 `frame` 已变为 `frame_before+1`），则二者相等 → 抑制，避免重复插入。
#[cfg(feature = "steam")]
#[inline]
fn ime_commit_suppresses_ascii(frame: u64, last_ime_commit_frame: u64) -> bool {
    last_ime_commit_frame == frame
}

fn sample_pending_cast(pending: &mut Option<(SkillId, Option<Vec2>)>) -> Option<(SkillId, Option<Vec2>)> {
    if matches!(pending, Some((SkillId::S031, _))) {
        pending.take()
    } else {
        *pending
    }
}

fn cast_control_blocks(player: &game_core::player::Player, skill: SkillId) -> bool {
    player.tied() || player.silenced()
        || (skill != SkillId::S031 && player.tree_silenced(skill.tree()))
}

/// Release a pending input once the authority starts that skill or we observe
/// a control effect blocking it. An earlier, different cast can still be acknowledged.
fn settle_pending_cast(
    pending: &mut Option<(SkillId, Option<Vec2>)>,
    player: &game_core::player::Player,
    role_override: Option<SkillId>,
) -> bool {
    use game_core::skill::CastPhase;
    let Some((skill, _)) = *pending else { return false };
    let skill = skill.with_role_override(role_override);
    let started = matches!(player.caster.phase(),
        CastPhase::Windup { id, .. } | CastPhase::Recovery { id, .. } if id == skill);
    if started || cast_control_blocks(player, skill) {
        *pending = None;
    }
    started
}

impl Game {
    fn new(ctx: &mut Context, app: AppState, audio_enabled: bool) -> GameResult<Self> {
        // 注册中文字体：外置加载（LXGW 文楷，不内联进二进制）。
        // 发布版随 exe 一起分发，开发期在仓库 assets/ 下；缺失则直接报错。
        load_cjk_font(ctx)?;

        // 联网：加入 host 或开房作 host；否则单机（含本地 AI 机器人）。
        let mut net_link: Option<netlink::NetLinkUdp> = None;
        let mut net_host: Option<net::handshake::HostHandshake<net::transport::StdUdpTransport>> = None;
        let net_host_ls: Option<net::lockstep::HostLockstep<net::transport::StdUdpTransport>> = None;
        #[cfg(feature = "steam")]
        let steam_host_ls: Option<net::lockstep::HostLockstep<net_steam::SteamTransport>> = None;
        #[cfg(feature = "steam")]
        let steam_cli_ls: Option<net::lockstep::ClientLockstep<net_steam::SteamTransport>> = None;
        #[cfg(feature = "steam")]
        let steam_my_index: u8 = 0;
        #[cfg(feature = "steam")]
        let mut steam_sess: Option<net_steam::session::SteamSession> = None;
        #[cfg(feature = "steam")]
        let mut steam_lobby_pending: Option<SteamLobbyPending> = None;
        #[cfg(feature = "steam")]
        let steam_lobby_pending_since: Option<f64> = None;
        #[cfg(feature = "steam")]
        let steam_active: bool = false;
        #[cfg(feature = "steam")]
        let steam_my_id: u64 = 0;
        #[cfg(feature = "steam")]
        let steam_cli_stale_ticks: u64 = 0;
        let steam_last_sent_cfg: Vec<u8> = Vec::new();
        #[cfg(feature = "steam")]
        let steam_participants: Vec<u64> = Vec::new();
        #[cfg(feature = "steam")]
        let steam_online: Vec<u64> = Vec::new();
        #[cfg(feature = "steam")]
        let steam_migrating: bool = false;
        #[cfg(feature = "steam")]
        let steam_migrate_ticks: u64 = 0;
        #[cfg(feature = "steam")]
        let steam_new_host_id: u64 = 0;
        #[cfg(feature = "steam")]
        let steam_host_broadcasting_takeover: bool = false;
        #[cfg(feature = "steam")]
        let steam_roster: Vec<(u8, String, u64)> = Vec::new();
        // CLI `--steam-host`/`--steam-join` 直通：大厅操作是帧驱动异步（S12），构造时尚未进房，
        // 由 `update` 每帧 `tick_lobby` 完成后才置 `steam_in_lobby=true`，故这里固定 false（true 会让 draw/update 误以为已进房）。
        // 主菜单/单机试验场：仅 1 个玩家且无 AI；Solo 也是 1 玩家无 AI。
        #[cfg(feature = "steam")]
        let init_rounds: u32 = STEAM_DEFAULT_ROUNDS;
        // 游戏模式（--mode N 命令行可覆盖；Steam 进房后由大厅元数据覆盖）
        let init_mode: u8 = std::env::args()
            .position(|a| a == "--mode")
            .and_then(|i| std::env::args().nth(i + 1))
            .and_then(|v| v.parse().ok())
            .unwrap_or(1);
        // 基础生命恢复（--regen X；098c 主机常量 `-C9`，默认 0.5/s）。Steam 进房后由大厅元数据覆盖。
        let init_regen: f64 = std::env::args()
            .position(|a| a == "--regen")
            .and_then(|i| std::env::args().nth(i + 1))
            .and_then(|v| v.parse().ok())
            .unwrap_or(STEAM_DEFAULT_REGEN);
        #[cfg(feature = "steam")]
        let init_starting_gold: i32 = STEAM_DEFAULT_STARTING_GOLD;
        #[cfg(feature = "steam")]
        let init_gold_per_round: i32 = STEAM_DEFAULT_GOLD_PER_ROUND;
        let mut player_count: u32 = 1;
        match app {
            AppState::MainMenu => {}
            AppState::Solo => {}
            #[cfg(feature = "steam")]
            AppState::SteamHost { players } => {
                // 帧驱动异步（S12）：只发起建厅，真正进房由 `update` 每帧 `tick_lobby` 完成后落地。
                let mut sess = net_steam::session::SteamSession::init(APP_ID, STEAM_VIRTUAL_PORT)
                    .map_err(ggez::GameError::from)?;
                sess.start_host_create(players.max(1) as u32, STEAM_LOBBY_CREATE_BEATS)
                    .map_err(ggez::GameError::from)?;
                steam_sess = Some(sess);
                steam_lobby_pending = Some(SteamLobbyPending::Host { players, from_menu: false });
                player_count = players.max(1) as u32;
            }
            #[cfg(feature = "steam")]
            AppState::SteamJoin { lobby_id } => {
                // 同上：只发起加入，进房由 `update` 落地。
                let mut sess = net_steam::session::SteamSession::init(APP_ID, STEAM_VIRTUAL_PORT)
                    .map_err(ggez::GameError::from)?;
                steam_lobby_pending = Some(SteamLobbyPending::join(&mut sess, lobby_id)
                    .map_err(ggez::GameError::from)?);
                steam_sess = Some(sess);
                player_count = 2;
            }
            AppState::LanJoin { addr } => {
                let mut link: netlink::NetLinkUdp =
                    netlink::NetLink::connect_udp(addr).map_err(ggez::GameError::from)?;
                eprintln!("[client] connecting to {addr}, my stable identity = {}", link.my_identity());
                for _ in 0..60 {
                    if link.join_handshake().map_err(ggez::GameError::from)? {
                        break;
                    }
                }
                player_count = link.player_count().max(1) as u32;
                net_link = Some(link);
            }
            AppState::LanHost { port, total } => {
                let t =
                    net::transport::StdUdpTransport::bind(&format!("0.0.0.0:{port}")).map_err(ggez::GameError::from)?;
                let hs = net::handshake::HostHandshake::new(t, total.max(1) as usize, true);
                player_count = total.max(1) as u32;
                net_host = Some(hs);
            }
        }
        let seed = 20260812u64;
        let local_settings_path = local_settings::default_path();
        let local_settings = local_settings::load(&local_settings_path);
        // 归队会话有效期（供启动时过滤"上一局"提示；仅 Steam 用到）。
        #[cfg(feature = "steam")]
        let (rejoin_prompt, rejoin_note) = Self::load_rejoin_prompt(local_settings.rejoin_window);
        // Solo 训练场（含主菜单占位）：世界 = 「你 + N 个靶子」（靶子数来自训练场设置）→
        // 不再用 sandbox：出界/缩圈/回合结算全走真实机制；meta 只记录你（靶子无 profile）。
        let is_solo_app = matches!(app, AppState::Solo | AppState::MainMenu);
        let (mut world, mut meta) = if is_solo_app {
            let (w, m) = solo_world_and_meta_with_settings(local_settings.training_bots, &local_settings);
            eprintln!(
                "[solo] world players={} sandbox={} training_bots={}",
                w.players.len(),
                w.sandbox,
                local_settings.training_bots
            );
            (w, m)
        } else {
            let mut w = World::new(player_count.max(1), seed);
            w.configure_mode(init_mode); // 非Steam 路径：--mode N（B3）
            w.configure_regen(init_regen); // 非Steam 路径：--regen X
            // 整场对抗：所有玩家都纳入档案。Steam 冷启动直通进房时用大厅元数据对齐的金币配置。
            #[cfg(feature = "steam")]
            let cfg = MatchConfig {
                total_rounds: init_rounds,
                gold_per_round: init_gold_per_round,
                starting_gold: init_starting_gold,
                ..Default::default()
            };
            #[cfg(not(feature = "steam"))]
            let cfg = MatchConfig {
                game_mode: init_mode,
                base_regen: init_regen,
                team_count: if init_mode == 4 { 2 } else { 1 },
                ..Default::default()
            };
            let meta_ids: Vec<u32> = (0..player_count).collect();
            (w, MatchState::new(cfg, &meta_ids, 8))
        };
        // 观察/调试 `FASTROUND=1`：缩小场地加速局终、缩短学习时间、多开几局，便于用 netlogs 看多局循环。
        if std::env::var("FASTROUND").is_ok() {
            world.arena_radius = game_core::fix::Fix64::from_num(3.0);
            meta.config.between_rounds_time_secs = 3.0; // 给局间配置留 3s，方便手测时从容绑定/升级
            meta.config.first_round_time_secs = 3.0; // 首局购物同样缩短（否则开局要等满 40s）
            meta.config.total_rounds = 4;
        }
        // 局域网（--host/--join）与单机试验场（--solo）首局也要进配置/学习阶段：商店（购买）界面只在 Learning 出现。
        // 世界与 meta 启动时已按 player_count 建好（host=total，client=link.player_count），无需再重建。
        // Learning 分支会在首局配置期间继续 poll_host_join_phase 收 client 加入。
        if matches!(app, AppState::LanHost { .. } | AppState::LanJoin { .. } | AppState::Solo) {
            meta.begin_first_round_config();
            eprintln!("[first-config] 首局进入配置/学习阶段（first round {}s）", meta.config.first_round_time_secs);
        }
        // 开局不带任何默认技能：完全由玩家在配置/学习界面按字母选树 + 数字绑技能（4.6b/从零选择）。

        // 当前所有模式（Solo/Lan）都不带本地 AI 机器人：Solo 无对手，Lan 是真人玩家。
        // 注：靶子 AI 数据现在是**懒初始化**的（见 `bot_inputs`），这里不用预先建。
        let bot_rngs: Vec<Rng> = Vec::new();
        let bot_targets: Vec<Option<Vec2>> = Vec::new();
        let bot_retarget: Vec<u32> = Vec::new();

        let (w, h) = (ui::UI_W, ui::UI_H);
        i18n::set_lang(local_settings.lang.resolve(None));
        let audio_packs = audio_pack::discover(&audio_pack::default_roots());
        let icon_packs = icon_pack::discover(&icon_pack::default_roots());
        let mut icon_bank = icons::IconBank::new();
        icon_bank.set_pack(icon_pack_root(&local_settings, &icon_packs));
        let audio = audio::AudioBank::new(&local_settings, &audio_packs, audio_enabled);
        eprintln!(
            "[audio] 已加载 {}/{} 个音效素材（静音={}）；发现 {} 个音频包",
            audio.loaded_count(),
            audio::AudioCue::ALL.len(),
            local_settings.muted,
            audio_packs.len()
        );
        #[cfg(feature = "steam")]
        let startup_rules = MatchConfig {
            game_mode: init_mode,
            base_regen: init_regen,
            team_count: if init_mode == 4 { 2 } else { 1 },
            total_rounds: init_rounds,
            gold_per_round: init_gold_per_round,
            starting_gold: init_starting_gold,
            ..Default::default()
        };
        Ok(Game {
            world,
            meta,
            local_settings,
            local_settings_path,
            steam_lang: None,
            lang_override: None,
            audio,
            audio_packs,
            icon_packs,
            icon_bank,
            pending_audio_reload: false,
            pending_display_apply: false,
            workshop_counts: None,
            audition_scene: None,
            keybinds_open: false,
            keybinds_sel: 0,
            keybinds_capture: false,
            keybinds_msg: String::new(),
            cloud_settings_synced: false,
            workshop_open: false,
            workshop_sel: 0,
            #[cfg(feature = "steam")]
            workshop_items: Vec::new(),
            #[cfg(feature = "steam")]
            workshop_publish: None,
            settings_open: false,
            settings_row: 0,
            settings_scroll: 0,
            settings_hitboxes: ui::HitRegistry::new(),
            keybinds_hitboxes: ui::HitRegistry::new(),
            player_target: None,
            player_target_accepted: false,
            pending_cast: None,
            self_was_busy: false,
            skill_aim: SkillAim::default(),
            queued_cmds: std::collections::VecDeque::new(),
            pending_clear_signal: false,
            pending_stop_signal: false,
            pending_phoenix_order: false,
            // 默认首选一棵技能树（第一个键 C），让“按数字键绑技能”立即可用，不必先想到去按字母键选树。
            learn_tree_key: game_core::skill::CastKey::ALL.first().copied(),
            learn_skill_index: None,
            learn_shop_sel: None,
            shop_trade_frame: None,
            learn_growth_sel: None,
            learn_page: 0,
            shop_category: 0,
            shop_scroll: 0,
            learn_hitboxes: ui::HitRegistry::new(),
            #[cfg(feature = "steam")]
            lobby_hitboxes: ui::HitRegistry::new(),
            #[cfg(feature = "steam")]
            room_cfg_hitboxes: ui::HitRegistry::new(),
            #[cfg(feature = "steam")]
            room_edits: Default::default(),
            bot_targets,
            bot_rngs,
            bot_retarget,
            bot_cast_wait: Vec::new(),
            training_open: false,
            training_row: 0,
            settings_msg: String::new(),
            settings_msg_until: 0,
            training_hitboxes: ui::HitRegistry::new(),
            accumulator: 0.0,
            frame: 0,
            // 初始为 MAX，确保首帧（frame 0，wrapping_sub 也为 0）不会误判为「本帧已 IME 提交」。
            last_ime_commit_frame: u64::MAX,
            last_step_wall: 0.0,
            #[cfg(feature = "steam")]
            jit_stall_reason: "plain",
            #[cfg(feature = "steam")]
            host_emit_stats: IntervalStats::default(),
            #[cfg(feature = "steam")]
            client_frame_stats: IntervalStats::default(),
            #[cfg(feature = "steam")]
            client_input_stats: IntervalStats::default(),
            #[cfg(feature = "steam")]
            client_pending_max: 0,
            #[cfg(feature = "steam")]
            last_input_send_wall: 0.0,
            ime_composing: false,
            ime_shortcuts: ImeShortcutInput::default(),
            float_texts: Vec::new(),
            fx: fx::FxSystem::new(),
            banners: Vec::new(),
            present_prev_hp: Vec::new(),
            present_dmg_accum: Vec::new(),
            present_prev_alive: Vec::new(),
            present_round: 0,
            present_first_blood: false,
            present_streak: Vec::new(),
            present_hit_cooldown: 0.0,
            present_ready_pulse: [0.0; 8],
            present_slot_ready: [true; 8],
            present_slot_bound: [None; 8],
            present_cast: None,
            present_result_played: false,
            present_match_started: false,
            present_clock: 0.0,
            present_last_kill_at: Vec::new(),
            present_multikill: Vec::new(),
            present_prev_oob: Vec::new(),
            present_shrink_warn_mask: 0,
            present_oob_warn_cooldown: 0.0,
            present_max_hit: 0.0,
            kill_feed: Vec::new(),
            prev_player_pos: Vec::new(),
            scale: 1.0,
            offset: Point2 { x: w / 2.0, y: h / 2.0 },
            cam: Point2 { x: 0.0, y: 0.0 },
            pan_drag: None,
            cam_follow: false,
            zoom: 1.0,
            wheel: 0.0,
            net_link,
            lan_my_index: PLAYER_ID as u8,
            net_host,
            net_host_ls,
            host_cfg_settle: 0,
            host_cfg_drained: false,
            #[cfg(feature = "steam")]
            steam_host_ls,
            #[cfg(feature = "steam")]
            steam_cli_ls,
            #[cfg(feature = "steam")]
            steam_my_index,
            #[cfg(feature = "steam")]
            steam_active,
            #[cfg(feature = "steam")]
            steam_my_id,
            #[cfg(feature = "steam")]
            steam_cli_stale_ticks,
            steam_last_sent_cfg,
            #[cfg(feature = "steam")]
            steam_participants,
            #[cfg(feature = "steam")]
            steam_online,
            #[cfg(feature = "steam")]
            steam_migrating,
            #[cfg(feature = "steam")]
            steam_migrate_ticks,
            #[cfg(feature = "steam")]
            steam_new_host_id,
            #[cfg(feature = "steam")]
            steam_migration_origin: None,
            #[cfg(feature = "steam")]
            steam_host_broadcasting_takeover,
            #[cfg(feature = "steam")]
            steam_countdown: 0.0,
            #[cfg(feature = "steam")]
            steam_last_sent_ready: None,
            #[cfg(feature = "steam")]
            steam_in_lobby: false,
            #[cfg(feature = "steam")]
            steam_local_ready: false,
            #[cfg(feature = "steam")]
            steam_roster,
            #[cfg(feature = "steam")]
            steam_roster_ready: Vec::new(),
            #[cfg(feature = "steam")]
            steam_roster_all_ready: false,
            #[cfg(feature = "steam")]
            steam_all_ready: false,
            #[cfg(feature = "steam")]
            steam_was_all_ready: false,
            #[cfg(feature = "steam")]
            steam_lobby_menu: false,
            #[cfg(feature = "steam")]
            steam_lobby_selection: 0,
            #[cfg(feature = "steam")]
            steam_lobby_create: false,
            #[cfg(feature = "steam")]
            steam_lobby_list: false,
            #[cfg(feature = "steam")]
            steam_list_lobbies: Vec::new(),
            #[cfg(feature = "steam")]
            steam_list_all: Vec::new(),
            #[cfg(feature = "steam")]
            steam_list_mode_filter: 0,
            #[cfg(feature = "steam")]
            steam_list_selection: 0,
            #[cfg(feature = "steam")]
            steam_list_scroll: 0,
            #[cfg(feature = "steam")]
            steam_list_last_refresh: -999.0,
            #[cfg(feature = "steam")]
            steam_search: steam::RoomSearch::Idle,
            #[cfg(feature = "steam")]
            steam_lobby_error: None,
            #[cfg(feature = "steam")]
            steam_room_clock: Default::default(),
            #[cfg(feature = "steam")]
            steam_lobby_wait_ticks: 0,
            #[cfg(feature = "steam")]
            steam_sess,
            #[cfg(feature = "steam")]
            steam_my_display_name: String::new(),
            #[cfg(feature = "steam")]
            steam_join_lobby_id: None,
            #[cfg(feature = "steam")]
            steam_lobby_pending,
            #[cfg(feature = "steam")]
            steam_lobby_pending_since,
            #[cfg(feature = "steam")]
            steam_lobby_id: None,
            #[cfg(feature = "steam")]
            lobby_chat: Default::default(),
            #[cfg(feature = "steam")]
            steam_room_lock: Default::default(),
            #[cfg(feature = "steam")]
            steam_last_roster_len: 0,
            #[cfg(feature = "steam")]
            steam_manual_start_pending: false,
            #[cfg(feature = "steam")]
            steam_manual_countdown: false,
            #[cfg(feature = "steam")]
            steam_manual_ms: 0,
            #[cfg(feature = "steam")]
            steam_friend_list: false,
            #[cfg(feature = "steam")]
            steam_friends: Vec::new(),
            #[cfg(feature = "steam")]
            steam_friend_selection: 0,
            #[cfg(feature = "steam")]
            steam_friend_hint: String::new(),
            #[cfg(feature = "steam")]
            steam_presence_last: -999.0,
            #[cfg(feature = "steam")]
            steam_presence_text: String::new(),
            #[cfg(feature = "steam")]
            steam_played_with: Vec::new(),
            #[cfg(feature = "steam")]
            steam_rejoin_prompt: rejoin_prompt,
            #[cfg(feature = "steam")]
            steam_rejoin_note: rejoin_note,
            #[cfg(feature = "steam")]
            steam_rejoin_probe: Default::default(),
            #[cfg(feature = "steam")]
            steam_rejoin_target: None,
            #[cfg(feature = "steam")]
            steam_rejoin_handshaking: false,
            #[cfg(feature = "steam")]
            steam_rejoin_ticks: 0,
            #[cfg(feature = "steam")]
            steam_rejoin_started_at: 0.0,
            #[cfg(feature = "steam")]
            pause_confirm: false,
            #[cfg(feature = "steam")]
            pause_pending: None,
            #[cfg(feature = "steam")]
            pause_toast: (String::new(), 0.0),
            #[cfg(feature = "steam")]
            steam_session_tried: false,
            #[cfg(feature = "steam")]
            steam_cfg_wait_since: 0.0,
            #[cfg(feature = "unified-ffa")]
            unified_gate: Default::default(),
            #[cfg(feature = "unified-ffa")]
            unified: None,
            #[cfg(feature = "unified-ffa")]
            unified_away: None,
            #[cfg(feature = "steam")]
            steam_cfg_pause_time: ShopPauseTime::default(),
            #[cfg(feature = "steam")]
            steam_pings: Vec::new(),
            #[cfg(feature = "steam")]
            steam_avatars: Vec::new(),
            #[cfg(feature = "steam")]
            steam_net_ticks: 0,
            #[cfg(feature = "steam")]
            steam_rejoin_retry_at: 0.0,
            #[cfg(feature = "steam")]
            steam_pause_logged: false,
            #[cfg(feature = "steam")]
            steam_last_host_pkt_at: 0.0,
            #[cfg(feature = "steam")]
            steam_last_online_bcast_at: 0.0,
            #[cfg(feature = "steam")]
            steam_lb_slot: net_steam::session::shared(None),
            #[cfg(feature = "steam")]
            steam_lb_rows: net_steam::session::shared(Vec::new()),
            #[cfg(feature = "steam")]
            steam_lb_requested: false,
            #[cfg(feature = "steam")]
            steam_stats_attempt: Default::default(),
            #[cfg(feature = "steam")]
            steam_replay: None,
            #[cfg(feature = "steam")]
            steam_replay_chat: None,
            #[cfg(feature = "steam")]
            steam_replay_chat_advertised: false,
            #[cfg(feature = "steam")]
            steam_stats_snapshot: None,
            #[cfg(feature = "steam")]
            steam_toast: (String::new(), 0.0),
            #[cfg(feature = "steam")]
            net_diag: std::env::args().any(|a| a == "--netdiag"),
            net_cfg: NetCfgSync::Idle,
            app,
            pre_game_config: app != AppState::MainMenu,
            escape_menu: false,
            escape_menu_selection: 0,
            match_menu_keys: MatchMenuKeys::default(),
            escape_menu_confirm: None,
            conn_dropped: false,
            desync_detected: false,
            reconnect_attempting: false,
            host_frame_count: 0,
            pre_game_timer: PRE_GAME_TIMEOUT_SECS,
            menu_selection: 0,
            menu_hint: String::new(),
            match_mode: init_mode,
            // Steam 建房/对局统一真值源：初始化时带上命令行设定（`--mode`/`--regen` 等），
            // 建房时 `steam_create_confirm` 直接采用本配置。
            #[cfg(feature = "steam")]
            match_cfg: startup_rules.clone(),
            #[cfg(feature = "steam")]
            startup_rules,
            #[cfg(not(feature = "steam"))]
            match_cfg: game_core::meta::MatchConfig { game_mode: init_mode, ..Default::default() },
            #[cfg(feature = "steam")]
            room_rules: Default::default(),
            #[cfg(feature = "steam")]
            room_cfg_edit: false,
            #[cfg(feature = "steam")]
            room_cfg_group: settings_ui::Group::Economy,
            #[cfg(feature = "steam")]
            room_cfg_row: 0,
            #[cfg(feature = "steam")]
            room_cfg_input: None,
            #[cfg(feature = "steam")]
            room_cfg_hint: String::new(),
            #[cfg(feature = "steam")]
            room_meta: settings_ui::RoomMeta::default(),
            #[cfg(feature = "steam")]
            room_cfg_create_mode: false,
            #[cfg(feature = "steam")]
            create_confirm_pending: false,
            #[cfg(feature = "steam")]
            match_regen: init_regen,
            #[cfg(feature = "steam")]
            match_teams: 1,
            #[cfg(feature = "steam")]
            match_rounds: init_rounds,
            #[cfg(feature = "steam")]
            match_learn_secs: STEAM_DEFAULT_LEARN_SECS,
            #[cfg(feature = "steam")]
            match_starting_gold: init_starting_gold,
            #[cfg(feature = "steam")]
            match_gold_per_round: init_gold_per_round,
        })
    }

    fn update_camera(&mut self, ctx: &Context) -> GameResult {
        use ggez::input::keyboard::Key;
        use ggez::input::mouse::MouseButton;
        // 调参集中处（用户要求调平移手感/边界）：
        const ZOOM_MIN: f32 = 0.5; // 滚轮缩小下限（看更大范围）
        const ZOOM_MAX: f32 = 3.0; // 滚轮放大上限（看细节）
        const ZOOM_RATE: f32 = 0.15; // 每单位滚轮的缩放强度
        const PAN_SPEED: f32 = 1.1; // 方向键平移：屏幕对角线/秒
        const CAM_MAX_R: f32 = 2.5; // 相机离原点上限 = CAM_MAX_R * START_RADIUS

        let (sw, sh) = ui::view_size(ctx);
        // 基准缩放：场地约占短边 45%（随窗口尺寸自适应）。用户缩放 zoom 在它之上叠加。
        let base = sh * 0.45 / game_core::world::START_RADIUS as f32;
        let old_scale = self.scale; // 光标锚点缩放用：改缩放前世界点 → 改后不动
        self.zoom = self.zoom.clamp(ZOOM_MIN, ZOOM_MAX);
        self.scale = base * self.zoom;

        // 退出菜单或文本框打开时保持当前视角，并清掉拖拽/滚轮残留，
        // 否则 ↑/↓（菜单导航）会同时平移相机、滚轮会缩放（见 EXIT_MENU_RECONNECT_PLAN.md E2）。
        if self.escape_menu || self.editing_text() {
            self.pan_drag = None;
            self.wheel = 0.0;
        // 首购居中。局间商店与过渡保留原视角，数字键、方向键和滚轮只交给商店。
        } else if !self.combat_ui_active() {
            if self.pre_game_config {
                self.cam = Point2 { x: 0.0, y: 0.0 };
            }
            self.pan_drag = None;
            self.wheel = 0.0;
        } else {
            // 对战阶段：方向键平移、中键拖拽、滚轮缩放、Home 场地中心、End 跳到自身（不跟随）。

            // 滚轮缩放（光标锚点：缩放后光标下的世界点保持不动）
            if self.wheel != 0.0 {
                let factor = (self.wheel * ZOOM_RATE).exp();
                let new_zoom = (self.zoom * factor).clamp(ZOOM_MIN, ZOOM_MAX);
                let new_scale = base * new_zoom;
                let m = ui::mouse_design(ctx);
                let cx = m.x - sw / 2.0;
                let cy = m.y - sh / 2.0;
                self.cam.x += cx * (1.0 / old_scale - 1.0 / new_scale);
                self.cam.y += cy * (1.0 / old_scale - 1.0 / new_scale);
                self.zoom = new_zoom;
                self.wheel = 0.0;
            }

            let dt = ctx.time.delta().as_secs_f32().clamp(0.0, 0.1);
            // 本帧是否发生「手动镜头操作」（平移/中键拖拽/回中心）→ 解除跟随（缩放不算）。
            let mut manual = false;
            let mut dx = 0.0_f32;
            let mut dy = 0.0_f32;
            if ctx.keyboard.is_logical_key_pressed(&Key::Named(winit::keyboard::NamedKey::ArrowLeft)) {
                dx -= 1.0;
            }
            if ctx.keyboard.is_logical_key_pressed(&Key::Named(winit::keyboard::NamedKey::ArrowRight)) {
                dx += 1.0;
            }
            if ctx.keyboard.is_logical_key_pressed(&Key::Named(winit::keyboard::NamedKey::ArrowUp)) {
                dy -= 1.0;
            }
            if ctx.keyboard.is_logical_key_pressed(&Key::Named(winit::keyboard::NamedKey::ArrowDown)) {
                dy += 1.0;
            }
            if dx != 0.0 || dy != 0.0 {
                let pan = PAN_SPEED * self.local_settings.cam_pan_speed;
                self.cam.x += dx * (sw / self.scale) * pan * dt;
                self.cam.y += dy * (sh / self.scale) * pan * dt;
                manual = true; // 手动平移 → 解除跟随
            }

            // 边缘滚屏（玩家开关）：鼠标进入窗口边缘 `EDGE_SCROLL_MARGIN` 设计单位内 → 持续平移
            // （复用平移速度；窗口化也会生效，不区分全屏）。
            if self.local_settings.edge_scroll {
                let em = ui::mouse_design(ctx);
                let (ex, ey) = edge_scroll_dir(em.x, em.y, sw, sh, EDGE_SCROLL_MARGIN);
                if ex != 0.0 || ey != 0.0 {
                    let pan = PAN_SPEED * self.local_settings.cam_pan_speed;
                    self.cam.x += ex * (sw / self.scale) * pan * dt;
                    self.cam.y += ey * (sh / self.scale) * pan * dt;
                    manual = true; // 边缘滚屏 → 解除跟随
                }
            }

            // 中键拖拽：世界随光标移动（保持光标下的世界点不动）
            let m = ui::mouse_design(ctx);
            if ctx.mouse.button_just_pressed(MouseButton::Middle) {
                self.pan_drag = Some(m);
                manual = true; // 中键拖拽 → 解除跟随
            }
            if ctx.mouse.button_just_released(MouseButton::Middle) {
                self.pan_drag = None;
            }
            let drag = self.pan_drag;
            if let Some(prev) = drag {
                self.cam.x -= (m.x - prev.x) / self.scale;
                self.cam.y -= (m.y - prev.y) / self.scale;
                self.pan_drag = Some(m);
            }

            // 镜头回场地中心（默认 `Space`，可在「按键设置」改）
            if self.bind_just(ctx, local_settings::BindAction::CamCenter) {
                self.cam = Point2 { x: 0.0, y: 0.0 };
                manual = true; // 回中心 → 解除跟随
            }
            // 镜头跳到自己（默认 `1`，可在「按键设置」改）
            // 注：`update_camera` 只在非配置阶段跑，故不会与学习页的数字选择冲突。
            if self.bind_just(ctx, local_settings::BindAction::CamSelf) {
                if let Some(p) = self.world.players.get(self.self_index() as usize) {
                    self.cam = Point2 {
                        x: p.pos.x.to_num::<f32>(),
                        y: p.pos.y.to_num::<f32>(),
                    };
                }
            }

            // 限制相机不要飞太远（保留场地大致可见）
            let max_r = game_core::world::START_RADIUS as f32 * CAM_MAX_R;
            let r = (self.cam.x * self.cam.x + self.cam.y * self.cam.y).sqrt();
            if r > max_r {
                let k = max_r / r;
                self.cam.x *= k;
                self.cam.y *= k;
            }

            // 镜头跟随开关（默认 `2`，可在「按键设置」改）；
            // 手动操作优先级高于开关（同一帧平移 → 直接解除，不会被 `2` 重新打开）。
            let was_follow = self.cam_follow;
            self.cam_follow = next_cam_follow(
                self.cam_follow,
                self.bind_just(ctx, local_settings::BindAction::CamFollow),
                manual,
            );
            if self.cam_follow != was_follow {
                eprintln!("[camera] 跟随自身 -> {}", self.cam_follow);
            }
            // 跟随自身：每帧把相机中心贴到自己身上（**缩放不解除**；平移/中键拖拽/回中心解除）。
            if self.cam_follow {
                if let Some(p) = self.world.players.get(self.self_index() as usize) {
                    self.cam = Point2 {
                        x: p.pos.x.to_num::<f32>(),
                        y: p.pos.y.to_num::<f32>(),
                    };
                }
            }
        }

        // 世界 (0,0) 在屏幕上的位置：屏幕中心 - 相机中心*scale
        self.offset.x = sw / 2.0 - self.cam.x * self.scale;
        self.offset.y = sh / 2.0 - self.cam.y * self.scale;
        Ok(())
    }

    /// 屏幕坐标 → 世界坐标。
    fn screen_to_world(&self, x: f32, y: f32) -> Vec2 {
        Vec2::new(
            Fix64::from_num((x - self.offset.x) / self.scale),
            Fix64::from_num((y - self.offset.y) / self.scale),
        )
    }

    /// 学习阶段交互：
    /// - 按字母键 → 选中该键对应的技能树（learn_tree_key）
    /// - 按数字键 1..N → 选中树里第 N 个技能查看详情（不直接购买，与点击行为一致）
    /// - 按 `=` → 购买/升级当前选中的技能（第一次是购买，之后是升级）
    /// - 按 `B` → 切换当前选中技能的形态
    // 判断某字符键是否刚被按下（大小写不敏感：Caps Lock / Shift 下字母也能匹配，如选树按 c 时 Caps Lock 收 `C` 也能命中）。
    fn editing_text(&self) -> bool {
        #[cfg(feature = "steam")]
        { self.text_focus().is_some() }
        #[cfg(not(feature = "steam"))]
        { false }
    }

    fn char_just(&self, ctx: &Context, s: &str) -> bool {
        use ggez::input::keyboard::Key;
        if self.editing_text() {
            return false;
        }
        ctx.keyboard.is_logical_key_just_pressed(&Key::Character(s.to_lowercase().into()))
            || ctx.keyboard.is_logical_key_just_pressed(&Key::Character(s.to_uppercase().into()))
            || self.ime_shortcuts.presses.iter().any(|key| s.eq_ignore_ascii_case(key.encode_utf8(&mut [0; 4])))
    }

    /// 判断某字符键是否被**按住**（大小写不敏感）。
    fn char_pressed(ctx: &Context, s: &str) -> bool {
        use ggez::input::keyboard::Key;
        ctx.keyboard.is_logical_key_pressed(&Key::Character(s.to_lowercase().into()))
            || ctx.keyboard.is_logical_key_pressed(&Key::Character(s.to_uppercase().into()))
    }

    fn selected_shop_skill(&self) -> Option<SkillId> {
        self.learn_tree_key?.tree().skills_in_tree().get(self.learn_skill_index?).copied()
    }

    /// 学习期的鼠标点击采用上一次绘制时记录的操作。
    fn poll_shop_ui(&mut self, ctx: &Context) {
        self.poll_learning(ctx);
        self.poll_growth_buy(ctx);
        self.poll_shop(ctx);
        if ctx.mouse.button_just_pressed(ggez::input::mouse::MouseButton::Left) {
            self.learn_dispatch_click(ctx);
        }
    }

    fn learn_dispatch_click(&mut self, ctx: &Context) {
        let m = ui::mouse_design(ctx);
        let hits = self.learn_hitboxes.hits_at(m);
        for action in hits {
            match action {
                LearnAction::Page(i) => {
                    self.learn_page = i;
                }
                LearnAction::Tree(k) => {
                    self.learn_tree_key = Some(k);
                    self.learn_page = 0;
                    self.learn_skill_index = None;
                }
                LearnAction::Skill(i) => {
                    // 点击技能名称 = 选中查看详情（不直接购买）：先看描述/二形态再决定买不买
                    self.learn_skill_index = Some(i);
                }
                LearnAction::Order(order) => self.submit_shop_order(order),
                LearnAction::ShopSelect(id) => {
                    // 单击列表行只选中看详情（不直接买卖）；按 `=`/退格 或点详情按钮才执行。
                    self.learn_shop_sel = Some(id);
                }
                LearnAction::Mastery(kind) => {
                    // 成长页：单击选中；按 `=` 才购买。
                    self.learn_growth_sel = Some(kind);
                }
                LearnAction::Category(cat) => {
                    self.shop_category = cat;
                    self.shop_scroll = 0;
                    // 清掉选中：换分类后原选中行可能已不在列表里，留着会让「确认」作用到看不见的行。
                    self.learn_shop_sel = None;
                }
            }
        }
    }

    fn poll_learning(&mut self, ctx: &Context) {
        use ggez::input::keyboard::Key;
        let me = self.self_index();

        // K/L：直达商店 / 成长。技能页不再是页签，由技能键或左栏技能槽进入。
        for (lp, ch) in [(1u8, "k"), (2u8, "l")] {
            if self.char_just(ctx, ch) {
                self.learn_page = lp;
            }
        }

        // F2/F3：K/L 的隐藏别名；F1 已随技能页一起移除。
        for (lp, named) in [
            (1u8, winit::keyboard::NamedKey::F2),
            (2u8, winit::keyboard::NamedKey::F3),
        ] {
            if ctx.keyboard.is_logical_key_just_pressed(&Key::Named(named)) {
                self.learn_page = lp;
            }
        }

        // 技能键：**任意页**直接切到对应技能树详情（不再需要先按 J）。
        // 与学习页固定键/学习期动作重叠时跳过 → 固定/动作优先（自定义键仍遵守此规则）。
        for key in game_core::skill::CastKey::ALL {
            let letter = self.local_settings.skill_key(key.as_u32() as usize);
            if self.learn_key_taken(letter) {
                continue;
            }
            if self.char_just(ctx, &letter.to_string()) {
                let Some(quick) = learn_tree_for_letter(letter, &self.local_settings.skill_keys) else {
                    continue;
                };
                eprintln!("[learn] quick select tree '{letter}' (key=Key::Character)");
                self.learn_page = 0;
                self.learn_tree_key = Some(quick);
                self.learn_skill_index = None;
            }
        }

        if self.learn_page != 0 {
            return;
        }

        let learn_key = self.learn_tree_key;

        // 数字键：选中树里的第 N 个技能查看详情（不直接购买，与鼠标点击行为一致）
        if let Some(key) = learn_key {
            for (i, skill) in key.tree().skills_in_tree().iter().enumerate() {
                let digit = char::from(b'1' + i as u8); // '1','2',...
                if ctx
                    .keyboard
                    .is_logical_key_just_pressed(&Key::Character(digit.to_string().into()))
                {
                    self.learn_skill_index = Some(i);
                    eprintln!("[learn] select tree={} digit='{}' -> {}", key.letter(), digit, game_core::skill::DefTable::def(*skill).name);
                }
            }
        }

        // Both shortcuts use the same offers as the buttons. A form change
        // targets a specific form, so a duplicate cannot toggle it back.
        let Some(skill) = self.selected_shop_skill() else { return };
        if self.confirm_just(ctx) {
            if let Some(order) = Offers::for_player(&self.meta, me).and_then(|o| o.skill(skill)) {
                self.submit_shop_order(order);
            }
        }
        if self.bind_just(ctx, local_settings::BindAction::FormSwitch) {
            if let Some(order) = Offers::for_player(&self.meta, me).and_then(|o| o.form(skill)) {
                self.submit_shop_order(order);
            }
        }
    }

    fn poll_growth_buy(&mut self, ctx: &Context) {
        // 成长页：数字 1-4 **只选中**（看详情）；`=`/回车 才确认购买（与技能页一致）。
        // 注：这里**不接** `U` —— `U` 是大厅的「就绪」键（见 draw_steam_lobby 一带），
        // 曾在注释里被误写成成长页可用，属于「注释承诺 ≠ 实际绑定」。
        if self.learn_page != 2 {
            return;
        }
        use ggez::input::keyboard::Key;
        let me = self.self_index();
        for i in 0..game_core::shop::MasteryKind::ALL.len() {
            let digit = char::from(b'1' + i as u8).to_string();
            if ctx.keyboard.is_logical_key_just_pressed(&Key::Character(digit.into())) {
                self.learn_growth_sel = Some(i);
            }
        }
        if self.confirm_just(ctx) {
            if let Some(order) = self.learn_growth_sel.and_then(|i| Offers::for_player(&self.meta, me)?.research(i)) {
                self.submit_shop_order(order);
            }
        }
    }

    /// 商店页行列表（**每家族/单体一行**，受左栏分类筛选）。
    ///
    /// 行只描述物品本身（名称 + 当前档 → 目标档 + 价格），**不再带 `[买]`/`[卖]` 前缀**；
    /// 买卖动作改由选中后的详情报里的两个按钮（各带快捷键 + 禁用态）承担，
    /// 与技能页「列表 + 详情」的交互一致。绘制与键盘选择共用同一构造。
    fn shop_rows(
        me: &game_core::meta::PlayerProfile,
        category: u8,
    ) -> Vec<ShopRow> {
        let mut rows: Vec<ShopRow> = Vec::new();
        for e in game_core::item::shop_category_entries(category, &me.items) {
            let buy = e.target;
            let sell = e.owned;
            // 描述优先展示可购买目标（未购/可升级时玩家最关心升到哪），否则展示已持有物。
            let desc = buy.or(sell).map(|id| id.def().desc).unwrap_or("");
            let label = match (sell, buy) {
                (Some(cur), Some(t)) => format!("{} → {}  {}G", i18n::t(cur.def().name), i18n::t(t.def().name), t.def().cost),
                (Some(cur), None) => i18n::tf("{name}  （已满级）", &[("name", i18n::t(cur.def().name).to_string())]),
                (None, Some(t)) => format!("{}  {}G", i18n::t(t.def().name), t.def().cost),
                (None, None) => i18n::tf("{name}  （不可购买）", &[("name", i18n::t(e.family.name_zh()).to_string())]),
            };
            rows.push(ShopRow { label, buy, sell, desc });
        }
        rows
    }

    /// 不能购买该行的原因；`None` = 可购买。绘制时据此把「购买」按钮置灰并写明原因。
    fn shop_buy_block(
        me: &game_core::meta::PlayerProfile,
        row: &ShopRow,
    ) -> Option<&'static str> {
        let Some(target) = row.buy else { return Some("已满级") };
        // 同家族升级是替换而非新增，不受物品栏容量限制（对齐 buy_item 内部逻辑）。
        let same_family = row.sell.is_some();
        if !same_family && me.items.len() >= me.inventory_slots() {
            return Some("背包已满");
        }
        if me.gold < target.def().cost {
            return Some("金币不足");
        }
        None
    }

    /// 列表高亮 / 详情选中的**同一判定**：选中值命中该行买或卖任一动作即算选中。
    ///
    /// 必须与 `ShopRow::contains` 一致，否则会出现「升级后同一行不再高亮」（只比买入目标才会）。
    fn shop_row_selected(row: &ShopRow, sel: Option<game_core::item::ItemId>) -> bool {
        sel.is_some_and(|id| row.contains(id))
    }

    /// 卖出快捷键和详情按钮都只出售选中家族里当前持有的物品。
    fn shop_sell_target(
        rows: &[ShopRow],
        sel: Option<game_core::item::ItemId>,
    ) -> Option<game_core::item::ItemId> {
        let selected = sel?;
        rows.iter().find(|row| row.contains(selected)).and_then(|row| row.sell)
    }

    /// 成长页：某精通当前等级。
    fn mastery_level(me: &game_core::meta::PlayerProfile, kind: usize) -> u8 {
        game_core::shop::MasteryKind::ALL[kind].level(me)
    }

    /// 不能购买该精通的原因；`None` = 可购买。绘制时据此把按钮置灰并写明原因。
    fn mastery_block(me: &game_core::meta::PlayerProfile, kind: usize) -> Option<&'static str> {
        if Self::mastery_level(me, kind) >= game_core::meta::Mastery::CAPS[kind] {
            return Some("已满级");
        }
        if me.gold < me.mastery_cost(kind) {
            return Some("金币不足");
        }
        None
    }

    /// M3 商店（学习期，§3 改造）：左栏三大类，B/N/M 切换；右栏当前类明细，
    /// 数字键 1..9/0/- 购买可见窗口条目；持有同家族低档时为「升级」（buy_item 内替换）。
    fn poll_shop(&mut self, ctx: &Context) {
        use ggez::input::keyboard::Key;
        if self.learn_page != 1 {
            return;
        }
        let me = self.self_index();

        // B/N/M（默认，可在「按键设置」改）：切换三大类（§3），切换时重置滚动。
        for i in 0..3usize {
            if self.bind_just(ctx, local_settings::BindAction::ShopCat(i)) {
                self.shop_category = i as u8;
                self.shop_scroll = 0;
                self.learn_shop_sel = None; // 换分类后原选中可能已不在列表里
            }
        }

        // 行列表（买 + 卖两区）——与绘制共用 `shop_rows`。
        // 098c `bD` 实证：家族式进化，不允许跳档。
        let rows = match self.meta.profiles.iter().find(|p| p.player_id == me) {
            Some(pr) => Self::shop_rows(pr, self.shop_category),
            None => return,
        };

        // 滚动：↑↓ / PageUp-PageDown。可见行数与绘制一致（= 数字键个数 10）。
        let max_rows = 10usize;
        let max_scroll = rows.len().saturating_sub(max_rows);
        if ctx.keyboard.is_logical_key_just_pressed(&Key::Named(winit::keyboard::NamedKey::PageDown)) {
            self.shop_scroll = self.shop_scroll.saturating_add(max_rows).min(max_scroll);
        }
        if ctx.keyboard.is_logical_key_just_pressed(&Key::Named(winit::keyboard::NamedKey::PageUp)) {
            self.shop_scroll = self.shop_scroll.saturating_sub(max_rows);
        }
        if ctx.keyboard.is_logical_key_just_pressed(&Key::Named(winit::keyboard::NamedKey::ArrowDown)) {
            self.shop_scroll = self.shop_scroll.saturating_add(1).min(max_scroll);
        }
        if ctx.keyboard.is_logical_key_just_pressed(&Key::Named(winit::keyboard::NamedKey::ArrowUp)) {
            self.shop_scroll = self.shop_scroll.saturating_sub(1);
        }

        let keys = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"];
        // 数字键：只**选中**对应行（看详情）；买/卖需按 `=`/退格 或点详情按钮（与技能页一致）。
        for (i, k) in keys.iter().enumerate() {
            let pressed = self.char_just(ctx, k);
            if !pressed {
                continue;
            }
            let Some(row) = rows.get(self.shop_scroll + i) else {
                continue;
            };
            self.learn_shop_sel = row.select_id();
        }
        // 退格 / Delete 与详情按钮使用同一选中行。
        if self.sell_just(ctx) {
            match Self::shop_sell_target(&rows, self.learn_shop_sel) {
                Some(sid) => {
                    eprintln!("[shop] 退格：卖出 {}", sid.def().name);
                    if let Some(offers) = Offers::for_player(&self.meta, me) {
                        self.submit_shop_order(offers.order(ShopCommand::SellItem(sid)));
                    }
                }
                None => {
                    eprintln!("[shop] 未卖出：请先选中已持有的物品");
                }
            }
        }
        // `=`/回车：只走**购买/升级**（行无购买目标时提示，不误卖出）。
        if self.confirm_just(ctx) {
            let row = self
                .learn_shop_sel
                .and_then(|sel| rows.iter().find(|r| r.contains(sel)));
            match row.and_then(|r| r.buy) {
                Some(t) => {
                    if let Some(offers) = Offers::for_player(&self.meta, me) {
                        self.submit_shop_order(offers.order(ShopCommand::BuyItem(t)));
                    }
                }
                None => eprintln!("[shop] 该物品已满级，无法购买（按退格可卖出）"),
            }
        }
    }

    /// 本局进行中：结算击杀、名次，进入学习阶段。
    fn settle_round(&mut self) {
        settle_round(&mut self.world, &mut self.meta);
    }

    #[cfg(feature = "steam")]
    fn finish_steam_battle_frame(&mut self, seq: u64, deathmatch_finished: bool) -> bool {
        if deathmatch_finished {
            logging::log(&format!(
                "[round] steam_deathmatch_finished terminal_seq={seq} scores={:?}",
                self.meta.profiles.iter().map(|p| (p.player_id, p.score)).collect::<Vec<_>>()
            ));
            return true;
        }
        if !is_steam_round_terminal_frame(&self.world, &self.meta) {
            return false;
        }
        // Capture the terminal battle frame before settlement switches to Learning or Finished.
        // The next draw advances the presentation clock and sees the already sampled health and deaths.
        self.update_presentation(0.0);
        settle_steam_round_frame(&mut self.world, &mut self.meta, seq)
    }

    /// 进入下一局前：把玩家的技能等级从档案同步到世界，并重置世界。
    fn teardown_round_end(&mut self) {
        // 诊断：同步前本端 profiles 技能等级（局间技能同步关键）。
        eprintln!("[teardown] profiles pre: {:?}", self.meta.profiles.iter().map(|pr| (pr.player_id, pr.skill_levels.clone())).collect::<Vec<_>>());
        // 把 meta.profiles 全量同步到 world.players，使所有端下一局的技能等级/精通/形态/物品一致。
        // （联网下 profiles 已经由 host 广播的完整配置统一；单机下按本地各玩家档案设置。）
        // 注：精通与形态也必须在此回灌——它们只在本机被直接写进 `world.players`，
        // 若漏同步，第二局起两端 `state_hash` 会不一致（client 报 desync）。
        prepare_battle_world(&mut self.world, &self.meta);
        eprintln!("[teardown] world post: {:?}", self.world.players.iter().enumerate().map(|(i, p)| (i as u32, p.skill_levels.to_vec())).collect::<Vec<_>>());
        if uses_steam_round_boundary(self.steam_active(), &self.world, &self.meta)
            && self.world.round_number != self.present_round
        {
            // Start the next round's sampling before a fast client can apply frames without a draw.
            self.reseed_round_presentation();
        }
        if self.app == AppState::Solo {
            apply_training_settings(&mut self.world, &self.local_settings);
            self.bot_cast_wait.clear();
        }
        self.clear_match_transient_input();
        self.accumulator = 0.0;
    }

    /// 把 host 广播的完整玩家配置（`PlayerCfgAll` entries）应用回本地 `meta.profiles`。
    fn apply_player_cfgs(&mut self, entries: &[(u8, Vec<u8>)]) {
        let pids: Vec<u32> = self.meta.profiles.iter().map(|pr| pr.player_id).collect();
        for (player_index, bytes) in entries {
            match game_core::progress::PlayerConfig::decode(bytes) {
                Some(cfg) => {
                    if let Some(profile) = self.meta.profiles.iter_mut().find(|pr| pr.player_id == *player_index as u32) {
                        let before: Vec<u32> = profile.skill_levels.clone();
                        let before_binds: Vec<Option<u32>> = profile.key_slots.iter().map(|s| s.map(|x| x.as_u32())).collect();
                        cfg.apply_to(profile);
                        eprintln!("[cfg-sync] applied idx={} -> pid={} skill {:?}->{:?} binds {:?}->{:?}", player_index, profile.player_id, before, profile.skill_levels, before_binds, profile.key_slots.iter().map(|s| s.map(|x| x.as_u32())).collect::<Vec<_>>());
                    } else {
                        eprintln!("[cfg-sync] WARN no profile matches idx={player_index} (pids={pids:?}) [game 技能同步若缺这段说明 profile 匹配失败]");
                    }
                }
                None => eprintln!("[cfg-sync] WARN decode fail idx={} len={}", player_index, bytes.len()),
            }
        }
    }

    /// 分队/国王模式（B6 队伍色判定）：两队或国王模式 → 玩家按队伍着色。
    fn world_king_or_teams(&self) -> bool {
        self.world.mode == 4 || self.world.players.iter().any(|p| p.team as u32 != p.id)
    }

    /// 当前场次的完整 `MatchConfig`（host 建房设定 / client 从大厅元数据读取后两端一致）。
    ///
    /// **唯一真值源是 `self.match_cfg`（房间设置）**：不再从 `match_*` 标量逐项重建 —— 那会丢掉
    /// 未逐项搬运的字段（击杀/助攻/胜利/伤害金、得分、倍率、首轮时长…），
    /// 导致“房间里改了、开局却没生效”（S1）。
    #[cfg(feature = "steam")]
    fn match_config(&self) -> game_core::meta::MatchConfig {
        authored_match_cfg(&self.match_cfg, self.match_teams)
    }

    /// 对局开始时把 world 与 meta 重建为“本局参与玩家数” `p`（不满员时两端角色数量由此一致）：
    /// 参与者被收缩为连续 player 0..p-1（`self.steam_my_index` 由调用方同步更新）。首局开局用 seed 从零建。
    #[cfg(feature = "steam")]
    fn stage_world_for_participants(&mut self, p: usize, seed: u64) {
        (self.world, self.meta) = initial_steam_state(p, seed, self.match_mode, self.match_regen, self.match_config());
        self.reseed_presentation();
        eprintln!("[steam] staged world for {p} participant player(s)");
    }

    /// 该技能当前是否可直接施法或排队，以及冷却是否在预输入余量内。
    /// 帧同步有固有延迟（本地世界可能落后权威若干帧），故留一小撮 lead，而非严格 == 0。
    fn skill_cast_ready(&self, skill: SkillId, queued: bool) -> bool {
        let me = self.self_index() as usize;
        let skill = skill.with_role_override(self.world.f_override.get(me).copied().flatten());
        self.world
            .players
            .get(me)
            .map(|p| {
                let followup = (skill == SkillId::Shadow && p.shadow_anchor.is_some())
                    || (skill == SkillId::Blink2 && p.blink2_window.is_some());
                (queued || (!cast_control_blocks(p, skill)
                    && if followup { !p.caster.is_busy() } else { p.caster.can_start_cast(skill) }))
                    && p.caster.cooldown_remaining(skill) <= Fix64::from_num(CAST_READY_LEAD_SECS)
            })
            .unwrap_or(false)
    }

    /// 点目标技能的「施法射程」与「落点影响范围」指示（瞄准线显示用）：
    /// 返回 (max_dist, radius)。max_dist = 射程（超程截断），radius = 落点 AoE 半径（>0 画圈）。
    /// 射程优先取 growth 按等级的 stats；098b 名册弹体类用 effect 常量（speed×life / range / blast）。
    fn skill_aim_hint(&self, skill: SkillId) -> (Fix64, Fix64) {
        let def = game_core::skill::DefTable::def(skill);
        let Some(p) = self.world.players.get(self.self_index() as usize) else {
            return (Fix64::ZERO, Fix64::ZERO);
        };
        let level = p.skill_level(skill);
        let alt = p.form_of(skill);
        let max_dist = game_core::skill::cast_max_distance(skill, alt, level, p.mastery[2] as u32)
            .unwrap_or(Fix64::ZERO);
        let mut radius = match def.effect {
            game_core::skill::SkillEffect::Warlock098b { blast, .. } => blast.unwrap_or(Fix64::ZERO),
            game_core::skill::SkillEffect::W098bNova { radius, .. } => radius,
            _ => Fix64::ZERO,
        };
        // 陨石爆炸半径由 world.rs 的 DelayedBlast 自己算（210*sqrt(1+.25*范围精通)），这里同步显示。
        if skill == SkillId::S008 && !alt {
            let xi = p.mastery[1] as f64;
            radius = Fix64::from_num(210.0 * (1.0 + 0.25 * xi).sqrt());
        }
        (max_dist, radius)
    }

    /// 每帧统一轮询输入（键盘 + 鼠标都用 ggez 的 just-pressed 边沿检测）。
    fn poll_input(&mut self, ctx: &Context) {
        use ggez::input::keyboard::Key;
        use ggez::input::mouse::MouseButton;

        // 退出菜单打开时暂停本地战斗输入；世界仍按权威帧推进（见 EXIT_MENU_RECONNECT_PLAN.md §4.2）。
        if self.escape_menu {
            return;
        }
        // Solo training: F5 resets the arena without leaving the match.
        if self.app == AppState::Solo
            && self.meta.phase == game_core::meta::MatchPhase::Fighting
            && ctx.keyboard.is_logical_key_just_pressed(&Key::Named(winit::keyboard::NamedKey::F5))
        {
            self.training_reset();
            return;
        }

        // 玩家档案（本帧只读绑定的技能）
        let me = self.self_index();
        if self.world.players.get(me as usize).is_some_and(|p| !p.alive) {
            return;
        }
        let bound_for = |key: game_core::skill::CastKey| -> Option<SkillId> {
            self.meta
                .profiles
                .iter()
                .find(|pr| pr.player_id == me)
                .and_then(|p| p.bound_skill(key))
        };

        // shift 按住 = 预排队列模式（winit ModifiersState::shift_key()）。
        let shift = ctx.keyboard.active_modifiers.shift_key();

        // 1) 技能键：按下 → 施放该键绑定的技能（shift 时入列）
        // 注意：winit 对 shift+字母会给大写逻辑字符，故按大小写都匹配，否则 shift+技能无法触发。
        for key in game_core::skill::CastKey::ALL {
            let letter = self.local_settings.skill_key(key.as_u32() as usize);
            let just = self.char_just(ctx, letter.encode_utf8(&mut [0; 4]));
            if just {
                if let Some(skill) = bound_for(key) {
                    // 链激活：Y 槽切到 S031（L1 Release / L2 Induce）——098c 隐藏 S019、显示 S031。
                    if skill == SkillId::S019 && self.chain_active_for_me() {
                        self.pending_cast = Some((SkillId::S031, None));
                        continue;
                    }
                    // 冷却门控：CD 剩余 > 预输入余量时不响应（不显示瞄准/不施法），避免 CD 中按字母出现瞄准线误导。
                    if !self.skill_cast_ready(skill, shift) {
                        continue;
                    }
                    if game_core::skill::DefTable::def(skill).needs_point {
                        if shift {
                            self.player_target = None; // 队列操作：放弃即时移动目标，避免覆盖队列移动
                        }
                        self.skill_aim.select(skill, shift);
                    } else if shift {
                        self.player_target = None;
                        self.queued_cmds.push_back(game_core::player::Cmd::Cast(skill, None));
                    } else {
                        self.pending_cast = Some((skill, None)); // 无需目标，直接施放
                    }
                }
            }
        }
        // S（默认，可在「按键设置」改）：停止移动 + 清空 shift 预输入（含 World 里的队列）
        let stop = local_settings::BindAction::Stop;
        if self.bind_pressed(ctx, stop) || self.ime_shortcuts.stop_pressed(self.local_settings.bind_key(stop)) {
            self.player_target = None;
            self.skill_aim.cancel();
            self.pending_cast = None;
            self.queued_cmds.clear();
            self.pending_clear_signal = true; // 让 World 也清空其命令队列
            self.pending_stop_signal = true;  // 让 World 停止当前移动
        }

        // 2) 左键：确认点目标技能（cursor 位置作为落点）
        if ctx.mouse.button_just_pressed(MouseButton::Left) {
            let m = ui::mouse_design(ctx);
            let world = self.screen_to_world(m.x, m.y);
            if let Some((skill, mode)) = self.skill_aim.take() {
                self.player_target = None;
                match mode {
                    AimMode::Immediate => {
                        self.pending_cast = Some((skill, Some(world)));
                    }
                    AimMode::Queued => self.queued_cmds.push_back(game_core::player::Cmd::Cast(skill, Some(world))),
                }
            }
        }

        // 3) 右键：设置移动目标（shift 时入列；普通右键即时移动会打断队列）
        if ctx.mouse.button_just_pressed(MouseButton::Right) {
            self.skill_aim.cancel();
            self.pending_cast = None;
            self.pending_phoenix_order = true;
            let m = ui::mouse_design(ctx);
            let world = self.screen_to_world(m.x, m.y);
            if shift {
                self.player_target = None; // 放弃即时移动，改为排队列
                self.queued_cmds.push_back(game_core::player::Cmd::Move(world));
            } else {
                self.queued_cmds.clear(); // 普通即时移动：打断并清空之前排的队列
                self.pending_clear_signal = true; // 也让 World 清空其队列
                self.player_target = Some(world);
                self.player_target_accepted = false; // 新目标：重新等待世界接受
            }
        }
    }

    /// 本局运行模式已并入 `AppState`（主菜单 / Solo / 局域网主机 / 局域网加入）。
    /// Steam 模式是否激活（host 或 client 任一）。默认构建恒 false。
    fn steam_active(&self) -> bool {
        #[cfg(feature = "steam")]
        {
            self.steam_active
        }
        #[cfg(not(feature = "steam"))]
        {
            false
        }
    }

    #[cfg(feature = "steam")]
    fn unified_active(&self) -> bool {
        #[cfg(feature = "unified-ffa")]
        { self.unified.is_some() || (self.steam_rejoin_handshaking && self.unified_away.is_some()) }
        #[cfg(not(feature = "unified-ffa"))]
        { false }
    }

    // World 和档案在购物截止时已准备好，但战斗输入与 HUD 还要等过渡结束。
    fn shop_transition_active(&self) -> bool {
        self.steam_active()
            && (self.net_cfg != NetCfgSync::Idle || self.unified_transition_seconds().is_some())
    }

    fn combat_ui_active(&self) -> bool {
        self.meta.phase == MatchPhase::Fighting && !self.shop_transition_active()
    }

    fn unified_transition_seconds(&self) -> Option<f64> {
        #[cfg(feature = "unified-ffa")]
        { self.unified.as_ref()?.transition_seconds(&self.meta) }
        #[cfg(not(feature = "unified-ffa"))]
        { None }
    }

    /// 本机玩家在该次对局中的序号：单机/host 恒为 0，加入者为握手分配到的 `my_index`；Steam 用大厅槽位。
    fn self_index(&self) -> u32 {
        #[cfg(feature = "steam")]
        if self.steam_active {
            return self.steam_my_index as u32;
        }
        match &self.net_link {
            Some(l) => l.my_index() as u32,
            None => self.lan_my_index as u32,
        }
    }

    /// 本机玩家当前是否有激活的锁链（S019）—— 决定 Y 键路由到 S031（098c 隐藏 S019/显示 S031）。
    ///
    /// 包括**已吸附的 Tether**与**飞行中的链弹**：098c `uc`/`Uc` 在施法瞬间就切到 S031，
    /// 飞行途中按 Y = S031(L1) Release = 取消在途链弹。
    fn chain_active_for_me(&self) -> bool {
        let me = self.self_index();
        self.world.projectiles.iter().any(|p| match &p.kind {
            game_core::world::ProjectileKind::Tether { owner, .. } => *owner == me,
            game_core::world::ProjectileKind::W098b { on_hit, .. } => {
                p.owner == me
                    && matches!(
                        on_hit,
                        game_core::skill::W098bOnHit::ChainPull | game_core::skill::W098bOnHit::RedChain
                    )
            }
            _ => false,
        })
    }

    /// 玩家显示名：联网时优先用 Steam 昵称（roster 以 slot==player_id 对齐），否则回退「玩家{id}」。
    fn player_label(&self, player_id: u32) -> String {
        #[cfg(feature = "steam")]
        if let Some((_, name, _)) = self
            .steam_roster
            .iter()
            .find(|(slot, _, _)| *slot as u32 == player_id)
        {
            if !name.is_empty() {
                return name.clone();
            }
        }
        i18n::tf("玩家{id}", &[("id", player_id.to_string())])
    }

    /// 生成「本机玩家最终配置快照」的编码字节（学习阶段结束/就绪时上报给 host）。
    fn local_player_cfg(&self) -> Vec<u8> {
        let me = self.self_index();
        match self.meta.profiles.iter().find(|pr| pr.player_id == me) {
            Some(p) => game_core::progress::PlayerConfig::from_profile(p).encode(),
            None => Vec::new(), // 异常：不应发生；空配置
        }
    }

    /// 生成本（本机玩家）这一帧要下达的命令（移动 / 施法 / shift 队列 / 清队 / 停止）。
    /// 单机模式把它放到 `PLAYER_ID`；联网模式由 `NetLink` 上行给 host、按我的序号归位。
    fn local_player_input(&mut self) -> PlayerInput {
        let me = self.self_index() as usize;
        let player = self.world.players.get(me);
        if player.is_some_and(|p| !p.alive) {
            self.clear_match_transient_input();
            return PlayerInput::default();
        }
        // 退出菜单打开：本地不上行任何输入（改用默认占位），避免菜单期间误施法/误移动（仅多人；单机已整帧暂停）。
        if self.escape_menu {
            return PlayerInput::default();
        }
        if let (Some(player), Some((skill, _))) = (player, self.pending_cast) {
            let skill = skill.with_role_override(self.world.f_override.get(me).copied().flatten());
            if cast_control_blocks(player, skill) {
                self.pending_cast = None;
            }
        }
        let set_target = self.player_target;
        // 锁链附加（S031）不会进入 is_busy，只采样一次，由房主的离散动作缓冲保留。
        // 其他施法与移动都是**持续电平量**：在「施法被世界接受」（自己角色进入 is_busy）前持续重发，
        // 由 `note_self_cast` 在接受的那一帧清除。这样：
        //   - 帧同步下不会因 host 输入缓存覆盖而丢失施法指令（否则要点多次/迟滞，同移动 take 的回归）；
        //   - 施法一旦被接受立即清，冷却归零不会自动重放（问题 2）。
        let cast = sample_pending_cast(&mut self.pending_cast);
        let queued = self.queued_cmds.drain(..).collect();
        let clear_queue = self.pending_clear_signal;
        let stop_move = self.pending_stop_signal;
        let phoenix_order = self.pending_phoenix_order;
        self.pending_phoenix_order = false;
        self.pending_clear_signal = false;
        self.pending_stop_signal = false;
        PlayerInput {
            set_target,
            cast,
            queued,
            clear_queue,
            stop_move,
            phoenix_order,
        }
    }

    /// 推进世界一步，并在推进前记下各玩家位置（供绘制插值使用）。
    /// 所有 `world.step` 调用点都走这里，保证 `prev_player_pos` 与最近的两次 sim 状态对应。
    fn step_sim(&mut self, inputs: Vec<game_core::world::PlayerInput>, dt: Fix64) {
        self.prev_player_pos = self.world.players.iter().map(|p| p.pos).collect();
        self.world.step(inputs, dt);
    }

    /// 「右键目标是否应清除（停止每帧重发）」的纯判定。
    ///
    /// 仅当：已接受过该目标（`accepted`）、**当前未处于强制位移/冲刺**（`in_control`/`dashing` 均为假）、
    /// 且角色已到达目标附近时，才返回 true。
    ///
    /// 关键：世界把 `move_target` 置 `None` 的原因不止“到达”（还有定身/施法/位移/停止），
    /// **不能仅凭 `move_target==None` 就清**——否则击退/位移会把玩家的移动指令永久清掉。
    /// 098c 语义：被击退后应继续走向原目标。
    /// 判断本 tick 的位移线段 `p0 -> p1` 是否经过目标点附近（用于冰面滑过目标）。
    fn segment_hits_point(p0: Vec2, p1: Vec2, target: Vec2, tol: Fix64) -> bool {
        if tol < Fix64::ZERO {
            return false;
        }
        let seg = p1 - p0;
        let len2 = seg.length_squared();
        let tol2 = tol * tol;
        if len2 <= Fix64::from_num(1.0 / 65536.0) {
            return (target - p0).length_squared() <= tol2;
        }
        let t = ((target - p0).dot(seg) / len2).max(Fix64::ZERO).min(Fix64::ONE);
        let closest = p0 + seg * t;
        (target - closest).length_squared() <= tol2
    }

    fn should_clear_player_target(
        accepted: bool,
        in_control: bool,
        dashing: bool,
        prev_pos: Vec2,
        pos: Vec2,
        target: Vec2,
    ) -> bool {
        if !accepted || in_control || dashing {
            return false;
        }
        // 用“本 tick 位移线段是否穿过目标附近”判定，而不是固定距离：
        // 冰面到达时世界只清 `move_target`、不刹车（继续滑行），一 tick 可能越过目标；
        // 线段判定能准确识别“确实经过”，又不会在施法/击退打断时误清。
        Self::segment_hits_point(prev_pos, pos, target, Fix64::from_num(PLAYER_TARGET_ARRIVE_EPS))
    }

    /// 每次世界推进后调用一次：若本机角色**刚进入**施法（前摇/后摇开始），清除待发送的移动目标。
    ///
    /// 这是"精确版"实现：`player_target` 保持电平量（每帧重发，不会在帧同步输入缓存下丢失），
    /// 只在施法真正开始的这一帧（`is_busy` 的 false→true 边沿）清一次 →
    /// 施法结束（前摇结束进后摇后）不再自动走向旧目标（问题 1）；且施法失败
    /// （冷却中，`is_busy` 仍为 false）时角色不停下。用 `is_busy` 而非 `is_windup`，
    /// 能覆盖零前摇技能（Windup 一帧即转 Recovery，`is_windup` 永不成立）。
    fn note_self_cast(&mut self) {
        let me = self.self_index();
        let player = self.world.players.get(me as usize);
        // Clear on the authoritative death frame, including when catch-up applies
        // both death and revival before the next input poll.
        if player.is_some_and(|p| !p.alive) {
            self.clear_match_transient_input();
            return;
        }
        let busy = player.is_some_and(|p| p.caster.is_busy());
        if busy && !self.self_was_busy {
            self.player_target = None;
        }
        let role_override = self.world.f_override.get(me as usize).copied().flatten();
        if player.is_some_and(|player| settle_pending_cast(&mut self.pending_cast, player, role_override)) {
            self.player_target = None;
        }
        self.self_was_busy = busy;
        // 到达清除（回归修复）：`player_target` 是电平量（每帧重发，防帧同步输入缓存丢指令），
        // 到位后若仍每帧重发，一旦被击退/位移，角色会自己走回旧目标 → 到位即停发。
        // **但不能只看「世界 `move_target` 变 None」**：世界清目标还有定身/施法/位移/停止等原因，
        // 一律当到达会把“移动指令”误清（尤其击退后）；故改用 `should_clear_player_target`：
        // 只在「已接受过 + 未处于强制位移/冲刺 + 已到达目标附近」时才清。
        if let Some(t) = self.player_target {
            if let Some(p) = self.world.players.get(me as usize) {
                if p.move_target.is_some() {
                    self.player_target_accepted = true;
                } else {
                    let prev = self
                        .prev_player_pos
                        .get(me as usize)
                        .copied()
                        .unwrap_or(p.pos);
                    if Self::should_clear_player_target(
                        self.player_target_accepted,
                        p.control.is_some(),
                        p.dash_active,
                        prev,
                        p.pos,
                        t,
                    ) {
                        self.player_target = None;
                        self.player_target_accepted = false;
                    }
                }
            }
        }
    }

    /// 靶子/机器人的确定性 AI：为**非本机**槽位生成移动输入（`set_target`）。
    ///
    /// 行为由 `local_settings.training_move` 控制：
    /// - `Still`：直接返回（不动靶子）；
    /// - `Wander` / `Sparring`：随机漫游，出界时找回场内目标；陪练模式另发施法指令。
    ///
    /// 随机源为 seeded `Rng`（每个靶子一条）→ 同一套输入可复现，可写单测。
    fn bot_inputs(&mut self, inputs: &mut [PlayerInput]) {
        #[cfg(feature = "bot-lab")]
        if self.app == AppState::Solo && self.local_settings.training_move == local_settings::TrainingMove::Sparring {
            for (slot, input) in inputs.iter_mut().enumerate().skip(1) {
                *input = bot_lab::decide(&self.world, &self.meta, slot);
            }
            return;
        }
        let n = inputs.len();
        if n <= 1 {
            return;
        }
        if self.local_settings.training_move == local_settings::TrainingMove::Still {
            return;
        }
        // 懒初始化：世界重建（进 Solo / 退菜单 / 开新一轮）后自动补齐。
        let bot_slots = n - 1;
        let sparring = self.app == AppState::Solo
            && self.local_settings.training_move == local_settings::TrainingMove::Sparring;
        if sparring {
            while self.bot_cast_wait.len() < bot_slots {
                let stagger = (self.bot_cast_wait.len() as u32 + 1) * SPARRING_INITIAL_STAGGER;
                self.bot_cast_wait.push(stagger);
            }
        }
        if self.bot_targets.len() < bot_slots {
            self.bot_targets.resize(bot_slots, None);
        }
        if self.bot_retarget.len() < bot_slots {
            self.bot_retarget.resize(bot_slots, 0);
        }
        while self.bot_rngs.len() < bot_slots {
            // 每个靶子一条独立随机源（种子与靶子下标绑定 → 确定性）。
            let idx = self.bot_rngs.len() as u64;
            self.bot_rngs
                .push(Rng::new(SOLO_SEED ^ 0xA5A5_5A5A_1234_5678u64.wrapping_mul(idx + 1)));
        }

        let arena = self.world.arena_radius;
        // `i` = 世界里的玩家下标（0 号位是本机），`bot_idx` = 靶子数组下标（0 起）。
        for (i, input) in inputs.iter_mut().enumerate().skip(1) {
            let bot_idx = i - 1;
            // 周期强制换目标（防卡柱/防抖）。
            self.bot_retarget[bot_idx] = self.bot_retarget[bot_idx].saturating_sub(1);
            let reached = match self.bot_targets[bot_idx] {
                None => true,
                Some(t) => (self.world.players[i].pos - t).length_squared() <= Fix64::from_num(0.1),
            };
            let out_of_arena = self.world.players[i].pos.length() > arena * Fix64::from_num(0.9);
            if reached || out_of_arena || self.bot_retarget[bot_idx] == 0 {
                // 出界 → 目标点直接指回内圈（走回去）；否则在内圈随机取点。
                self.bot_targets[bot_idx] = Some(bot_pick_target(
                    arena,
                    out_of_arena,
                    &mut self.bot_rngs[bot_idx],
                ));
                self.bot_retarget[bot_idx] = BOT_RETARGET_FRAMES;
            }
            input.set_target = self.bot_targets[bot_idx];
            if sparring {
                let wait = &mut self.bot_cast_wait[bot_idx];
                *wait = wait.saturating_sub(1);
                if *wait == 0 {
                    input.cast = training_bot_cast(
                        &self.world.players[i], &self.world.players[PLAYER_ID as usize],
                        &mut self.bot_rngs[bot_idx],
                    );
                    if input.cast.is_some() {
                        *wait = SPARRING_CAST_INTERVAL;
                    }
                }
            }
        }
    }

    /// 生成本（模拟）帧内所有玩家的输入（单机：本机玩家 + 靶子 AI）。
    fn compute_inputs(&mut self) -> Vec<PlayerInput> {
        let n = self.world.players.len();
        let mut inputs: Vec<PlayerInput> = vec![PlayerInput::default(); n];
        if n == 0 {
            return inputs;
        }

        // 玩家本人（索引越界保护：正常世界必有 PLAYER_ID 槽）。
        let me = self.local_player_input();
        if (PLAYER_ID as usize) < n {
            inputs[PLAYER_ID as usize] = me;
        }
        self.bot_inputs(&mut inputs);
        inputs
    }

    /// 客户端掉线后的重连流程：按 R 发起重连 → 向 host 拉快照 → 重建 World 并对齐基线 → 恢复。
    /// 在该状态下不推进世界（冻结，避免与 host 分叉），只等待重连成功或玩家放弃。
    fn poll_reconnect(&mut self, ctx: &mut Context, link: &mut netlink::NetLinkUdp) {
        let r_pressed = self.char_just(ctx, "r");
        if !self.reconnect_attempting && !r_pressed {
            return; // 未按 R，不发起重连，保持空闲等待。
        }
        if !self.reconnect_attempting {
            self.reconnect_attempting = true;
            eprintln!("[client] reconnect flow: sending ReconnectReq...");
        }
        match link.try_reconnect() {
            Ok(Some((world_bytes, seq))) => {
                eprintln!("[client] got Snapshot seq={seq}, rebuilding World ({n} bytes)", n = world_bytes.len());
                link.align_after_reconnect().ok();
                match game_core::world_ser::snapshot_from_bytes(&world_bytes) {
                    Some((w, m)) => {
                        self.world = w;
                        self.meta = m; // R2：快照带 meta（回合/金币/技能绑定），避免跨回合重连分歧
                        // 清空本地输入残留，避免把掉线期间的输入误带到接回后。
                        self.clear_match_transient_input();
                        self.conn_dropped = false;
                        self.reconnect_attempting = false;
                        self.desync_detected = false; // 已按 host 快照重建 → 清除分歧标记
                        // 重连一次成功即进入等待；重连接完毕后靠下一帧的权威帧驱动（stale 已归零）。
                        eprintln!("[client] reconnected: World rebuilt from snapshot, resuming lockstep");
                    }
                    None => {
                        eprintln!("[client] failed to decode snapshot, retrying on next keypress");
                        self.reconnect_attempting = false;
                    }
                }
            }
            Ok(None) => {
                // 尚未收到快照：保持等待（下帧再试）。
            }
            Err(e) => {
                eprintln!("[client] reconnect error: {e:?}");
                self.reconnect_attempting = false;
            }
        }
    }

    fn draw_scene(&mut self, ctx: &mut Context) -> GameResult {
        self.update_camera(ctx)?;
        // 表现层：先推进/采样（hp 差分 → 飘字/横幅），再画。
        self.update_presentation(ctx.time.delta().as_secs_f32());
        let mut canvas = Canvas::from_frame(ctx, Color::from_rgb(18, 22, 34));
        ui::set_design_coordinates(&mut canvas, ctx);

        // 瞄准指示：从玩家到鼠标画一条线（点目标技能待左键确认），并显示射程截断与施法范围圈。
        if let Some((skill, _)) = self.skill_aim.0 {
            if let Some(p) = self.world.players.get(self.self_index() as usize) {
                let (max_dist, radius) = self.skill_aim_hint(skill);
                let pfx = p.pos.x.to_num::<f32>() * self.scale + self.offset.x;
                let pfy = p.pos.y.to_num::<f32>() * self.scale + self.offset.y;
                let mouse = ui::mouse_design(ctx);
                let target_w = self.screen_to_world(mouse.x, mouse.y);
                let delta = target_w - p.pos;
                let dist = delta.length();
                // 射程截断：目标超程时把线端点/落点收回到射程处，并用更醒目的颜色提示超程。
                let (end_w, over_range) = if max_dist > Fix64::ZERO && dist > max_dist {
                    (p.pos + delta.normalized() * max_dist, true)
                } else {
                    (target_w, false)
                };
                let ex = end_w.x.to_num::<f32>() * self.scale + self.offset.x;
                let ey = end_w.y.to_num::<f32>() * self.scale + self.offset.y;
                let line_color = if over_range {
                    Color::from_rgba(255, 120, 100, 200)
                } else {
                    Color::from_rgba(255, 220, 120, 190)
                };
                let aimline = Mesh::new_line(
                    &ctx.gfx,
                    &[
                        Point2 { x: pfx, y: pfy },
                        Point2 { x: ex, y: ey },
                    ],
                    2.0,
                    line_color,
                )?;
                canvas.draw(&aimline, graphics::DrawParam::new());
                // 施法范围圈（AoE）：radius > 0 时在落点画一圈，直观显示影响范围。
                if radius > Fix64::ZERO {
                    let rr = (radius.to_num::<f32>() * self.scale).max(3.0);
                    let ring = Mesh::new_circle(
                        &ctx.gfx,
                        DrawMode::stroke(1.5),
                        Point2 { x: ex, y: ey },
                        rr,
                        0.2,
                        Color::from_rgba(140, 220, 255, 200),
                    )?;
                    canvas.draw(&ring, graphics::DrawParam::new());
                }
                let aimdot = Mesh::new_circle(
                    &ctx.gfx,
                    DrawMode::fill(),
                    Point2 { x: ex, y: ey },
                    5.0,
                    0.5,
                    Color::from_rgba(255, 220, 120, 220),
                )?;
                canvas.draw(&aimdot, graphics::DrawParam::new());
            }
        }

        // 场地绳圈（逐渐收缩）
        let ar = self.world.arena_radius.to_num::<f32>();
        // P5: arena fence — constant width; color pulses light/dark red while shrinking.
        let shrink_rem = self.world.shrink_remaining_secs();
        let shrinking = self.world.shrink_is_active();
        let warning = shrink_rem > 0.0 && shrink_rem <= SHRINK_WARN_SECS[0];
        let fence_color = if shrinking {
            let t = 0.5 + 0.5 * (self.present_clock * 6.0).sin();
            Color::from_rgb(
                (150.0 + 105.0 * t) as u8,
                (30.0 + 90.0 * t) as u8,
                (20.0 + 80.0 * t) as u8,
            )
        } else if warning {
            Color::from_rgb(255, 210, 90)
        } else {
            Color::from_rgb(120, 130, 160)
        };
        let fence = Mesh::new_circle(
            &ctx.gfx,
            DrawMode::stroke(3.0),
            self.offset,
            ar * self.scale,
            0.5,
            fence_color,
        )?;
        canvas.draw(&fence, graphics::DrawParam::new());

        // 冰面（U4 圆圈化）：半透明浅蓝圆（多个可重叠拼形），站上滑行且不被岩浆侵蚀
        for (c, r) in self.world.ice.iter() {
            let cx = c.x.to_num::<f32>() * self.scale + self.offset.x;
            let cy = c.y.to_num::<f32>() * self.scale + self.offset.y;
            let rr = r.to_num::<f32>() * self.scale;
            let ice_circle = Mesh::new_circle(
                &ctx.gfx,
                DrawMode::fill(),
                Point2 { x: cx, y: cy },
                rr,
                0.5,
                Color::from_rgba(150, 200, 255, 70),
            )?;
            canvas.draw(&ice_circle, graphics::DrawParam::new());
        }

        // 障碍（圆形柱子：实心浅色圆 + 描边）
        for o in self.world.obstacles.iter() {
            let ox = o.pos.x.to_num::<f32>() * self.scale + self.offset.x;
            let oy = o.pos.y.to_num::<f32>() * self.scale + self.offset.y;
            let or = (o.radius.to_num::<f32>() * self.scale).max(3.0);
            let pillar = Mesh::new_circle(
                &ctx.gfx,
                DrawMode::fill(),
                Point2 { x: ox, y: oy },
                or,
                0.5,
                Color::from_rgb(70, 76, 96),
            )?;
            canvas.draw(&pillar, graphics::DrawParam::new());
            let pillar_edge = Mesh::new_circle(
                &ctx.gfx,
                DrawMode::stroke(2.0),
                Point2 { x: ox, y: oy },
                or,
                0.5,
                Color::from_rgb(120, 130, 160),
            )?;
            canvas.draw(&pillar_edge, graphics::DrawParam::new());
        }

        // 玩家圆与 HP 条
        let me_idx = self.self_index();
        // 渲染插值：两次 sim 步之间按 alpha 插值玩家位置，抹平帧到达抖动（纯渲染，不改世界）。
        let it_alpha = if self.meta.phase == game_core::meta::MatchPhase::Fighting {
            (self.accumulator / TICK).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let it_alpha_fix = Fix64::from_num(it_alpha);
        // 本机所在队伍：用于判定隐身对谁可见（自己/同队可见半透明，敌方完全不可见）。
        let me_team = self.world.players.get(me_idx as usize).map(|p| p.team);
        for (pi, p) in self.world.players.iter().enumerate() {
            if !p.alive {
                continue;
            }
            // 隐身（疾风步等）：敌方视角**完全看不见**；只有本人/同队能看到半透明残影。
            // （此前对所有视角一视同仁地画半透明，导致敌方也能看到隐身目标。）
            if p.stealth() && me_team != Some(p.team) {
                continue;
            }
            let cur = p.pos;
            let shown = match self.prev_player_pos.get(pi) {
                Some(prev) if it_alpha < 1.0 => *prev + (cur - *prev) * it_alpha_fix,
                _ => cur,
            };
            let fx = shown.x.to_num::<f32>() * self.scale + self.offset.x;
            let fy = shown.y.to_num::<f32>() * self.scale + self.offset.y;
            let r = p.radius.to_num::<f32>() * self.scale;
            let mut color = player_color(p.id, me_idx);
            // B6 队伍色（D13 #17）：分队模式下同队玩家共享队色（蓝/红），FFA 保持玩家色。
            if self.world_king_or_teams() {
                color = if p.team == 0 { Color::from_rgb(100, 160, 255) } else { Color::from_rgb(255, 110, 95) };
                if p.id == me_idx {
                    color = Color::from_rgb(90, 230, 170); // 自己始终绿松石以便辨识
                }
            }
            // 潜行：仅本人/同队视角半透明（潜行踢 / 隐蔽效果）；敌方已在上方跳过。
            if p.stealth() {
                color.a = 0.4;
            }
            let ball = Mesh::new_circle(
                &ctx.gfx,
                DrawMode::fill(),
                Point2 { x: fx, y: fy },
                r.max(2.0),
                0.5,
                color,
            )?;
            canvas.draw(&ball, graphics::DrawParam::new());

            // B6 多圆环状态（用户设计：外圈环带表达 buff；内圈头像）
            // P4-4 自机环：本人脚下细白环，便于辨认自己（纯客户端）。
            if p.id == me_idx {
                let self_ring = Mesh::new_circle(&ctx.gfx, DrawMode::stroke(1.5), Point2 { x: fx, y: fy }, r + 2.0, 0.5, Color::from_rgba(255, 255, 255, 180))?;
                canvas.draw(&self_ring, graphics::DrawParam::new());
            }
            // L4：该玩家"已离开"（主动离开或掉线，据统一在线集）→ 灰色标记（**画在角色下方**）。
            if self.player_left(pi) {
                ui::text_center(&mut canvas, ctx, i18n::t("已离开"), 14.0, Color::from_rgba(210, 210, 210, 230), fx, fy + r + 6.0)?;
            }
            let mut ring = r + 5.0;
            macro_rules! draw_ring {
                ($radius:expr, $col:expr) => {{
                    let m = Mesh::new_circle(&ctx.gfx, DrawMode::stroke(2.5), Point2 { x: fx, y: fy }, $radius, 0.5, $col)?;
                    canvas.draw(&m, graphics::DrawParam::new());
                }};
            }
            // 熔岩靴激活（LavaShield）→ 橙红环
            if p.has_buff(game_core::player::BuffKind::LavaShield) {
                draw_ring!(ring, Color::from_rgba(255, 130, 40, 220));
                ring += 4.0;
            }
            // 青色状态环提示反射盾已生效，实际碰撞仍发生在角色本体边缘。
            if p.shield() {
                draw_ring!(ring, Color::from_rgba(120, 210, 255, 200));
                ring += 4.0;
            }
            // 守护之盾充能窗口（Aegis）→ 金色环
            if p.has_buff(game_core::player::BuffKind::Aegis) {
                draw_ring!(ring, Color::from_rgba(255, 210, 90, 210));
                ring += 4.0;
            }
            // 肉饼/减速 → 白霜环
            if p.has_buff(game_core::player::BuffKind::Pancake) || p.has_buff(game_core::player::BuffKind::Slow(0.5)) {
                draw_ring!(ring, Color::from_rgba(220, 240, 255, 180));
                ring += 4.0;
            }
            // 禁锢（Tied）→ 青绿环（与沉默区分）
            if p.tied() {
                draw_ring!(ring, Color::from_rgba(120, 210, 130, 200));
                ring += 4.0;
            }
            // 098c `AC` 沉默（任一技能槽被沉默 / 全局）→ 纯紫环（War3 `SilenceTarget` 的 2D 化）
            if p.silenced() || p.silenced_trees.iter().any(|s| *s > Fix64::ZERO) {
                draw_ring!(ring, Color::from_rgba(180, 90, 255, 215));
                ring += 4.0;
            }
            // 国王（模式 4）→ 金皇冠环（最外层）
            if self.world.kings.contains(&p.id) {
                draw_ring!(ring + 2.0, Color::from_rgba(255, 200, 60, 230));
            }
            // 化身（模式 3）→ 描边加粗视觉（画一个大外环）
            if self.world.avatar == Some(p.id) {
                let av = Mesh::new_circle(&ctx.gfx, DrawMode::stroke(4.0), Point2 { x: fx, y: fy }, r + 10.0, 0.5, Color::from_rgba(255, 90, 90, 200))?;
                canvas.draw(&av, graphics::DrawParam::new());
            }
            // 内圈 Steam 头像（B6，D13 #12）：64px 头像裁成内切圆后缩放进角色圆内；LAN/无 Steam 无头像（角色色即身份）。
            #[cfg(feature = "steam")]
            {
                let steam_id_of = self.steam_roster.iter().find(|(slot, _, _)| *slot as u32 == p.id).map(|(_, _, id)| *id);
                if let Some(sid) = steam_id_of {
                    let _ = self.steam_draw_avatar(&mut canvas, sid, fx - r * 0.62, fy - r * 0.62, r * 1.24);
                }
            }

            // 施法前摇提示：只对“自己”显示（其他客户端不应看到蓄力动画，只看到释放瞬间的效果）。
            if p.id == me_idx {
                if let game_core::skill::CastPhase::Windup { remaining, .. } = p.caster.phase() {
                    let ring = Mesh::new_circle(
                        &ctx.gfx,
                        DrawMode::stroke(3.0),
                        Point2 { x: fx, y: fy },
                        r + 8.0 + (remaining.to_num::<f32>() * 120.0), // 前摇开始时大，结束时小
                        0.3,
                        Color::from_rgba(255, 180, 80, 200),
                    )?;
                    canvas.draw(&ring, graphics::DrawParam::new());
                }
            }

            // HP 条
            let bw = (r * 2.0).max(16.0);
            let ratio = (p.hp / p.max_hp).to_num::<f32>().clamp(0.0, 1.0);
            let y_bar = fy - r - 12.0;
            let bg = Mesh::new_rectangle(
                &ctx.gfx,
                DrawMode::fill(),
                graphics::Rect::new(fx - bw / 2.0, y_bar, bw, 5.0),
                Color::from_rgba(10, 12, 18, 190),
            )?;
            let fg = Mesh::new_rectangle(
                &ctx.gfx,
                DrawMode::fill(),
                graphics::Rect::new(fx - bw / 2.0, y_bar, bw * ratio, 5.0),
                hp_color(ratio),
            )?;
            canvas.draw(&bg, graphics::DrawParam::new());
            canvas.draw(&fg, graphics::DrawParam::new());

            // P4-3 状态图标行：HP 条上方一排小方块（每个状态一个，纯客户端只读）。
            let icons = active_status_icons(p);
            if !icons.is_empty() {
                let n = icons.len() as f32;
                let sz = 14.0;
                let gap = 3.0;
                let total = n * sz + (n - 1.0) * gap;
                let ix0 = fx - total / 2.0;
                let iy = y_bar - sz - 3.0;
                for (k, ic) in icons.iter().enumerate() {
                    let rx = ix0 + k as f32 * (sz + gap);
                    let cell = graphics::Rect::new(rx, iy, sz, sz);
                    let cell_bg = Mesh::new_rectangle(&ctx.gfx, DrawMode::fill(), cell, Color::from_rgba(12, 14, 20, 210))?;
                    canvas.draw(&cell_bg, graphics::DrawParam::new());
                    let c = Color::from_rgb(ic.color[0], ic.color[1], ic.color[2]);
                    // 边框细一些（1.5 → 1.0）：原 1.5 会压住方框里的单字。
                    let cell_bd = Mesh::new_rectangle(&ctx.gfx, DrawMode::stroke(1.0), cell, c)?;
                    canvas.draw(&cell_bd, graphics::DrawParam::new());
                    // 文字下移 3px（y: iy-2 → iy+1）：原本字顶越过方框上边，被描边压住。
                    draw_text(&mut canvas, ctx, ic.label, 13.0, c, Point2 { x: rx + sz / 2.0, y: iy + 1.0 }, true)?;
                }
            }
        }

        // P4-4 移动目标标记（仅本机）：右键目的点画一个小十字（纯客户端）。
        if let Some(mp) = self.world.players.get(me_idx as usize) {
            if let Some(mt) = mp.move_target {
                let mx = mt.x.to_num::<f32>() * self.scale + self.offset.x;
                let my = mt.y.to_num::<f32>() * self.scale + self.offset.y;
                let s = 6.0;
                let col = Color::from_rgba(140, 230, 160, 210);
                let h = Mesh::new_line(&ctx.gfx, &[Point2 { x: mx - s, y: my }, Point2 { x: mx + s, y: my }], 2.0, col)?;
                let v = Mesh::new_line(&ctx.gfx, &[Point2 { x: mx, y: my - s }, Point2 { x: mx, y: my + s }], 2.0, col)?;
                canvas.draw(&h, graphics::DrawParam::new());
                canvas.draw(&v, graphics::DrawParam::new());
            }
        }

        // Shift 指令队列（从**模拟侧权威队列**读）：为每条待执行指令画编号标记（移动=青环，施法=橙环）。
        {
            use game_core::player::Cmd;
            let me_idx = self.self_index() as usize;
            if let Some(qp) = self.world.players.get(me_idx) {
                for idx in 0..qp.cmd_len {
                    let Some(cmd) = qp.cmd_at(idx) else { continue };
                    let (target, col) = match cmd {
                        Cmd::Move(p) => (Some(p), Color::from_rgba(120, 220, 240, 220)),
                        Cmd::Cast(_, Some(p)) => (Some(p), Color::from_rgba(255, 180, 90, 220)),
                        Cmd::Cast(_, None) => (None, Color::from_rgba(255, 180, 90, 220)),
                        Cmd::Stop => (None, Color::from_rgba(180, 180, 190, 200)),
                    };
                    let Some(t) = target else { continue };
                    let mx = t.x.to_num::<f32>() * self.scale + self.offset.x;
                    let my = t.y.to_num::<f32>() * self.scale + self.offset.y;
                    let ring = Mesh::new_circle(&ctx.gfx, DrawMode::stroke(2.0), Point2 { x: mx, y: my }, 5.0, 0.5, col)?;
                    canvas.draw(&ring, graphics::DrawParam::new());
                    draw_text(&mut canvas, ctx, &format!("{}", idx + 1), 13.0, col, Point2 { x: mx, y: my - 20.0 }, true)?;
                }
            }
        }

        // 闪电（D1）射线可视化：从起点到命中点/终点画一条亮蓝线（Unity 原版 LineRenderer·Drawline）。
        for (la, lb, _) in self.world.lightning_visual.clone() {
              let lax = la.x.to_num::<f32>() * self.scale + self.offset.x;
              let lay = la.y.to_num::<f32>() * self.scale + self.offset.y;
              let lbx = lb.x.to_num::<f32>() * self.scale + self.offset.x;
              let lby = lb.y.to_num::<f32>() * self.scale + self.offset.y;
              let bolt = Mesh::new_line(
                  &ctx.gfx,
                  &[Point2 { x: lax, y: lay }, Point2 { x: lbx, y: lby }],
                  3.0,
                  Color::from_rgba(150, 210, 255, 230),
              )?;
              canvas.draw(&bolt, graphics::DrawParam::new());

        }

        // 飞行物（石头：显影半径提示延时区；幻象假身：淡色假圆）
        for pr in self.world.projectiles.iter() {
            let px = pr.pos.x.to_num::<f32>() * self.scale + self.offset.x;
            let py = pr.pos.y.to_num::<f32>() * self.scale + self.offset.y;
            match pr.kind {
                game_core::world::ProjectileKind::Rock { radius, .. } => {
                    let color = if pr.alive {
                        Color::from_rgba(230, 120, 60, 200)
                    } else {
                        Color::from_rgba(120, 60, 30, 160)
                    };
                    let pmesh = Mesh::new_circle(
                        &ctx.gfx,
                        DrawMode::stroke(2.0),
                        Point2 { x: px, y: py },
                        radius.to_num::<f32>() * self.scale,
                        0.5,
                        color,
                    )?;
                    canvas.draw(&pmesh, graphics::DrawParam::new());
                    let dot = Mesh::new_circle(
                        &ctx.gfx,
                        DrawMode::fill(),
                        Point2 { x: px, y: py },
                        4.0,
                        0.5,
                        Color::from_rgb(240, 140, 70),
                    )?;
                    canvas.draw(&dot, graphics::DrawParam::new());
                }
                game_core::world::ProjectileKind::Decoy { radius, .. } => {
                    // 幻象假身：淡色、接近玩家颜色的圆
                    let dec = Mesh::new_circle(
                        &ctx.gfx,
                        DrawMode::fill(),
                        Point2 { x: px, y: py },
                        radius.to_num::<f32>() * self.scale,
                        0.5,
                        Color::from_rgba(150, 160, 200, 120),
                    )?;
                    canvas.draw(&dec, graphics::DrawParam::new());
                }
                game_core::world::ProjectileKind::Bullet { dir, radius, .. } => {
                    // 直射弹：亮色小球，沿 dir 方向画一个速度小尾巴
                    let dirv = dir;
                    let tip_x = px + dirv.x.to_num::<f32>() * 6.0;
                    let tip_y = py + dirv.y.to_num::<f32>() * 6.0;
                    let tail = Mesh::new_line(
                        &ctx.gfx,
                        &[Point2 { x: px, y: py }, Point2 { x: tip_x, y: tip_y }],
                        2.0,
                        Color::from_rgba(255, 200, 80, 160),
                    )?;
                    canvas.draw(&tail, graphics::DrawParam::new());
                    let b = Mesh::new_circle(
                        &ctx.gfx,
                        DrawMode::fill(),
                        Point2 { x: px, y: py },
                        (radius.to_num::<f32>() * self.scale).max(4.0),
                        0.5,
                        Color::from_rgb(255, 210, 90),
                    )?;
                    canvas.draw(&b, graphics::DrawParam::new());
                }
                game_core::world::ProjectileKind::PushBullet { dir, radius, .. } => {
                    // 撞击迟缓弹：暖橙龟球 + 大效果提示
                    let d = dir;
                    let tx = px + d.x.to_num::<f32>() * 8.0;
                    let ty = py + d.y.to_num::<f32>() * 8.0;
                    let tail = Mesh::new_line(&ctx.gfx, &[Point2 { x: px, y: py }, Point2 { x: tx, y: ty }], 3.0, Color::from_rgba(255, 150, 60, 190))?;
                    canvas.draw(&tail, graphics::DrawParam::new());
                    let b = Mesh::new_circle(&ctx.gfx, DrawMode::fill(), Point2 { x: px, y: py }, (radius.to_num::<f32>() * self.scale).max(5.0), 0.5, Color::from_rgb(255, 160, 80))?;
                    canvas.draw(&b, graphics::DrawParam::new());
                }
                game_core::world::ProjectileKind::Missile { dir, radius, .. } => {
                    // 追踪导弹：深色大球 + 朝向小三角
                    let m = Mesh::new_circle(
                        &ctx.gfx,
                        DrawMode::fill(),
                        Point2 { x: px, y: py },
                        (radius.to_num::<f32>() * self.scale).max(5.0),
                        0.5,
                        Color::from_rgb(230, 90, 90),
                    )?;
                    canvas.draw(&m, graphics::DrawParam::new());
                    let d = dir;
                    let dx = d.x.to_num::<f32>();
                    let dy = d.y.to_num::<f32>();
                    let len = (dx * dx + dy * dy).sqrt().max(1e-6);
                    let (ux, uy) = (dx / len, dy / len);
                    let tip = Point2 { x: px + ux * 12.0, y: py + uy * 12.0 };
                    let back = Point2 { x: px, y: py };
                    let line = Mesh::new_line(
                        &ctx.gfx,
                        &[back, tip],
                        3.0,
                        Color::from_rgb(240, 120, 60),
                    )?;
                    canvas.draw(&line, graphics::DrawParam::new());
                }
                game_core::world::ProjectileKind::Rolling { dir, radius, .. } => {
                    // 滚动火球：暖色球 + 旋转小拖尾（示意在滚动）
                    let d = dir;
                    let tx = px + d.x.to_num::<f32>() * 10.0;
                    let ty = py + d.y.to_num::<f32>() * 10.0;
                    let tail = Mesh::new_line(&ctx.gfx, &[Point2 { x: px, y: py }, Point2 { x: tx, y: ty }], 3.0, Color::from_rgba(255, 140, 60, 180))?;
                    canvas.draw(&tail, graphics::DrawParam::new());
                    let ball = Mesh::new_circle(&ctx.gfx, DrawMode::fill(), Point2 { x: px, y: py }, (radius.to_num::<f32>() * self.scale).max(5.0), 0.5, Color::from_rgb(240, 120, 60))?;
                    canvas.draw(&ball, graphics::DrawParam::new());
                }
                game_core::world::ProjectileKind::ScatterLine { dir, .. } => {
                    // 撒弹线：亮蓝移动小球 + 前方指示
                    let d = dir;
                    let tipx = px + d.x.to_num::<f32>() * 14.0;
                    let tipy = py + d.y.to_num::<f32>() * 14.0;
                    let tl = Mesh::new_line(&ctx.gfx, &[Point2 { x: px, y: py }, Point2 { x: tipx, y: tipy }], 4.0, Color::from_rgba(120, 200, 255, 220))?;
                    canvas.draw(&tl, graphics::DrawParam::new());
                    let dot = Mesh::new_circle(&ctx.gfx, DrawMode::fill(), Point2 { x: px, y: py }, 6.0, 0.5, Color::from_rgb(90, 180, 255))?;
                    canvas.draw(&dot, graphics::DrawParam::new());
                }
                game_core::world::ProjectileKind::Boomerang { vel, radius, .. } => {
                    // 回旋镖：绿色球 + 沿速度方向的拖尾
                    let dv = vel;
                    let tx = px + dv.x.to_num::<f32>() * 0.4;
                    let ty = py + dv.y.to_num::<f32>() * 0.4;
                    let tail = Mesh::new_line(&ctx.gfx, &[Point2 { x: px, y: py }, Point2 { x: tx, y: ty }], 3.0, Color::from_rgba(120, 230, 140, 200))?;
                    canvas.draw(&tail, graphics::DrawParam::new());
                    let b = Mesh::new_circle(&ctx.gfx, DrawMode::fill(), Point2 { x: px, y: py }, (radius.to_num::<f32>() * self.scale).max(5.0), 0.5, Color::from_rgb(90, 200, 110))?;
                    canvas.draw(&b, graphics::DrawParam::new());
                }
                game_core::world::ProjectileKind::Banana { dir, radius, .. } => {
                    // 香蕉弹：黄绿色曲线弹
                    let d = dir;
                    let tx = px + d.x.to_num::<f32>() * 12.0;
                    let ty = py + d.y.to_num::<f32>() * 12.0;
                    let tail = Mesh::new_line(&ctx.gfx, &[Point2 { x: px, y: py }, Point2 { x: tx, y: ty }], 3.0, Color::from_rgba(255, 220, 90, 200))?;
                    canvas.draw(&tail, graphics::DrawParam::new());
                    let b = Mesh::new_circle(&ctx.gfx, DrawMode::fill(), Point2 { x: px, y: py }, (radius.to_num::<f32>() * self.scale).max(5.0), 0.5, Color::from_rgb(240, 200, 60))?;
                    canvas.draw(&b, graphics::DrawParam::new());
                }
                game_core::world::ProjectileKind::Chain { dir, .. } => {
                    // 链镖/跳弹：红色/品红亮球 + 朝向小拖尾
                    let d = dir;
                    let tx = px + d.x.to_num::<f32>() * 10.0;
                    let ty = py + d.y.to_num::<f32>() * 10.0;
                    let tail = Mesh::new_line(&ctx.gfx, &[Point2 { x: px, y: py }, Point2 { x: tx, y: ty }], 3.0, Color::from_rgba(255, 90, 140, 220))?;
                    canvas.draw(&tail, graphics::DrawParam::new());
                    let dot = Mesh::new_circle(&ctx.gfx, DrawMode::fill(), Point2 { x: px, y: py }, 5.0, 0.5, Color::from_rgb(235, 90, 160))?;
                    canvas.draw(&dot, graphics::DrawParam::new());
                }
                game_core::world::ProjectileKind::BonusBomb { dir, .. } => {
                    // 蓄力炸弹：橙红火球
                    let d = dir;
                    let tx = px + d.x.to_num::<f32>() * 10.0;
                    let ty = py + d.y.to_num::<f32>() * 10.0;
                    let tail = Mesh::new_line(&ctx.gfx, &[Point2 { x: px, y: py }, Point2 { x: tx, y: ty }], 3.0, Color::from_rgba(255, 160, 60, 220))?;
                    canvas.draw(&tail, graphics::DrawParam::new());
                    let dot = Mesh::new_circle(&ctx.gfx, DrawMode::fill(), Point2 { x: px, y: py }, 6.0, 0.5, Color::from_rgb(255, 140, 60))?;
                    canvas.draw(&dot, graphics::DrawParam::new());
                }
                game_core::world::ProjectileKind::Returner { .. } => {
                    // 回返镖：青色小回镖
                    let dot = Mesh::new_circle(&ctx.gfx, DrawMode::fill(), Point2 { x: px, y: py }, 5.0, 0.5, Color::from_rgb(120, 230, 220))?;
                    canvas.draw(&dot, graphics::DrawParam::new());
                }
                game_core::world::ProjectileKind::Tether { owner, anchor, beam, red, .. } => {
                    // 锁链（S019）：098c 用 War3 闪电 `AFOD` 连「施法者↔锚点」（每 tick `MoveLightningEx` 刷新）；
                    // 红链（B）额外用 `CLSB` 画"沿线切割"。以折线闪电近似：
                    //   蓝链（A，`beam=false`）= 淡蓝细闪电；红链（B，`beam=true`）= 粗红闪电 + 亮芯（切割感）。
                    // 锚点可为术士或柱子（稳定 id → `obstacle_pos_by_id`）。
                    let op = self.world.players.get(owner as usize).map(|p| p.pos);
                    let tp = match anchor {
                        game_core::world::TetherAnchor::Player(a) => self.world.players.get(a as usize).map(|p| p.pos),
                        game_core::world::TetherAnchor::Obstacle(id) => self.world.obstacle_pos_by_id(id),
                    };
                    if let (Some(o), Some(t)) = (op, tp) {
                        let to_screen = |v: Vec2| Point2 {
                            x: v.x.to_num::<f32>() * self.scale + self.offset.x,
                            y: v.y.to_num::<f32>() * self.scale + self.offset.y,
                        };
                        let (a, b) = (to_screen(o), to_screen(t));
                        let time = ctx.time.time_since_start().as_secs_f32();
                        if beam {
                            // 红链命中队友/柱子：外圈粗闪电 + 内芯亮线（近似 `YI`/`CLSB` 切割）。
                            draw_lightning_polyline(
                                &mut canvas, ctx, a, b, 4.5,
                                Color::from_rgba(255, 70, 60, 225), 10.0, owner as f32 * 3.1, time,
                            )?;
                            draw_lightning_polyline(
                                &mut canvas, ctx, a, b, 1.8,
                                Color::from_rgba(255, 225, 210, 240), 7.0,
                                owner as f32 * 3.1 + 7.7, time * 1.6,
                            )?;
                        } else if red {
                            // 红链（Induction）命中敌人：红色闪电（098c `DRAL`）。
                            draw_lightning_polyline(
                                &mut canvas, ctx, a, b, 3.0,
                                Color::from_rgba(255, 90, 80, 225), 8.0, owner as f32 * 3.1, time,
                            )?;
                        } else {
                            // 蓝链（Hook）：淡蓝闪电（098c `DRAM`）。
                            draw_lightning_polyline(
                                &mut canvas, ctx, a, b, 3.0,
                                Color::from_rgba(130, 170, 255, 220), 8.0, owner as f32 * 3.1, time,
                            )?;
                        }
                        // 两端锚点（锁链的“结点”）。
                        let node_col = if red {
                            Color::from_rgb(255, 110, 100)
                        } else {
                            Color::from_rgb(140, 170, 255)
                        };
                        for p in [a, b] {
                            let dot = Mesh::new_circle(&ctx.gfx, DrawMode::fill(), p, 4.0, 0.5, node_col)?;
                            canvas.draw(&dot, graphics::DrawParam::new());
                        }
                    }
                }
                game_core::world::ProjectileKind::Gravity { radius, .. } => {
                    // 引力·暗物质：填充伤害盘(274) + 拉拽外圈(600) + 大核心点。
                    let outer_r = (radius.to_num::<f32>() * self.scale).max(8.0);
                    let inner_r = (game_core::world::DARK_MATTER_DAMAGE_RADIUS as f32 * self.scale).max(6.0);
                    let fill = Mesh::new_circle(&ctx.gfx, DrawMode::fill(), Point2 { x: px, y: py }, inner_r, 0.4, Color::from_rgba(150, 110, 235, 55))?;
                    canvas.draw(&fill, graphics::DrawParam::new());
                    let outer = Mesh::new_circle(&ctx.gfx, DrawMode::stroke(2.0), Point2 { x: px, y: py }, outer_r, 0.4, Color::from_rgba(170, 130, 255, 120))?;
                    canvas.draw(&outer, graphics::DrawParam::new());
                    let inner = Mesh::new_circle(&ctx.gfx, DrawMode::stroke(3.0), Point2 { x: px, y: py }, inner_r, 0.4, Color::from_rgba(210, 170, 255, 230))?;
                    canvas.draw(&inner, graphics::DrawParam::new());
                    let core = Mesh::new_circle(&ctx.gfx, DrawMode::fill(), Point2 { x: px, y: py }, 13.0, 0.5, Color::from_rgba(235, 210, 255, 255))?;
                    canvas.draw(&core, graphics::DrawParam::new());
                }
                game_core::world::ProjectileKind::Star { radius, .. } => {
                    // 星域：金色星形节点 + 半径
                    let r = (radius.to_num::<f32>() * self.scale).max(6.0);
                    let ring = Mesh::new_circle(&ctx.gfx, DrawMode::stroke(2.0), Point2 { x: px, y: py }, r, 0.4, Color::from_rgba(255, 220, 120, 190))?;
                    canvas.draw(&ring, graphics::DrawParam::new());
                    let dot = Mesh::new_circle(&ctx.gfx, DrawMode::fill(), Point2 { x: px, y: py }, 5.0, 0.5, Color::from_rgb(255, 220, 120))?;
                    canvas.draw(&dot, graphics::DrawParam::new());
                }
                game_core::world::ProjectileKind::BindLine { from, end, .. } => {
                    // 束缚线：一条束形线段
                    let fx = from.x.to_num::<f32>() * self.scale + self.offset.x;
                    let fy = from.y.to_num::<f32>() * self.scale + self.offset.y;
                    let ex = end.x.to_num::<f32>() * self.scale + self.offset.x;
                    let ey = end.y.to_num::<f32>() * self.scale + self.offset.y;
                    let line = Mesh::new_line(&ctx.gfx, &[Point2 { x: fx, y: fy }, Point2 { x: ex, y: ey }], 4.0, Color::from_rgba(200, 120, 255, 200))?;
                    canvas.draw(&line, graphics::DrawParam::new());
                }
                game_core::world::ProjectileKind::W098b { proj, radius, on_hit, .. } => {
                    // 098b 名册弹体（M1/M2）：按形态配色。
                    let r = (radius.to_num::<f32>() * self.scale).max(4.0);
                    let color = match on_hit {
                        // S019 链弹按**形态**上色（098c 蓝链 `DRAM` / 红链 `DRAL`）。
                        game_core::skill::W098bOnHit::ChainPull => Color::from_rgb(130, 170, 255),
                        game_core::skill::W098bOnHit::RedChain => Color::from_rgb(255, 90, 80),
                        _ => match proj {
                            game_core::skill::W098bProjKind::Straight => Color::from_rgb(255, 130, 60),
                            game_core::skill::W098bProjKind::Homing => Color::from_rgb(200, 110, 255),
                            game_core::skill::W098bProjKind::Boomerang => Color::from_rgb(90, 220, 230),
                            game_core::skill::W098bProjKind::Bounce => Color::from_rgb(255, 220, 80),
                            game_core::skill::W098bProjKind::Magma => Color::from_rgb(255, 120, 40),
                        },
                    };
                    let dot = Mesh::new_circle(&ctx.gfx, DrawMode::fill(), Point2 { x: px, y: py }, r, 0.4, color)?;
                    canvas.draw(&dot, graphics::DrawParam::new());
                }
                game_core::world::ProjectileKind::DelayedBlast { radius, remaining, .. } => {
                    // 陨石落点（098c `oB`）：地面目标环 + 随剩余时间收缩的落地指示。
                    let br = (radius.to_num::<f32>() * self.scale).max(8.0);
                    let ring = Mesh::new_circle(&ctx.gfx, DrawMode::stroke(2.0), Point2 { x: px, y: py }, br, 0.6, Color::from_rgba(255, 150, 60, 210))?;
                    canvas.draw(&ring, graphics::DrawParam::new());
                    let frac = 1.0 - (remaining.to_num::<f32>() / 1.35).clamp(0.0, 1.0);
                    let ir = (br * (1.0 - frac)).max(2.0);
                    let inner = Mesh::new_circle(&ctx.gfx, DrawMode::stroke(3.0), Point2 { x: px, y: py }, ir, 0.6, Color::from_rgba(255, 220, 140, 230))?;
                    canvas.draw(&inner, graphics::DrawParam::new());
                    // 注：098c `iB` 的“下落”是 3D 表现（`jv=rB` 降飞行高度）；本项目是**2D 正交顶视**，
                    // 用**落点环随剩余时间收缩**表达“逼近落地”即可，无需纵向位移的弹体（避免视角错位）。
                }
                game_core::world::ProjectileKind::Clone { owner, .. } => {
                    // 镜像分身（C 栏）：半透明圆，沿用所有者的队伍色以便辨识。
                    let base = self
                        .world
                        .players
                        .get(owner as usize)
                        .map(|o| o.radius)
                        .unwrap_or(Fix64::from_num(28.0));
                    let r = (base.to_num::<f32>() * self.scale).max(6.0);
                    let mut color = Color::from_rgba(180, 220, 255, 150);
                    if let Some(o) = self.world.players.get(owner as usize) {
                        if self.world_king_or_teams() {
                            color = if o.team == 0 {
                                Color::from_rgba(100, 160, 255, 150)
                            } else {
                                Color::from_rgba(255, 110, 95, 150)
                            };
                        }
                    }
                    let dot = Mesh::new_circle(&ctx.gfx, DrawMode::fill(), Point2 { x: px, y: py }, r, 0.4, color)?;
                    canvas.draw(&dot, graphics::DrawParam::new());
                }
            }
        }

        #[cfg(feature = "steam")]
        if self.steam_in_lobby {
            self.draw_steam_ready_overlay(&mut canvas, ctx)?;
            if !self.room_cfg_edit && !self.steam_friend_list {
                self.draw_room_chat(&mut canvas, ctx)?;
            }
            self.draw_lobby_overlays(&mut canvas, ctx)?;
            if !self.steam_servers_online() {
                self.draw_top_banner(&mut canvas, ctx, i18n::t("已与 Steam 断开，正在等待重连…"))?;
            }
            // Keep the arena backdrop, then finish the lobby before drawing match UI.
            return canvas.finish(ctx);
        }

        // 多局 meta 覆盖层（学习阶段 / 整场结束）
        self.draw_meta_overlay(&mut canvas, ctx)?;

        // 客户端掉线/重连覆盖层
        if self.conn_dropped {
            self.draw_reconnect_overlay(&mut canvas, ctx)?;
        }

        // S1/S2：等待房主横幅 / 主机迁移覆盖层（仅 Steam）。
        // 优先级：本端与 Steam 断开（最根本） > 主机迁移/归队 > 静默等待房主。
        #[cfg(feature = "steam")]
        if self.steam_active() && !self.steam_servers_online() {
            self.draw_top_banner(&mut canvas, ctx, i18n::t("已与 Steam 断开，正在等待重连…"))?;
        } else if self.steam_migrating || self.steam_rejoin_handshaking {
            self.draw_migration_overlay(&mut canvas, ctx)?;
        } else if let Some(secs) = self.steam_waiting_host_secs(ctx.time.time_since_start().as_secs_f64()) {
            self.draw_waiting_host_banner(&mut canvas, ctx, secs)?;
        }

        // R7：暂停覆盖层 / 确认框（仅 Steam，对局内；迁移/归队期间不叠加）。
        #[cfg(feature = "steam")]
        if self.steam_active()
            && (self.pause_confirm || self.steam_paused_now())
            && !self.steam_migrating
            && !self.steam_rejoin_handshaking
            && !self.escape_menu
        {
            self.draw_pause_overlay(&mut canvas, ctx)?;
        }

        // 帧同步分歧警示：检测到本端世界哈希与 host 广播不一致时显示红条。
        if self.desync_detected {
            let (sw, _sh) = ui::view_size(ctx);
            let cx = sw / 2.0;
            let bg = Mesh::new_rectangle(
                &ctx.gfx,
                DrawMode::fill(),
                graphics::Rect::new(0.0, 0.0, sw, 34.0),
                Color::from_rgba(160, 30, 30, 210),
            )?;
            canvas.draw(&bg, graphics::DrawParam::new());
            let warning = "检测到帧同步分歧(desync)：本端状态与房主不一致，请退出重连";
            #[cfg(feature = "unified-ffa")]
            let warning = if self.unified.is_some() {
                "本局检测到游戏状态与房主不一致，游戏将继续"
            } else { warning };
            draw_text(&mut canvas, ctx, warning, 18.0, Color::WHITE, Point2 { x: cx, y: 8.0 }, true)?;
        }

        // 对局内 HUD（D9 UI 批次2）：物品栏（容量随背包研究 1~10）+ 金币。仅对战/学习阶段显示。
        if !self.world.sandbox || self.meta.phase == game_core::meta::MatchPhase::Fighting {
            if let Some(pr) = self.meta.profiles.iter().find(|p| p.player_id == self.self_index()) {
                let (sw, sh) = ui::view_size(ctx);
                // 左上状态区（U1）：金币/模式/精通/进度纵排。加**半透明底衬**，
                // 否则纯文字浮在亮色地板/特效上可读性差（与学习界面面板同色系）。
                let backdrop = Mesh::new_rectangle(
                    &ctx.gfx,
                    DrawMode::fill(),
                    graphics::Rect::new(6.0, 8.0, 236.0, 116.0),
                    Color::from_rgba(10, 12, 18, 130),
                )?;
                canvas.draw(&backdrop, graphics::DrawParam::new());
                let backdrop_edge = Mesh::new_rectangle(
                    &ctx.gfx,
                    DrawMode::stroke(1.0),
                    graphics::Rect::new(6.0, 8.0, 236.0, 116.0),
                    Color::from_rgba(90, 110, 140, 90),
                )?;
                canvas.draw(&backdrop_edge, graphics::DrawParam::new());
                // 注意：本文件的 `draw_text` 是**居中**绘制（`_centered` 参数被忽略），
                // 左对齐必须用 `ui::text_left` —— 否则 x 会被当作中心，文字左半边出屏。
                let hud_x = 14.0;
                ui::text_left(&mut canvas, ctx, &i18n::tf("金币 {n}", &[("n", pr.gold.to_string())]), 19.0, Color::from_rgb(255, 220, 120), hud_x, 20.0)?;
                ui::text_left(
                    &mut canvas, ctx,
                    &i18n::tf(
                        "模式：{mode}（{align}）",
                        &[
                            ("mode", i18n::t(game_core::meta::MatchState::mode_name(self.meta.config.game_mode)).to_string()),
                            ("align", i18n::t(if self.meta.config.team_count >= 2 { "两队" } else { "FFA" }).to_string()),
                        ],
                    ),
                    16.0, Color::from_rgb(170, 200, 255), hud_x, 44.0,
                )?;
                let m = pr.mastery;
                if m.life + m.range + m.time + m.backpack > 0 {
                    ui::text_left(
                        &mut canvas, ctx,
                        &i18n::tf(
                            "精通 命{life} 范{range} 射{time} 包{bag}",
                            &[
                                ("life", m.life.to_string()),
                                ("range", m.range.to_string()),
                                ("time", m.time.to_string()),
                                ("bag", m.backpack.to_string()),
                            ],
                        ),
                        15.0, Color::from_rgb(170, 200, 255), hud_x, 66.0,
                    )?;
                }
                // 进度（常驻 HUD）：死斗/最后生还无回合概念，改显示目标分；其余显示当前局 / 总轮数。
                let progress = if self.match_mode == 2 {
                    i18n::tf("死斗：目标 {n} 分", &[("n", self.meta.config.win_score.to_string())])
                } else {
                    i18n::tf(
                        "第 {round} / {total} 局",
                        &[("round", self.meta.round.to_string()), ("total", self.meta.config.total_rounds.to_string())],
                    )
                };
                ui::text_left(&mut canvas, ctx, &progress, 19.0, Color::from_rgb(255, 235, 150), hud_x, 88.0)?;
                // 角色提示（模式 3 化身 / 模式 4 国王）：世界层虽有环，但 HUD 应直接说明「你是谁」。
                let me_id = self.self_index();
                if self.world.avatar == Some(me_id) {
                    ui::text_left(
                        &mut canvas, ctx,
                        "你是化身 — 独占一队，全场皆是敌人",
                        15.0, Color::from_rgb(255, 120, 110), hud_x, 110.0,
                    )?;
                } else if self.world.kings.contains(&me_id) {
                    ui::text_left(
                        &mut canvas, ctx,
                        "你是国王 — 受伤与岩浆 -10%",
                        15.0, Color::from_rgb(255, 205, 90), hud_x, 110.0,
                    )?;
                }
                // 物品栏（U1）：技能栏正上方一行（居中对齐；技能栏 y = sh-80、高 56 → 物品栏 y = sh-148）
                let item_slots = pr.inventory_slots() as f32;
                let slot_w = 52.0;
                let total_w = slot_w * item_slots;
                let x0 = sw / 2.0 - total_w / 2.0;
                let y0 = sh - 148.0;
                for i in 0..pr.inventory_slots() {
                    let x = x0 + i as f32 * slot_w;
                    // 槽位底框
                    let slot_bg = Mesh::new_rectangle(
                        &ctx.gfx,
                        DrawMode::fill(),
                        graphics::Rect::new(x, y0, slot_w - 4.0, slot_w - 4.0),
                        Color::from_rgba(30, 34, 46, 200),
                    )?;
                    canvas.draw(&slot_bg, graphics::DrawParam::new());
                    let slot_border = Mesh::new_rectangle(
                        &ctx.gfx,
                        DrawMode::stroke(2.0),
                        graphics::Rect::new(x, y0, slot_w - 4.0, slot_w - 4.0),
                        Color::from_rgba(90, 100, 120, 220),
                    )?;
                    canvas.draw(&slot_border, graphics::DrawParam::new());
                    // 图标（有则替换 4 字名；缺则回退文字）+ 右上角**档位角标**。
                    if let Some(it) = pr.items.get(i) {
                        let d = it.def();
                        let icon = self
                            .icon_bank
                            .icon(ctx, icon_pack::IconKey::item(d.id.as_u32()));
                        if let Some(img) = &icon {
                            icons::draw_fitted(
                                &mut canvas, img,
                                graphics::Rect::new(x + 2.0, y0 + 2.0, slot_w - 8.0, slot_w - 8.0),
                                Color::WHITE,
                            );
                        } else {
                            let name: String = d.name.chars().take(4).collect();
                            draw_text(
                                &mut canvas,
                                ctx,
                                &name,
                                13.0,
                                Color::from_rgb(255, 230, 160),
                                Point2 { x: x + (slot_w - 4.0) / 2.0, y: y0 + (slot_w - 4.0) / 2.0 - 2.0 },
                                true,
                            )?;
                        }
                        // 档位角标：仅同家族多档时显示（怀表 1/2、靴 1/2/3、头盔 1/2/3…）
                        if d.family != game_core::item::ItemFamily::Standalone {
                            draw_text(
                                &mut canvas,
                                ctx,
                                &format!("{}", d.tier),
                                12.0,
                                Color::from_rgb(150, 200, 255),
                                Point2 { x: x + slot_w - 12.0, y: y0 + 4.0 },
                                true,
                            )?;
                        }
                    }
                }
            }
        }

        // Steam 提示条（成就上报等）：画在最上层，几秒后自动消失。
        #[cfg(feature = "steam")]
        {
            let now = ctx.time.time_since_start().as_secs_f64();
            if !self.steam_toast.0.is_empty() && now < self.steam_toast.1 {
                let (sw, sh) = ui::view_size(ctx);
                draw_text(&mut canvas, ctx, &self.steam_toast.0, 22.0, Color::from_rgb(255, 215, 120), Point2 { x: sw / 2.0, y: sh * 0.08 }, true)?;
            }
            if !self.pause_toast.0.is_empty() && now < self.pause_toast.1 {
                let (sw, sh) = ui::view_size(ctx);
                draw_text(&mut canvas, ctx, &self.pause_toast.0, 22.0, Color::from_rgb(255, 190, 90), Point2 { x: sw / 2.0, y: sh * 0.12 }, true)?;
            }
        }

        // 表现层：飘字（世界） + 首杀/连杀横幅（屏幕中上），画在世界之上、记分板之下。
        self.fx.draw(&mut canvas, ctx, self.offset, self.scale)?;
        self.draw_presentation(&mut canvas, ctx)?;

        // 局内记分板（CS 式：**按住 Tab** 显示）：画在最上层。
        if ctx
            .keyboard
            .is_logical_key_pressed(&ggez::input::keyboard::Key::Named(winit::keyboard::NamedKey::Tab))
        {
            self.draw_scoreboard(&mut canvas, ctx)?;
        }

        // 视角提示（仅对战阶段显示）：键位跟随自定义绑定；跟随时换成状态提示。
        if self.combat_ui_active() {
            let (_, sh) = ui::view_size(ctx);
            let key = |a: local_settings::BindAction| self.local_settings.bind_key(a).label();
            let hint = if self.cam_follow {
                format!(
                    "视角: 跟随自身中（按 {} 解除 / 手动平移或回中心也会解除）· 滚轮缩放保持 · {} 场地中心 · {} 跳到自己",
                    key(local_settings::BindAction::CamFollow),
                    key(local_settings::BindAction::CamCenter),
                    key(local_settings::BindAction::CamSelf)
                )
            } else {
                format!(
                    "视角: 方向键/中键拖拽 平移 · 滚轮缩放 · {} 场地中心 · {} 跳到自己 · {} 跟随自身",
                    key(local_settings::BindAction::CamCenter),
                    key(local_settings::BindAction::CamSelf),
                    key(local_settings::BindAction::CamFollow)
                )
            };
            ui::text_left(&mut canvas, ctx, &hint, 15.0, Color::from_rgb(150, 165, 185), 12.0, sh - 14.0)?;
        }

        #[cfg(feature = "steam")]
        if self.chat_input_available() {
            self.draw_room_chat(&mut canvas, ctx)?;
        }
        // 对局内 Esc 菜单（最上层覆盖）。
        if self.escape_menu {
            self.draw_escape_menu(&mut canvas, ctx)?;
        }

        canvas.finish(ctx)?;
        Ok(())
    }

    /// 局内记分板（CS 式：**按住 Tab** 显示）：列 = 玩家 / 分数 / 击杀 / 存活。
    /// 玩家数超过 `SCOREBOARD_MAX_ROWS` 时只显示**头部 + 尾部 + 本人**，其余折叠为「…」。
    fn draw_scoreboard(&mut self, canvas: &mut Canvas, ctx: &Context) -> GameResult {
        const SCOREBOARD_MAX_ROWS: usize = 8;
        const ROW_H: f32 = 30.0;
        // 行： (player_id, score, kills, total_damage, alive)
        type Row = (u32, u32, u32, f64, bool);
        let (sw, sh) = ui::view_size(ctx);
        let me = self.self_index();

        // 分数降序（同分按 id 升序，保证确定性）；存活取自 world（帧内真实状态）。
        let mut rows: Vec<Row> = self
            .meta
            .profiles
            .iter()
            .map(|p| {
                let alive = self
                    .world
                    .players
                    .get(p.player_id as usize)
                    .map(|w| w.alive)
                    .unwrap_or(false);
                (p.player_id, p.score, p.total_kills, p.total_damage, alive)
            })
            .collect();
        rows.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));

        // 人多 → 头 3 + 「…」+ 尾 2 + 本人（若未被包含则补在末尾）
        let shown: Vec<Option<Row>> = if rows.len() <= SCOREBOARD_MAX_ROWS {
            rows.iter().map(|r| Some(*r)).collect()
        } else {
            let tail_start = rows.len() - 2;
            let mut v: Vec<Option<Row>> = Vec::new();
            for r in rows.iter().take(3) {
                v.push(Some(*r));
            }
            v.push(None); // 「…」
            for r in rows.iter().skip(tail_start) {
                v.push(Some(*r));
            }
            let in_head_or_tail = rows
                .iter()
                .take(3)
                .chain(rows.iter().skip(tail_start))
                .any(|r| r.0 == me);
            if !in_head_or_tail {
                if let Some(pos) = rows.iter().position(|r| r.0 == me) {
                    v.push(None);
                    v.push(Some(rows[pos]));
                }
            }
            v
        };

        let w = 500.0;
        let h = 96.0 + shown.len() as f32 * ROW_H;
        let x0 = sw / 2.0 - w / 2.0;
        let y0 = sh / 2.0 - h / 2.0;
        let panel = Mesh::new_rectangle(
            &ctx.gfx,
            DrawMode::fill(),
            graphics::Rect::new(x0, y0, w, h),
            Color::from_rgba(10, 12, 18, 228),
        )?;
        canvas.draw(&panel, graphics::DrawParam::new());
        let border = Mesh::new_rectangle(
            &ctx.gfx,
            DrawMode::stroke(2.0),
            graphics::Rect::new(x0, y0, w, h),
            Color::from_rgb(90, 110, 140),
        )?;
        canvas.draw(&border, graphics::DrawParam::new());

        // 标题：模式相关（死斗/最后生还无回合概念）
        let title = if self.match_mode == 2 {
            i18n::tf("死斗  目标 {n} 分", &[("n", self.meta.config.win_score.to_string())])
        } else {
            i18n::tf(
                "第 {round} / {total} 局",
                &[("round", self.meta.round.to_string()), ("total", self.meta.config.total_rounds.to_string())],
            )
        };
        // 角色标记图例（只在有化身/国王的模式下提示）。
        let title = if self.match_mode == 3 {
            i18n::tf("{title}     化 = 化身", &[("title", title)])
        } else if self.match_mode == 4 {
            i18n::tf("{title}     王 = 国王", &[("title", title)])
        } else {
            title
        };
        draw_text(
            canvas,
            ctx,
            &title,
            22.0,
            Color::from_rgb(255, 220, 120),
            Point2 { x: sw / 2.0, y: y0 + 14.0 },
            true,
        )?;

        // 表头（draw_text 恒按 center.x 水平居中 → 传列中心点）
        let head_y = y0 + 52.0;
        let head_c = Color::from_rgb(150, 170, 200);
        for (label, cx) in [
            ("玩家", x0 + 70.0),
            ("分数", x0 + 185.0),
            ("击杀", x0 + 250.0),
            ("伤害", x0 + 325.0),
            ("存活", x0 + 430.0),
        ] {
            draw_text(canvas, ctx, label, 16.0, head_c, Point2 { x: cx, y: head_y }, true)?;
        }

        // 数据行
        for (i, row) in shown.iter().enumerate() {
            let y = head_y + 26.0 + i as f32 * ROW_H;
            match row {
                None => {
                    draw_text(
                        canvas,
                        ctx,
                        "…",
                        18.0,
                        Color::from_rgb(120, 130, 150),
                        Point2 { x: x0 + 70.0, y },
                        true,
                    )?;
                }
                Some((pid, score, kills, dmg, alive)) => {
                    let is_me = *pid == me;
                    let c = if is_me {
                        Color::from_rgb(255, 230, 140)
                    } else {
                        Color::from_rgb(215, 225, 240)
                    };
                    // 角色标记（模式 3 化身 / 模式 4 国王）：单字后缀，避免撑爆名字列宽。
                    let role = if self.world.avatar == Some(*pid) {
                        i18n::t("·化")
                    } else if self.world.kings.contains(pid) {
                        i18n::t("·王")
                    } else {
                        ""
                    };
                    let name = if is_me {
                        i18n::tf("{name}{role} (我)", &[("name", self.player_label(*pid)), ("role", role.to_string())])
                    } else {
                        format!("{}{role}", self.player_label(*pid))
                    };
                    draw_text(canvas, ctx, &name, 18.0, c, Point2 { x: x0 + 70.0, y }, true)?;
                    draw_text(canvas, ctx, &score.to_string(), 18.0, c, Point2 { x: x0 + 185.0, y }, true)?;
                    draw_text(canvas, ctx, &kills.to_string(), 18.0, c, Point2 { x: x0 + 250.0, y }, true)?;
                    draw_text(canvas, ctx, &format!("{dmg:.0}"), 18.0, c, Point2 { x: x0 + 325.0, y }, true)?;
                    let (s, ac) = if *alive {
                        ("存活", Color::from_rgb(130, 230, 150))
                    } else {
                        ("出局", Color::from_rgb(210, 120, 120))
                    };
                    draw_text(canvas, ctx, s, 18.0, ac, Point2 { x: x0 + 430.0, y }, true)?;
                }
            }
        }
        Ok(())
    }

    /// Steam 房间/就绪界面：列出成员昵称 + 就绪状态，按 U 就绪/取消，全就绪倒计时。
    #[cfg(feature = "steam")]
    /// **大厅覆盖层统一入口**（第 3 步）：所有会盖在大厅界面之上的东西都在这里画。
    ///
    /// 为什么要有它：原先每个子界面各自在自己那段代码里画编辑器，**漏一处就"看不见"**
    /// （本项目已发生 3 次）。今后新增覆盖层只改这里，且各子界面都在 `canvas.finish` 前调用它。
    #[cfg(feature = "steam")]
    fn draw_lobby_overlays(&mut self, canvas: &mut Canvas, ctx: &Context) -> GameResult {
        if self.room_cfg_edit {
            self.draw_room_cfg_editor(canvas, ctx)?;
        }
        Ok(())
    }

    /// 房间面板上的设置徽章：`默认（原版）` / `自定义 N 项`（host 另有 `[O]编辑` 提示）。
    #[cfg(feature = "steam")]
    fn draw_room_cfg_badge(&self, canvas: &mut Canvas, ctx: &Context) -> GameResult {
        let n = self.match_cfg.non_default_setting_count();
        let text = if n == 0 {
            i18n::t("房间设置：默认（原版）").to_string()
        } else {
            i18n::tf("房间设置：自定义 {n} 项 ⚠", &[("n", n.to_string())])
        };
        let col = if n == 0 {
            ui::theme::text_dim()
        } else {
            Color::from_rgb(255, 200, 90)
        };
        let edit_hint = if self.steam_host_ls.is_some() {
            "   [O] 编辑/查看"
        } else {
            "   [O] 查看"
        };
        let (sw, sh) = ui::view_size(ctx);
        ui::text_center(
            canvas, ctx,
            &format!("{text}{edit_hint}"),
            ui::theme::SMALL, col,
            sw / 2.0, sh * 0.075,
        )?;
        Ok(())
    }

    /// 房间设置编辑器覆盖层（`O` 打开）：分组页签 + 行列表 + 值 + 说明。
    /// 交互提示与逻辑同源（`settings_ui`）。
    #[cfg(feature = "steam")]
    fn draw_room_cfg_editor(&mut self, canvas: &mut Canvas, ctx: &Context) -> GameResult {
        // 鼠标命中盒每帧重建（与键盘同一条动作路径，见 `room_cfg_editor_input`）。
        self.room_cfg_hitboxes.clear();
        let mouse = ui::mouse_design(ctx);
        let (sw, sh) = ui::view_size(ctx);
        // 半透明底 + 面板
        let dim = Mesh::new_rectangle(
            &ctx.gfx,
            DrawMode::fill(),
            graphics::Rect::new(0.0, 0.0, sw, sh),
            Color::from_rgba(6, 8, 14, 225),
        )?;
        canvas.draw(&dim, graphics::DrawParam::new());
        let panel = layout::centered_panel(sw, sh, 0.72, 0.76);
        let (px, py, pw, ph) = (panel.x, panel.y, panel.w, panel.h);
        let panel = Mesh::new_rectangle(
            &ctx.gfx,
            DrawMode::fill(),
            graphics::Rect::new(px, py, pw, ph),
            Color::from_rgba(20, 24, 34, 245),
        )?;
        canvas.draw(&panel, graphics::DrawParam::new());

        let draft = self.room_edits.view(self.editable_lobby());
        let read_only = !self.room_cfg_create_mode && draft.is_none();
        let (cfg, room_meta) = draft.unwrap_or((&self.match_cfg, &self.room_meta));
        let n = cfg.non_default_setting_count();
        if read_only {
            ui::text_center(
                canvas, ctx,
                self.room_view_hint(),
                ui::theme::SMALL,
                layout::text_custom(),
                sw / 2.0,
                py + 8.0,
            )?;
        }
        // 标题区分两种模式：创建（建房前）/ 房间内（编辑进行中的房间）。
        let title = if self.room_cfg_create_mode {
            i18n::tf("创建房间 · 设置   （自定义 {n} 项）", &[("n", n.to_string())])
        } else {
            i18n::tf("房间设置   （自定义 {n} 项）", &[("n", n.to_string())])
        };
        ui::text_center(
            canvas, ctx,
            &title,
            ui::theme::TITLE,
            layout::border_selected(),
            sw / 2.0,
            py + 26.0,
        )?;

        // 分组页签
        let mut tx = px + 24.0;
        for g in settings_ui::Group::ALL {
            let sel = g == self.room_cfg_group;
            // 页签命中区（含 hover 底色）
            let tab_rect = graphics::Rect::new(tx - 6.0, py + 48.0, 100.0, 26.0);
            let hover = !sel && tab_rect.contains(mouse);
            if sel || hover {
                let tb = Mesh::new_rectangle(
                    &ctx.gfx, DrawMode::fill(), tab_rect,
                    if sel { ui::theme::row_selected() } else { ui::theme::row_hover() },
                )?;
                canvas.draw(&tb, graphics::DrawParam::new());
            }
            let col = if sel {
                layout::border_selected()
            } else if hover {
                ui::theme::text()
            } else {
                ui::theme::text_dim()
            };
            ui::text_left(
                canvas, ctx,
                &format!("[{}] {}", g.hotkey().to_uppercase(), g.name()),
                ui::theme::BODY, col, tx, py + 56.0,
            )?;
            self.room_cfg_hitboxes.push((tab_rect, RoomCfgAction::Group(g)));
            tx += 110.0;
        }

        // 行列表
        let rows = settings_ui::SettingId::rows(self.room_cfg_group);
        let row_w = pw - 48.0;
        // 行在"内容区"内等分（内容区 = 面板去掉标题/页签/底部提示）；
        // 底部预留 **96px**：够放「说明行 + 快捷键提示行 + 30px 按钮行」三段互不重叠。
        let content = graphics::Rect::new(px + 24.0, py + 80.0, row_w, ph - 80.0 - 96.0);
        for (i, &id) in rows.iter().enumerate() {
            let row_rect = layout::row_in(content, i, rows.len().max(1));
            let y = row_rect.y;
            let sel = i == self.room_cfg_row;
            let hover = !sel && row_rect.contains(mouse);
            // hover 底色（选中行不加底，保持原有文字高亮风格）
            if hover {
                let hb = Mesh::new_rectangle(
                    &ctx.gfx, DrawMode::fill(), row_rect,
                    Color::from_rgba(58, 68, 88, 90),
                )?;
                canvas.draw(&hb, graphics::DrawParam::new());
            }
            self.room_cfg_hitboxes.push((row_rect, RoomCfgAction::Row(i)));
            let custom = settings_ui::is_custom(cfg, id);
            let col = if id.is_readonly() || id.is_locked() {
                layout::text_dim() // 只读/锁定项（如人数上限、地图形状）:醒目度降低
            } else if sel {
                layout::text_accent()
            } else if custom {
                layout::text_custom()
            } else {
                ui::theme::text()
            };
            ui::text_left(
                canvas, ctx,
                &format!("{}{}", if sel { "▶ " } else { "  " }, id.label()),
                ui::theme::BODY, col, px + 24.0, y,
            )?;
            // 值文本：按数据源取（MatchConfig → value_text；大厅元数据 → meta_value）
            let base_txt = if id.target() == settings_ui::SettingTarget::Meta {
                settings_ui::meta_value(room_meta, id)
            } else {
                settings_ui::value_text(cfg, id)
            };
            let val_txt = if sel {
                match &self.room_cfg_input {
                    Some(buf) => i18n::tf("[输入 {buf}_]", &[("buf", buf.clone())]),
                    None => base_txt,
                }
            } else {
                base_txt
            };
            ui::text_right(
                canvas, ctx,
                &val_txt,
                ui::theme::BODY, col, px + 24.0 + row_w, y,
            )?;
        }

        // 说明 + 操作提示
        if let Some(&id) = rows.get(self.room_cfg_row.min(rows.len().saturating_sub(1))) {
            ui::text_center(
                canvas, ctx,
                settings_ui::SettingId::hint(id),
                ui::theme::SMALL,
                ui::theme::text_dim(),
                sw / 2.0,
                py + ph - 90.0,
            )?;
        }
        let hint_line = if read_only {
            "[只读] A/Z/X/C/V 分组 · ↑↓ 选择 · Esc 或 O 关闭"
        } else if self.room_cfg_input.is_some() {
            "输入中：回车 提交 · Esc 取消本次输入（提交/取消后再按 Esc/O 关闭）"
        } else if self.room_cfg_create_mode {
            "A/Z/X/C/V 分组 · ↑↓ 选择 · ←→ 档位 · T 或 Shift+回车 输入 · 回车/右下按钮 创建房间 · Esc 取消"
        } else {
            "A/Z/X/C/V 分组 · ↑↓ 选择 · ←→ 档位 · 回车/T 编辑当前行 · O 保存并关闭 · Esc 不保存"
        };
        // `room_cfg_hint` 非空（如“只读”）时覆盖键位提示，给出一行反馈。
        let (shown, col) = if self.room_cfg_hint.is_empty() {
            (hint_line, Color::from_rgb(160, 200, 255))
        } else {
            (self.room_cfg_hint.as_str(), Color::from_rgb(255, 200, 120))
        };
        ui::text_center(
            canvas, ctx,
            shown,
            ui::theme::SMALL,
            col,
            sw / 2.0,
            py + ph - 68.0,
        )?;
        // 右下角操作按钮（按模式不同）：
        // - 建房：创建房间 / 取消；- 房内（房主）：保存 / 不保存；- 只读（客户端）：关闭。
        let buttons: Vec<(&str, RoomCfgAction, bool, &str)> = if self.room_cfg_create_mode {
            vec![
                ("创建房间", RoomCfgAction::Build, true, "回车"),
                ("取消", RoomCfgAction::Cancel, false, "Esc"),
            ]
        } else if read_only {
            vec![("关闭", RoomCfgAction::Save, false, "Esc")]
        } else {
            vec![
                ("保存", RoomCfgAction::Save, true, "O"),
                ("不保存", RoomCfgAction::Discard, false, "Esc"),
            ]
        };
        let bw = 150.0;
        let bh = 30.0;
        // 按钮行独占最底一段（上两行是说明/快捷键提示），不再压住文字提示。
        let by = py + ph - 44.0;
        let mut bx = px + pw - 24.0 - bw;
        for (label, act, primary, hint) in buttons.iter() {
            let r = graphics::Rect::new(bx, by, bw, bh);
            let hover = r.contains(mouse);
            ui::paint_row(canvas, ctx, r, false, hover)?;
            let col = if hover {
                ui::theme::text()
            } else if *primary {
                ui::theme::accent()
            } else {
                ui::theme::text_dim()
            };
            // 按键提示：有对应快捷键的按钮标出（如 `[回车]`/`[O]`/`[Esc]`）。
            let txt = if hint.is_empty() {
                (*label).to_string()
            } else {
                format!("{label}  [{hint}]")
            };
            ui::text_center(canvas, ctx, &txt, ui::theme::SMALL, col, r.x + bw / 2.0, by + 7.0)?;
            self.room_cfg_hitboxes.push((r, *act));
            bx -= bw + 10.0;
        }
        Ok(())
    }

    #[cfg(feature = "steam")]
    fn draw_steam_ready_overlay(&mut self, canvas: &mut Canvas, ctx: &Context) -> GameResult {
        self.draw_room_cfg_badge(canvas, ctx)?;
        let (sw, sh) = ui::view_size(ctx);
        let dim = Mesh::new_rectangle(&ctx.gfx, DrawMode::fill(), graphics::Rect::new(0.0, 0.0, sw, sh), Color::from_rgba(8, 10, 16, 225))?;
        canvas.draw(&dim, graphics::DrawParam::new());
        let cx = sw / 2.0;
        draw_text(canvas, ctx, "房间 - 等待所有人就绪", 40.0, layout::border_selected(), Point2 { x: cx, y: sh * 0.18 }, true)?;
        // 只有房主显示等待室的锁状态。
        let (rname, rnote) = self.steam_current_room_info();
        let n_in = self.steam_roster.len();
        let lock_txt = if self.steam_room_lock.locked { i18n::t("[锁]") } else { i18n::t("[开]") };
        let mut roomline = i18n::tf(
            "房间：{name}    人数 {n}    版本 v{v}",
            &[
                ("name", rname.clone()),
                ("n", n_in.to_string()),
                ("v", game_core::PROTOCOL_VERSION.to_string()),
            ],
        );
        if self.steam_host_ls.is_some() {
            roomline.push_str(&format!("   {lock_txt}"));
        }
        draw_text(canvas, ctx, &roomline, 20.0, Color::from_rgb(190, 200, 215), Point2 { x: cx, y: sh * 0.18 + 40.0 }, true)?;
        if !rnote.is_empty() {
            draw_text(canvas, ctx, &i18n::tf("备注：{note}", &[("note", rnote.clone())]), 18.0, Color::from_rgb(170, 180, 195), Point2 { x: cx, y: sh * 0.18 + 66.0 }, true)?;
        }
        let flow_y = if rnote.is_empty() { sh * 0.18 + 66.0 } else { sh * 0.18 + 92.0 };
        #[cfg(feature = "unified-ffa")]
        let cancelled = self.unified_gate.cancelled;
        #[cfg(not(feature = "unified-ffa"))]
        let cancelled = false;
        let (flow, color) = if cancelled {
            ("开局已取消，请重新核对房间成员、设置和准备状态", Color::from_rgb(255, 220, 120))
        } else {
            ("流程：全员就绪 → 倒计时 → 技能配置 → 配好后自动开战", Color::from_rgb(160, 172, 190))
        };
        draw_text(canvas, ctx, flow, 18.0, color, Point2 { x: cx, y: flow_y }, true)?;
        // 主操作行（flow_y+48）画成可点击按钮：等效键盘 U（就绪/取消）或房主回车（开始倒计时）。
        // 倒计时锁定窗口内不可点（与键盘 U 一致）。
        let by = flow_y + 48.0;
        let countdown_locked = self.room_countdown_locked();
        let host_start_action = self.steam_host_ls.is_some() && self.steam_manual_start_pending && !self.steam_manual_countdown;
        let actionable = host_start_action || !countdown_locked;
        let btn_bg = if actionable { Color::from_rgb(48, 66, 50) } else { Color::from_rgb(34, 38, 44) };
        let btn_border = if actionable { Color::from_rgb(90, 220, 130) } else { Color::from_rgb(80, 86, 96) };
        let btn_rect = graphics::Rect::new(cx - 280.0, by - 24.0, 560.0, 48.0);
        let bg = Mesh::new_rectangle(&ctx.gfx, DrawMode::fill(), btn_rect, btn_bg)?;
        canvas.draw(&bg, graphics::DrawParam::new());
        let border = Mesh::new_rectangle(&ctx.gfx, DrawMode::stroke(2.0), btn_rect, btn_border)?;
        canvas.draw(&border, graphics::DrawParam::new());
        // 鼠标悬停高亮（仅可点时）。
        if actionable {
            let mpos = ui::mouse_design(ctx);
            if btn_rect.contains(mpos) {
                let hl = Mesh::new_rectangle(&ctx.gfx, DrawMode::fill(), btn_rect, Color::from_rgba(90, 220, 130, 40))?;
                canvas.draw(&hl, graphics::DrawParam::new());
            }
        }
        // 倒计时提示：优先区分「不满员由房主手动确认」与「满员全员就绪」，否则会显示成误导的"全员就绪"。
        if self.steam_manual_countdown {
            // host 本机：不满员手动倒计时（本地直接数秒）。
            let secs = self.steam_countdown.max(0.0);
            let hint = if secs <= STEAM_COUNTDOWN_LOCK_SECS { "即将开始（不可取消）" } else { "按 U 可取消" };
            draw_text(canvas, ctx, &i18n::tf("人数不足（已入 {n}）：房主已确认，{secs} 秒后进配置（{hint}）", &[("n", n_in.to_string()), ("secs", format!("{secs:.0}")), ("hint", i18n::t(hint).to_string())]), 26.0, Color::from_rgb(90, 220, 130), Point2 { x: cx, y: flow_y + 48.0 }, true)?;
        } else if self.steam_manual_ms > 0 {
            // client 端：收到 host 广播的不满足手动倒计时剩余毫秒，跨端显示同一倒计时。
            let secs = (self.steam_manual_ms as f32) / 1000.0;
            let hint = if secs <= STEAM_COUNTDOWN_LOCK_SECS { "即将开始（不可取消）" } else { "按 U 可取消" };
            draw_text(canvas, ctx, &i18n::tf("人数不足（已入 {n}）：房主已确认，{secs} 秒后进配置（{hint}）", &[("n", n_in.to_string()), ("secs", format!("{secs:.0}")), ("hint", i18n::t(hint).to_string())]), 26.0, Color::from_rgb(90, 220, 130), Point2 { x: cx, y: flow_y + 48.0 }, true)?;
        } else if self.steam_all_ready {
            let hint = if countdown_locked { "即将开始（不可取消）" } else { "按 U 可取消" };
            draw_text(canvas, ctx, &i18n::tf("全员就绪：{secs} 秒后进配置（{hint}）", &[("secs", format!("{:.0}", self.steam_countdown.max(0.0))), ("hint", i18n::t(hint).to_string())]), 28.0, Color::from_rgb(90, 220, 130), Point2 { x: cx, y: flow_y + 48.0 }, true)?;
        } else if self.steam_host_ls.is_some() && self.steam_manual_start_pending {
            // 不满员但在线者都就绪：不自动倒计时，由 host 按回车确认后才开始倒计时。
            draw_text(canvas, ctx, &i18n::tf("人数不足（已入 {n}）：当前全员就绪，按回车 开始倒计时", &[("n", n_in.to_string())]), 26.0, Color::from_rgb(255, 220, 120), Point2 { x: cx, y: flow_y + 48.0 }, true)?;
        } else if self.steam_local_ready {
            // 本机已就绪但还没全员就绪：别再提示“按 U 就绪”（那会让人以为自己没准备好）。
            let hint = if self.steam_host_ls.is_some() {
                "已就绪：等其他人就绪（人数不足时由你按回车开始）"
            } else {
                "已就绪：等其他人就绪"
            };
            draw_text(canvas, ctx, hint, 26.0, layout::text_dim(), Point2 { x: cx, y: flow_y + 48.0 }, true)?;
        } else {
            draw_text(canvas, ctx, "▶ 按 U 就绪（再按 U 取消）", 28.0, Color::from_rgb(255, 240, 120), Point2 { x: cx, y: flow_y + 48.0 }, true)?;
        }
        // host 附加“房间设置”入口，显示在底部。（`E` 已退休，统一为 `O`。）
        if self.steam_host_ls.is_some() {
            draw_text(canvas, ctx, "O 房间设置    L 锁定/解锁等待室    I 邀请好友    Q 退出房间", 19.0, Color::from_rgb(160, 200, 255), Point2 { x: cx, y: sh * 0.90 }, true)?;
        } else {
            draw_text(canvas, ctx, "U 就绪/取消    O 查看设置    I 邀请好友    Q 退出房间", 19.0, Color::from_rgb(160, 200, 255), Point2 { x: cx, y: sh * 0.90 }, true)?;
        }
        draw_text(canvas, ctx, "== 就绪状态 ==", 20.0, Color::from_rgb(200, 210, 220), Point2 { x: cx, y: sh * 0.42 }, true)?;
        let mut y = sh * 0.42 + 32.0;
        let roster_lookup = |slot: u8, fallback: bool| -> bool {
            self.steam_roster_ready
                .iter()
                .find(|(s, _)| *s == slot)
                .map(|(_, r)| *r)
                .unwrap_or(fallback)
        };
        let card_w = (sw * 0.46).min(520.0);
        let card_x = cx - card_w / 2.0;
        for (slot, name, id) in self.steam_roster.iter() {
            let is_me = *slot == self.steam_my_index;
            let (ready, col) = if is_me {
                (self.steam_local_ready, if self.steam_local_ready { Color::from_rgb(90, 220, 130) } else { Color::from_rgb(220, 220, 225) })
            } else if let Some(host) = self.steam_host_ls.as_ref() {
                // host 本机：直接读 HostLockstep 里的各 client 就绪。
                let r = host.client_ready(*slot);
                (r, if r { Color::from_rgb(90, 220, 130) } else { Color::from_rgb(220, 220, 225) })
            } else {
                // client 本机：用 host 广播的就绪状态快照（多人一致界面）。
                let r = roster_lookup(*slot, false);
                (r, if r { Color::from_rgb(90, 220, 130) } else { Color::from_rgb(220, 220, 225) })
            };
            // 成员卡片背景（就绪偏绿、未就绪深灰），与主菜单/配置界面卡片视觉一致。
            let bg_col = if ready { Color::from_rgb(34, 58, 44) } else { layout::bg_normal() };
            let bg = Mesh::new_rectangle(&ctx.gfx, DrawMode::fill(), graphics::Rect::new(card_x, y - 6.0, card_w, 44.0), bg_col)?;
            canvas.draw(&bg, graphics::DrawParam::new());
            let mark = if ready { "[v]" } else { "[ ]" };
            let me_tag = if is_me { i18n::t("（我）") } else { "" };
            draw_text(canvas, ctx, &format!("  {mark}  {name}{me_tag}"), 26.0, col, Point2 { x: card_x + 90.0, y }, true)?;
            // 延迟：画在卡片右端（没测到显示“--”）。
            let ping_txt = match self.steam_ping_of(*id) {
                Some(ms) => format!("{ms} ms"),
                None => "-- ms".to_string(),
            };
            draw_text(canvas, ctx, &ping_txt, 18.0, Color::from_rgb(150, 175, 205), Point2 { x: card_x + card_w - 60.0, y: y + 2.0 }, true)?;
            // 头像：画在卡片左侧外面（卡片内的昵称是居中排的，塞进去会压字），没拉到就留空。
            self.steam_draw_avatar(canvas, *id, card_x - 36.0, y - 4.0, 30.0);
            y += 46.0;
        }
        // 「邀请好友」面板（按 I 展开）：画在成员列表下方（`y` 即成员列表末尾），卡片样式与成员列表一致。
        #[cfg(feature = "steam")]
        if self.steam_friend_list {
            self.draw_steam_friend_panel(canvas, ctx, y)?;
        }
        Ok(())
    }

    /// 绘制「邀请好友」面板：好友昵称 + 在线/离线 + 是否已在房间；选中项高亮，行数按剩余空间自适应（最多 4 行）。
    /// `roster_end_y` 是成员列表画完后的 y，面板从它下面开始，避免与成员列表叠在一起。
    #[cfg(feature = "steam")]
    fn draw_steam_friend_panel(&self, canvas: &mut Canvas, ctx: &Context, roster_end_y: f32) -> GameResult {
        let (sw, sh) = ui::view_size(ctx);
        let cx = sw / 2.0;
        let title_y = (roster_end_y + 14.0).max(sh * 0.58);
        let hint_y = sh * 0.83; // 面板操作提示
        let card_w = (sw * 0.46).min(520.0);
        let card_x = cx - card_w / 2.0;
        draw_text(canvas, ctx, "== 邀请好友 ==", 20.0, Color::from_rgb(200, 210, 220), Point2 { x: cx, y: title_y }, true)?;
        if self.steam_friends.is_empty() {
            draw_text(canvas, ctx, "（暂无好友 / 正在拉取…）", 20.0, Color::from_rgb(170, 178, 194), Point2 { x: cx, y: title_y + 34.0 }, true)?;
        } else {
            const ROW_H: f32 = 38.0;
            // 面板能放几行取决于离底部提示还剩多少空间（人数多时自然少放几行）。
            let fit = ((hint_y - (title_y + 30.0)) / ROW_H).floor() as usize;
            let max_rows = fit.clamp(1, 4);
            let n = self.steam_friends.len();
            // 选中项滚出可视窗口时，窗口跟着走（保证选中行总是可见）。
            let start = if n <= max_rows {
                0
            } else {
                (self.steam_friend_selection + 1).saturating_sub(max_rows).min(n - max_rows)
            };
            let mut y = title_y + 34.0;
            for i in start..(start + max_rows).min(n) {
                let f = &self.steam_friends[i];
                let selected = i == self.steam_friend_selection;
                let bg_col = if selected { Color::from_rgb(52, 60, 74) } else { Color::from_rgb(30, 34, 44) };
                let bg = Mesh::new_rectangle(&ctx.gfx, DrawMode::fill(), graphics::Rect::new(card_x, y - 6.0, card_w, 36.0), bg_col)?;
                canvas.draw(&bg, graphics::DrawParam::new());
                let mark = if selected { "[v]" } else { "[ ]" };
                let tag = if f.in_lobby {
                    i18n::t("（已在房间）")
                } else if f.online {
                    i18n::t("（在线）")
                } else {
                    i18n::t("（离线）")
                };
                let col = if selected { Color::WHITE } else { Color::from_rgb(205, 210, 222) };
                let name = if f.name.is_empty() { f.id.to_string() } else { f.name.clone() };
                draw_text(canvas, ctx, &format!("  {mark}  {name}{tag}"), 20.0, col, Point2 { x: card_x + 60.0, y }, true)?;
                // 头像（与成员列表同一位置：卡片左侧外面）。
                self.steam_draw_avatar(canvas, f.id, card_x - 36.0, y - 4.0, 30.0);
                y += 38.0;
            }
        }
        draw_text(canvas, ctx, "↑/↓ 选择    回车 邀请    A Steam 邀请窗口    R 刷新    I/Q 收起", 17.0, Color::from_rgb(160, 200, 255), Point2 { x: cx, y: hint_y }, true)?;
        if !self.steam_friend_hint.is_empty() {
            draw_text(canvas, ctx, i18n::t(&self.steam_friend_hint), 18.0, Color::from_rgb(255, 220, 120), Point2 { x: cx, y: hint_y + 24.0 }, true)?;
        }
        Ok(())
    }

    /// 对局内 Esc 菜单的输入处理（开关/导航/确认/执行）。
    /// 返回 `true` = 已执行「返回主菜单」或「退出游戏」，调用方应立即 `return Ok(())`。
    fn escape_menu_update(&mut self, ctx: &mut Context, keys: &MatchMenuKeys) -> bool {
        // Esc：关闭已打开的菜单；未打开则打开。
        if keys.escape {
            if self.escape_menu {
                self.escape_menu = false;
                self.escape_menu_confirm = None;
            } else {
                self.escape_menu = true;
                self.escape_menu_selection = 0;
                self.escape_menu_confirm = None;
                // 打开菜单：清掉在途输入，避免关闭后误施法/误移动。
                self.clear_match_transient_input();
                self.audio.play(audio::AudioCue::UiConfirm);
            }
            return false;
        }
        if !self.escape_menu {
            return false;
        }
        let items = escape_menu_items(self.steam_active());
        let n = items.len();
        // 上下选择（移动即取消已挂起的二次确认）。
        if keys.up {
            self.escape_menu_selection = next_escape_selection(self.escape_menu_selection, -1, n);
            self.escape_menu_confirm = None;
        } else if keys.down {
            self.escape_menu_selection = next_escape_selection(self.escape_menu_selection, 1, n);
            self.escape_menu_confirm = None;
        }
        // 鼠标点击行（与绘制共用 `escape_menu_rows` 几何）。
        let mut act: Option<usize> = None;
        if ctx.mouse.button_just_pressed(ggez::input::mouse::MouseButton::Left) {
            let m = ui::mouse_design(ctx);
            let (sw, sh) = ui::view_size(ctx);
            for (i, r) in escape_menu_rows(sw, sh, self.steam_active()).iter().enumerate() {
                if r.contains(m) {
                    act = Some(i);
                    break;
                }
            }
        }
        // 回车确认（含小键盘回车 `\r`）。
        if act.is_none() && keys.enter {
            act = Some(self.escape_menu_selection);
        }
        if let Some(i) = act {
            if i >= n {
                return false;
            }
            #[cfg(feature = "steam")]
            if self.net_diag && self.net_cfg != NetCfgSync::Idle {
                eprintln!("[steam-pause] shop menu confirm row={i} config={:?}", self.net_cfg);
            }
            self.escape_menu_selection = i;
            match items[i] {
                EscapeChoice::Continue => {
                    self.escape_menu = false;
                    self.escape_menu_confirm = None;
                }
                EscapeChoice::TogglePause => {
                    // R7b：联机暂停/恢复——普通项（菜单已是两步，无需二次确认）。
                    #[cfg(feature = "steam")]
                    {
                        if self.steam_migrating {
                            self.escape_menu_confirm = None;
                            return false;
                        }
                        let paused = self.steam_paused_now();
                        let remaining = self.steam_pause_remaining_mine();
                        if self.net_diag && self.net_cfg != NetCfgSync::Idle {
                            eprintln!("[steam-pause] shop menu toggle paused={paused} budget={} remaining={remaining}", self.match_cfg.pause_budget);
                        }
                        if !paused && self.match_cfg.pause_budget == 0 {
                            let now = ctx.time.time_since_start().as_secs_f64();
                            self.pause_toast = (i18n::t("本局已禁用暂停").to_string(), now + 2.5);
                        } else if !paused && remaining == 0 {
                            let now = ctx.time.time_since_start().as_secs_f64();
                            self.pause_toast = (i18n::t("暂停次数已用尽").to_string(), now + 2.5);
                        } else {
                            self.pause_pending = Some(!paused);
                        }
                    }
                    self.escape_menu = false;
                    self.escape_menu_confirm = None;
                }
                choice @ (EscapeChoice::LeaveMatch | EscapeChoice::QuitGame) => {
                    if self.escape_menu_confirm == Some(i) {
                        // 二次确认通过 → 执行。
                        self.escape_menu_confirm = None;
                        match choice {
                            EscapeChoice::LeaveMatch => {
                                self.leave_match();
                                return true;
                            }
                            EscapeChoice::QuitGame => {
                                ctx.request_quit();
                                return true;
                            }
                            _ => {}
                        }
                    } else {
                        // 首次触发危险项：进入等待二次确认（同一项再按一次才执行）。
                        self.escape_menu_confirm = Some(i);
                    }
                }
            }
        }
        false
    }

    fn route_match_input(&mut self, ctx: &mut Context, keys: &MatchMenuKeys) -> MatchInput {
        #[cfg(feature = "steam")]
        {
            // Always drain chat messages; an open overlay already prevents chat from taking input.
            let chat_used = self.match_chat_update(ctx);
            if self.pause_confirm {
                self.pause_confirm_update(ctx, keys);
                return MatchInput::Overlay;
            }
            if chat_used {
                return MatchInput::Overlay;
            }
            if let Some(input) = keys.migration_input(self.steam_migrating, self.escape_menu) {
                if input == MatchInput::LeftMatch {
                    self.leave_match();
                }
                return input;
            }
        }

        let menu_was_open = self.escape_menu;
        if self.escape_menu_update(ctx, keys) {
            return MatchInput::LeftMatch;
        }
        if menu_was_open || self.escape_menu {
            return MatchInput::Overlay;
        }

        #[cfg(feature = "steam")]
        if self.steam_active()
            && matches!(self.meta.phase, MatchPhase::Learning | MatchPhase::Fighting)
            && !self.steam_rejoin_handshaking
            && !self.steam_migrating
        {
            self.steam_pause_try_open(ctx);
            if self.pause_confirm {
                return MatchInput::Overlay;
            }
        }
        MatchInput::Gameplay
    }

    /// 窗口化时要用的窗口尺寸（固定档；自适应则按当前显示器物理尺寸算）。
    fn windowed_size(&self, ctx: &Context) -> (f32, f32) {
        match self.local_settings.window_resolution.fixed_dimensions() {
            Some(dims) => dims,
            None => {
                let (mw, mh) = ctx
                    .gfx
                    .window()
                    .current_monitor()
                    .map(|m| {
                        let sz = m.size();
                        (sz.width as f32, sz.height as f32)
                    })
                    .unwrap_or((1280.0, 720.0));
                local_settings::adaptive_window_size(mw, mh)
            }
        }
    }

    /// 应用显示设置（窗口尺寸/全屏）。启动与改设置后调用（需 `ctx`）。
    fn apply_display_settings(&mut self, ctx: &mut Context) {
        use ggez::conf::{FullscreenType, WindowMode};
        use local_settings::FullscreenPref;
        match self.local_settings.fullscreen {
            FullscreenPref::Windowed => {
                let (w, h) = self.windowed_size(ctx);
                let mode = WindowMode::default()
                    .dimensions(w, h)
                    .resizable(true)
                    .fullscreen_type(FullscreenType::Windowed);
                if let Err(e) = ctx.gfx.set_mode(mode) {
                    eprintln!("[display] 应用窗口设置失败（忽略）：{e:?}");
                } else {
                    eprintln!("[display] 窗口 {}×{}", w as i32, h as i32);
                }
            }
            FullscreenPref::Borderless => {
                // 无边框全屏：跟随当前显示器，零约束（ggez `Desktop`）。
                if let Err(e) = ctx.gfx.set_fullscreen(FullscreenType::Desktop) {
                    eprintln!("[display] 无边框全屏失败（忽略）：{e:?}");
                } else {
                    eprintln!("[display] 无边框全屏");
                }
            }
            FullscreenPref::Exclusive => {
                // 独占全屏：以当前显示器物理尺寸匹配一个 video mode；失败回退无边框。
                let target = ctx.gfx.window().current_monitor().map(|m| m.size());
                let ok = match target {
                    Some(sz) => {
                        let mode = WindowMode::default()
                            .dimensions(sz.width as f32, sz.height as f32)
                            .fullscreen_type(FullscreenType::True);
                        ctx.gfx.set_mode(mode).is_ok()
                    }
                    None => false,
                };
                if ok {
                    eprintln!("[display] 独占全屏");
                } else {
                    eprintln!("[display] 独占全屏不可用，回退无边框全屏");
                    if let Err(error) = ctx.gfx.set_fullscreen(FullscreenType::Desktop) {
                        eprintln!("[display] 回退无边框全屏失败：{error:?}");
                    }
                }
            }
        }
    }

    /// 清空本机在对局中的临时输入残留（阵亡或打开退出菜单）。
    fn clear_match_transient_input(&mut self) {
        self.ime_shortcuts = ImeShortcutInput::default();
        self.player_target = None;
        self.player_target_accepted = false;
        self.pending_cast = None;
        self.skill_aim.cancel();
        self.queued_cmds.clear();
        self.pending_clear_signal = false;
        self.pending_stop_signal = false;
        self.pending_phoenix_order = false;
        self.self_was_busy = false;
    }

    /// 主动离开本局（退出菜单「返回主菜单」）：复用 `reset_to_main_menu` 的全量拆除。
    fn leave_match(&mut self) {
        eprintln!("[exit] escape menu -> leave match");
        self.broadcast_steam_leave();
        #[cfg(feature = "steam")]
        self.steam_handoff_before_leaving_match();
        #[cfg(feature = "unified-ffa")]
        if let Some(run) = &mut self.unified {
            run.end_segment(steam::timeline::gui::recording::SegmentEnd::Menu, &self.world, &self.meta);
        }
        // 我离开本局：保留会话（可回主菜单重新加入）。
        self.reset_to_main_menu(true);
    }

    /// 主动离开/退出前：写会话（保留，供重新加入）+ 广播 `Leave`（best-effort），
    /// 让其余端**立即**开始迁移（不必等 3s 心跳超时）。host/client 通用。
    #[cfg(feature = "steam")]
    fn broadcast_steam_leave(&mut self) {
        if !self.steam_active() {
            return;
        }
        self.persist_rejoin_session();
        #[cfg(feature = "unified-ffa")]
        self.save_unified_checkpoint(true);
        // Only legacy shops upload profiles. Unified orders already took effect in frames.
        if !self.unified_active() {
            let cfg = self.local_player_cfg();
            let round = self.steam_config_round();
            if !cfg.is_empty() {
                if let Some(c) = self.steam_cli_ls.as_mut() {
                    c.set_config_round(round);
                    let _ = c.send_cfg(&cfg);
                }
            }
        }
        if let Some(h) = self.steam_host_ls.as_mut() {
            h.broadcast_leave(self.steam_my_id);
        } else if let Some(c) = self.steam_cli_ls.as_mut() {
            let _ = c.send_leave(self.steam_my_id);
        }
        eprintln!("[exit] steam leave broadcast sent (host={})", self.steam_host_ls.is_some());
    }
    #[cfg(not(feature = "steam"))]
    fn broadcast_steam_leave(&mut self) {}

    /// L4：世界槽位 `i` 对应的玩家是否「已离开」（主动离开或掉线）；依据 host 广播的统一在线集 `steam_online`。仅 Steam 联机有效。
    #[cfg(feature = "steam")]
    fn player_left(&self, i: usize) -> bool {
        if !self.steam_active() || self.steam_participants.len() <= i {
            return false;
        }
        let id = self.steam_participants[i];
        id != 0 && !self.steam_online.contains(&id)
    }
    #[cfg(not(feature = "steam"))]
    fn player_left(&self, _i: usize) -> bool {
        false
    }


    /// E1：学习期（`MatchPhase::Learning`）的轻量网络节拍。
    /// World 不步进、没有帧，故：
    /// - host 每帧 `poll` + **静态快照**（world+meta，`seq` 不变）作为心跳/归队源 + 在线集广播；
    /// - client 每帧上行 `RoomState` 心跳、收 host 包（`pump_learning`），并以"是否收到 host 包"做**学习期存活判定**。
    ///
    /// 学习期 host 掉线/退出 → 也走**主机迁移**（与对战期同一状态机），而不是直接弹覆盖层结束整局。
    #[cfg(feature = "steam")]
    fn steam_config_round(&self) -> u32 {
        // During inter-round Learning, Meta still describes the round just settled.
        self.meta.round + u32::from(self.meta.phase == MatchPhase::Learning && !self.meta.is_first_config())
    }

    #[cfg(feature = "steam")]
    fn log_steam_shop_verified(&self) {
        logging::log(&format!("[cfg-sync] shop verified -> fighting round {}", self.meta.round));
        if self.net_diag {
            let profiles: Vec<_> = self.meta.profiles.iter()
                .map(|profile| (profile.player_id, profile.gold, &profile.items))
                .collect();
            logging::log(&format!("[cfg-sync] verified shop round={} profiles={profiles:?}", self.meta.round));
        }
    }

    #[cfg(feature = "steam")]
    fn steam_learning_net_tick(&mut self, now: f64) -> GameResult<()> {
        let round = self.steam_config_round();
        if let Some(mut host) = std::mem::take(&mut self.steam_host_ls) {
            host.set_config_round(round);
            steam::refresh_takeover_authority(&mut host, self.steam_lobby_id);
            let mut rcv = vec![0u8; 256 * 1024];
            // 收心跳 / Leave / ReconnectReq / 配置。
            host.poll(&mut rcv);
            // R4②：学习期也要自栅栏——若 Steam 把 owner 移交给别人（如本端断网恢复后 owner 已变），
            // 本端应立即退位转 client 归队，而不是继续当“僵尸 host”（修：恢复后不自动归队/回菜单）。
            if self.steam_net_ticks % 30 == 1 {
                if let Some(lid) = self.steam_lobby_id {
                    let owner = net_steam::session::lobby_owner(host.transport_ref(), lid);
                    if self.net_diag {
                        eprintln!(
                            "[netdiag] SELF-FENCE check(learning): owner={owner} me={} participants={:?}",
                            self.steam_my_id, self.steam_participants
                        );
                    }
                    if steam::should_self_fence(owner, self.steam_my_id, &self.steam_participants) {
                        eprintln!(
                            "[steam-host] SELF-FENCE(learning): lobby owner is {owner}, not me ({}); stepping down",
                            self.steam_my_id
                        );
                        if self.steam_begin_rejoin_as_client(host, owner) {
                            return Ok(());
                        }
                        self.reset_to_main_menu(true);
                        return Ok(());
                    }
                }
            }
            // M2：把**新收到的购买**增量应用到 `meta`（学习期也 host 权威）⇒ 静态快照即“聚合真值”，
            // 迁移/归队都能保住所有人的购买 + 金币（否则只缓冲在 `cfgs`、等到配置同步才应用）。
            let new_cfgs = if self.pre_game_config {
                host.drain_new_room_cfgs()
            } else {
                host.drain_new_cfgs()
            };
            let applied_cfgs = !new_cfgs.is_empty();
            if applied_cfgs {
                self.apply_player_cfgs(&new_cfgs);
            }
            // 学习期也判掉线（否则 all_cfgs 会等一个已死端 → 全员卡局）。
            for dropped_idx in host.auto_drop_silent(now, STEAM_CLIENT_SILENT_SECS) {
                // 带上 SteamID：便于事后对号（体面信息，不看 id 很难知道是哪个玩家被掉）。
                let sid = self.steam_participants.get(dropped_idx as usize).copied().unwrap_or(0);
                logging::log(&format!("[steam-host] AUTO-DROP client {dropped_idx} (steamid={sid}, learning idle) -> continue"));
            }
            // 注：**不再因“所有客户端都掉线”而自动退出**——host 继续单人对桩子打下去（用户定调）。
            // 真正的“被取代/P2P 隔离”仍由下方/对局期的**自栅栏**（按 Steam `lobby_owner`）处理。
            // 也可以由用户自行 Esc→返回主菜单。
            // R7e（学习期暂停）：登记身份 + 同步暂停额度 + 处理本端请求 + 推进暂停状态机（含广播 `PauseState`）。
            host.set_local_identity(self.steam_my_id);
            host.set_pause_budget_default(self.match_cfg.pause_budget);
            if let Some(want) = self.pause_pending.take() {
                let ok = if want { host.request_pause(self.steam_my_id) } else { host.request_resume() };
                if !ok && want {
                    eprintln!("[steam-host] pause request denied (budget/cooldown)");
                }
            }
            host.tick_pause();
            // 学习期在线集：**变化时立即广播**（“已离开”及时）+ **每 ~2s 兜底重播**（兼作下行心跳）。
            // 判活已改为“3s 内收到过 host 包”的墙钟判据（`STEAM_HOST_SILENT_SECS`），
            // 不再需要原先的“每帧广播”（60 个可靠包/s 纯属浪费）。
            let online_dirty = host.take_online_dirty();
            let online_periodic = now - self.steam_last_online_bcast_at >= STEAM_ONLINE_BCAST_SECS;
            if online_dirty || online_periodic {
                // 与 client 同源：用 `participant_ids`（按真实 index 排序）维护全量参与列表，
                // 避免 host 的 `steam_participants` 与 client 的（配置同步下发）顺序不一致 → 标记错位。
                self.steam_participants = host.participant_ids(self.steam_my_id);
                let ids = host.online_ids(self.steam_my_id);
                host.broadcast_participants(&ids);
                self.steam_online = ids;
                self.steam_last_online_bcast_at = now;
            }
            // M2：周期性广播**全量参与名单**（含离场占位 id）——各端据此维护 `steam_participants`，
            // 不再靠大厅 roster 兜底（后加入者可能不在 roster 里 → 名单偏短 → 迁移漏端 Phase-B STALL）。
            // 名单静态、体积小，2s 一次足够（迁移检测至少 3s）。
            if self.frame % ONLINE_BCAST_EVERY == 0 {
                host.broadcast_participants_all(&self.steam_participants.clone());
            }
            // 静态快照：`seq = next_seq` 不变（世界不推进）；每帧 set 保证新鲜（`phase=Learning`），周期广播。
            let wb = game_core::world_ser::world_to_bytes(&self.world);
            let sb = game_core::world_ser::pack_snapshot(&wb, &self.meta);
            host.set_snapshot(sb.clone(), host.next_seq());
            // 应用了 cfg（有新购买）就**立即**广播一份聚合快照，使各端 `cached` 始终≈最新；
            // 否则按周期广播。迁移几乎零丢失。
            if applied_cfgs || self.frame % SNAPSHOT_BROADCAST_EVERY == 0 {
                host.broadcast_snapshot(sb, host.next_seq(), 0xFF);
            }
            self.steam_host_ls = Some(host);
            return Ok(());
        }
        if let Some(mut cli) = std::mem::take(&mut self.steam_cli_ls) {
            if cli.set_config_round(round) {
                self.steam_last_sent_cfg.clear();
            }
            let mut c_rcv = vec![0u8; 256 * 1024];
            // 迁移中：推进迁移状态机（学习期 host 掉线/退出也做迁移，继续这局）。
            if self.steam_migrating {
                self.jit_stall_reason = "migrating";
                let leftover = self.poll_steam_migration(cli, &mut c_rcv, now)?;
                if let Some(cli) = leftover {
                    self.steam_cli_ls = Some(cli);
                    self.persist_rejoin_session();
                }
                return Ok(());
            }
            // 归队握手：学习期也要能完成（等 host 的静态快照重建 world+meta）。
            if self.steam_rejoin_handshaking {
                self.jit_stall_reason = "rejoin";
                if self.steam_rejoin_started_at <= 0.0 {
                    self.steam_rejoin_started_at = now;
                }
                // Liveness must still advance while waiting for a baseline. A paused
                // or deferring host answers each ReconnectReq with status traffic.
                let host_traffic = cli.pump_learning(&mut c_rcv).unwrap_or(false);
                let got = cli
                    .rejoin_world_step(&mut c_rcv, self.steam_my_id, self.steam_rejoin_ticks, RECONNECT_REQ_EVERY as u32)
                    .ok()
                    .flatten();
                self.steam_rejoin_ticks = self.steam_rejoin_ticks.saturating_add(1);
                let host_left = cli.take_host_left().is_some();
                if host_traffic {
                    self.steam_note_host_alive(now);
                }
                if let Some(rejoin) = got {
                    self.install_rejoined_world(rejoin);
                    self.steam_rejoin_handshaking = false;
                    self.steam_rejoin_ticks = 0;
                    self.steam_rejoin_started_at = 0.0;
                    self.steam_note_host_alive(now);
                    self.steam_rebuild_roster(cli.transport_ref()); // S6：归队后按参与顺序重建名单（恢复角色头像）
                    eprintln!("[steam-rejoin] resumed in learning (phase={:?}, first={})", self.meta.phase, self.pre_game_config);
                    self.steam_cli_ls = Some(cli);
                    self.persist_rejoin_session();
                    return Ok(());
                } else if host_left
                    || self.steam_host_timeout(now, host_traffic, cli.transport_ref().servers_online(), false).is_some()
                {
                    eprintln!(
                        "[steam-rejoin] host lost during learning handshake (left={host_left}) -> migration"
                    );
                    self.steam_migrating = true;
                    self.steam_migrate_ticks = if host_left { MIGRATE_PROBE_TICKS } else { 0 };
                    self.steam_new_host_id = 0;
                    self.steam_cli_stale_ticks = 0;
                    self.steam_last_host_pkt_at = 0.0;
                    self.steam_rejoin_handshaking = false;
                    self.steam_rejoin_ticks = 0;
                    self.steam_rejoin_started_at = 0.0;
                    self.steam_cli_ls = Some(cli);
                    return Ok(());
                } else if self.steam_rejoin_started_at > 0.0
                    && now - self.steam_rejoin_started_at >= STEAM_REJOIN_TIMEOUT_SECS
                {
                    eprintln!(
                        "[steam-rejoin] learning handshake timeout after {:.1}s -> return to menu",
                        now - self.steam_rejoin_started_at
                    );
                    self.steam_rejoin_handshaking = false;
                    self.steam_rejoin_ticks = 0;
                    self.steam_rejoin_started_at = 0.0;
                    self.steam_cli_ls = Some(cli);
                    self.reset_to_main_menu(true);
                    self.menu_hint = i18n::t("无法重新加入上一局，已返回主菜单").to_string();
                    return Ok(());
                }
                self.steam_cli_ls = Some(cli);
                return Ok(());
            }
            // 心跳上行（在场）。
            let enc = game_core::netcode::encode_player_input(&PlayerInput::default());
            let _ = cli.send_room_state(self.steam_local_ready, false, &enc);
            self.steam_send_pending_pause(&mut cli);
            // The outbox accepted the prior send, but may have evicted it before
            // submitting it to Steam. Only the current shop needs refreshing.
            let peer = cli.host_peer();
            let cfg_evicted = cli.transport_mut().take_dropped_learning_cfg(peer, round);
            // 购买是本地行为。配置变化或待发队列淘汰了同轮配置时，上报当前档案。
            let cfg = self.local_player_cfg();
            send_learning_cfg_if_needed(cfg, &mut self.steam_last_sent_cfg, cfg_evicted, |bytes| cli.send_cfg(bytes));
            // 收 host 包（缓存快照/在线集；不推进帧）。
            let got = cli.pump_learning(&mut c_rcv).unwrap_or(false);
            // 学习期也要消费 `host_left`（与 Fighting 同口径）：房主主动离开 → 立即迁移（跳过 3s stale）。
            // 否则缓存会残留到重定向之后，在 Fighting 被当成“当前 host 离开”误触发迁移（M1 真机）。
            if let Some(left_id) = cli.take_host_left() {
                let hp = cli.host_peer();
                eprintln!(
                    "[steam-client] host broadcast Leave in learning (leaver={left_id}, host={hp:?}) -> immediate migration"
                );
                self.steam_migrating = true;
                self.steam_migrate_ticks = MIGRATE_PROBE_TICKS; // 跳过探测阶段，直接选举
                self.steam_new_host_id = 0;
                self.steam_cli_stale_ticks = 0;
                self.steam_last_host_pkt_at = 0.0; // 迁移期间暂停判活（由归队快照重新启用）
                self.steam_cli_ls = Some(cli);
                return Ok(());
            }
            if let Some(ids) = cli.take_online_participants() {
                self.steam_online = ids;
            }
            // M2：采纳 host 下发的**全量参与名单**（权威），不再靠大厅 roster 兜底。
            if let Some(all) = cli.take_all_participants() {
                if self.steam_participants != all {
                    eprintln!("[steam-client] participants(full) <- host: {all:?}");
                    self.steam_participants = all;
                }
            }
            // P3：迁移后两端“学习倒数”可能不同步 → 偏差过大时以 host 快照的 `learn_remaining` 对齐。
            // **门控**：必须（a）不在配置同步中、（b）与快照**同一轮次**——否则会把“上一轮末尾的过期快照”
            // 倒过来对齐（真机表现为倒数 30→1.6→29.8 来回跳）；跨轮次的纠正应由轮次切换/配置同步完成。
            if let Some((host_round, host_rem)) = cli.take_host_learn() {
                let cfg_sync = !matches!(self.net_cfg, NetCfgSync::Idle);
                if !cfg_sync
                    && host_round == self.meta.round
                    && (self.meta.learn_remaining - host_rem).abs() > LEARN_RESYNC_THRESHOLD_SECS
                {
                    eprintln!(
                        "[steam-client] learn_remaining resync {:.1} -> {:.1} (round={host_round})",
                        self.meta.learn_remaining, host_rem
                    );
                    self.meta.learn_remaining = host_rem;
                }
            }
            if let Some(silent_secs) = self.steam_host_timeout(now, got, cli.transport_ref().servers_online(), !cli.pause_view().paused) {
                eprintln!(
                    "[steam-client] host silent in learning for {silent_secs:.1}s ({} ticks) -> migration (host={:?})",
                    self.steam_cli_stale_ticks,
                    cli.host_peer()
                );
                self.steam_migrating = true;
                self.steam_migrate_ticks = 0;
                self.steam_new_host_id = 0;
                self.steam_cli_stale_ticks = 0;
                self.steam_last_host_pkt_at = 0.0; // 迁移期间暂停判活（由归队快照重新启用）
            }
            self.steam_cli_ls = Some(cli);
        }
        Ok(())
    }

    /// 绘制对局内 Esc 菜单（主题风格面板 + 行；危险项二次确认提示）。
    fn draw_escape_menu(&mut self, canvas: &mut Canvas, ctx: &Context) -> GameResult {
        let (sw, sh) = ui::view_size(ctx);
        let cx = sw / 2.0;
        let panel = escape_menu_panel(sw, sh);
        // 半透明遮罩 + 面板底/边框。
        let dim = Mesh::new_rectangle(&ctx.gfx, DrawMode::fill(), graphics::Rect::new(0.0, 0.0, sw, sh), Color::from_rgba(8, 10, 16, 180))?;
        canvas.draw(&dim, graphics::DrawParam::new());
        let bg = Mesh::new_rectangle(&ctx.gfx, DrawMode::fill(), panel, ui::theme::panel_bg())?;
        canvas.draw(&bg, graphics::DrawParam::new());
        let border = Mesh::new_rectangle(&ctx.gfx, DrawMode::stroke(1.0), panel, ui::theme::panel_border())?;
        canvas.draw(&border, graphics::DrawParam::new());
        ui::text_center(canvas, ctx, i18n::t("对局菜单"), 30.0, ui::theme::accent(), cx, panel.y + 18.0)?;
        let rows = escape_menu_rows(sw, sh, self.steam_active());
        let items = escape_menu_items(self.steam_active());
        let mouse = ui::mouse_design(ctx);
        for (i, (r, item)) in rows.iter().zip(items.iter()).enumerate() {
            let selected = i == self.escape_menu_selection;
            let hover = !selected && r.contains(mouse);
            let label = match item {
                EscapeChoice::Continue => i18n::t("继续游戏"),
                EscapeChoice::TogglePause => {
                    // R7b：文案随当前状态切换（暂停中→恢复）。
                    #[cfg(feature = "steam")]
                    {
                        if self.steam_migrating {
                            i18n::t("房主交接中，暂停不可用")
                        } else if self.steam_paused_now() {
                            i18n::t("恢复本局")
                        } else {
                            i18n::t("暂停本局")
                        }
                    }
                    #[cfg(not(feature = "steam"))]
                    {
                        i18n::t("暂停本局")
                    }
                }
                EscapeChoice::LeaveMatch => i18n::t("返回主菜单"),
                EscapeChoice::QuitGame => i18n::t("退出游戏"),
            };
            ui::paint_row(canvas, ctx, *r, selected, hover)?;
            let col = if selected { ui::theme::accent() } else { ui::theme::text() };
            ui::text_left(canvas, ctx, label, 22.0, col, r.x + 18.0, r.y + r.h * 0.5 - 11.0)?;
            if self.escape_menu_confirm == Some(i) {
                ui::text_right(canvas, ctx, i18n::t("再按一次确认"), 18.0, ui::theme::warn(), r.x + r.w - 14.0, r.y + r.h * 0.5 - 9.0)?;
            }
        }
        // 底部提示：房主离开时给出警告（避免不知情地中断他人）。
        let leave_idx = items.iter().position(|c| *c == EscapeChoice::LeaveMatch).unwrap_or(usize::MAX);
        let warn: Option<String> = {
            #[cfg(feature = "steam")]
            {
                if self.steam_host_ls.is_some() {
                    Some(i18n::t("你是房主：离开后其他人会接管本局；你可在主菜单重新加入").to_string())
                } else if self.steam_active() {
                    Some(i18n::t("离开后你可在主菜单重新加入本局").to_string())
                } else if matches!(self.app, AppState::LanHost { .. }) {
                    Some(i18n::t("你是房主：返回主菜单会中断所有人的对局").to_string())
                } else {
                    None
                }
            }
            #[cfg(not(feature = "steam"))]
            {
                if matches!(self.app, AppState::LanHost { .. }) {
                    Some(i18n::t("你是房主：返回主菜单会中断所有人的对局").to_string())
                } else {
                    None
                }
            }
        };
        #[cfg(feature = "steam")]
        let steam_multiplayer_hint = self.steam_active() && !self.steam_migrating && !self.steam_paused_now();
        #[cfg(not(feature = "steam"))]
        let steam_multiplayer_hint = false;
        let hint = if self.escape_menu_confirm == Some(leave_idx) {
            warn.as_deref().unwrap_or(i18n::t("再按一次确认返回主菜单"))
        } else if steam_multiplayer_hint {
            i18n::t("多人对局：打开菜单不会暂停，请选〈暂停本局〉")
        } else {
            i18n::t("↑/↓ 选择   回车 确认   Esc 继续")
        };
        ui::text_center(canvas, ctx, hint, 17.0, ui::theme::text_dim(), cx, panel.y + panel.h - 26.0)?;
        Ok(())
    }

    /// Steam 联机：顶部非模态横幅（不遮挡操作）。
    #[cfg(feature = "steam")]
    fn draw_top_banner(&self, canvas: &mut Canvas, ctx: &Context, text: &str) -> GameResult {
        let (sw, _sh) = ui::view_size(ctx);
        let bg = Mesh::new_rectangle(
            &ctx.gfx,
            DrawMode::fill(),
            graphics::Rect::new(0.0, 0.0, sw, 34.0),
            Color::from_rgba(30, 40, 60, 200),
        )?;
        canvas.draw(&bg, graphics::DrawParam::new());
        ui::text_center(canvas, ctx, text, 18.0, Color::from_rgb(200, 220, 255), sw / 2.0, 8.0)?;
        Ok(())
    }

    /// S1：「静默等待房主」横幅要不要亮（`Some(已静默秒数)` = 亮）。
    /// **只在“本端是 client”时适用**：host 自己从来不收到 host 包（`steam_last_host_pkt_at` 不会被刷新），
    /// 不过滤的话 host 在学习期会一直弹“正在等待房主…”（真机 2026-10-17 反馈）。
    /// **阈值必须 ≥ 该阶段的期望心跳周期**（否则心跳间隔本身就会被误报）：
    /// - 学习期：下行心跳 = 在线集广播，周期 `STEAM_ONLINE_BCAST_SECS`(2s) → 静默超过“周期 + 0.5s”才算异常
    ///   （即 2.5s；再晚 0.5s 就进主机迁移覆盖层，相当于“迁移前最后一秒提示”）；
    /// - 对局期：权威帧每 tick 到 → 沿用旧阈值（`STALE_HINT_TICKS` 帧 ≈0.5s），行为与改动前一致。
    #[cfg(feature = "steam")]
    fn steam_waiting_host_secs(&self, now: f64) -> Option<f64> {
        // 只有 client 才有“等待房主”一说（host 自己就是权威，见函数注释）。
        self.steam_cli_ls.as_ref()?;
        if self.meta.phase == MatchPhase::Learning {
            let ts = self.steam_last_host_pkt_at;
            if ts > 0.0 && (now - ts) >= (STEAM_ONLINE_BCAST_SECS + 0.5) {
                Some(now - ts)
            } else {
                None
            }
        } else if self.steam_cli_stale_ticks >= STALE_HINT_TICKS {
            Some(self.steam_cli_stale_ticks as f64 / 60.0)
        } else {
            None
        }
    }

    /// S1：静默等待房主时的非模态顶部提示（不遮挡操作）。`secs` = 已静默秒数。
    #[cfg(feature = "steam")]
    fn draw_waiting_host_banner(&self, canvas: &mut Canvas, ctx: &Context, secs: f64) -> GameResult {
        let text = i18n::tf("正在等待房主…（{secs}s）", &[("secs", format!("{secs:.0}"))]);
        self.draw_top_banner(canvas, ctx, &text)
    }

    /// S2：主机迁移期间的模态覆盖层（探测 / 选举 / 接管），spinner + 已等待秒数 + Esc 放弃提示。
    #[cfg(feature = "steam")]
    fn draw_migration_overlay(&self, canvas: &mut Canvas, ctx: &Context) -> GameResult {
        let (sw, sh) = ui::view_size(ctx);
        let cx = sw / 2.0;
        let dim = Mesh::new_rectangle(
            &ctx.gfx,
            DrawMode::fill(),
            graphics::Rect::new(0.0, 0.0, sw, sh),
            Color::from_rgba(8, 8, 12, 200),
        )?;
        canvas.draw(&dim, graphics::DrawParam::new());
        let elapsed = self.steam_migrate_ticks as f64 / 60.0;
        #[cfg(feature = "unified-ffa")]
        let elapsed = {
            let now = ctx.time.time_since_start().as_secs_f64();
            if self.steam_rejoin_handshaking && self.unified_away.is_some() {
                now - self.steam_rejoin_started_at
            } else {
                self.unified.as_ref().and_then(|r| r.migration_elapsed(now)).unwrap_or(elapsed)
            }
        };
        let secs_s = format!("{elapsed:.0}");
        let status = if self.steam_rejoin_handshaking {
            if self.steam_new_host_id != 0 {
                i18n::tf("你已被接管，正在重新加入…（{secs}s）", &[("secs", secs_s.clone())])
            } else {
                i18n::tf("正在重新加入上一局…（{secs}s）", &[("secs", secs_s.clone())])
            }
        } else if self.unified_active() {
            i18n::tf("正在恢复对局…（{secs}s）", &[("secs", secs_s.clone())])
        } else if self.steam_new_host_id == 0 {
            i18n::tf("正在尝试重新连回房主…（{secs}s）", &[("secs", secs_s.clone())])
        } else if self.steam_new_host_id == self.steam_my_id {
            i18n::t("正在接管对局…").to_string()
        } else {
            i18n::tf("房主已离开，正在选拔新主机…（{secs}s）", &[("secs", secs_s.clone())])
        };
        let spinner = ["|", "/", "-", "\\"][(self.frame as usize / 8) % 4];
        draw_text(canvas, ctx, &format!("{spinner} {status}"), 34.0, Color::from_rgb(255, 200, 120), Point2 { x: cx, y: sh * 0.42 }, true)?;
        let hint = if self.unified_active() {
            "Esc 返回主菜单，有归队提示时可按 Y 重试"
        } else {
            "Esc 返回主菜单（放弃本局）"
        };
        draw_text(canvas, ctx, hint, 20.0, Color::from_rgb(150, 200, 255), Point2 { x: cx, y: sh * 0.42 + 60.0 }, true)?;
        Ok(())
    }

    /// 客户端掉线/重连提示覆盖层：提醒玩家已掉线，按 R 重连。
    fn draw_reconnect_overlay(&mut self, canvas: &mut Canvas, ctx: &Context) -> GameResult {
        let (sw, sh) = ui::view_size(ctx);
        let dim = Mesh::new_rectangle(
            &ctx.gfx,
            DrawMode::fill(),
            graphics::Rect::new(0.0, 0.0, sw, sh),
            Color::from_rgba(8, 8, 12, 220),
        )?;
        canvas.draw(&dim, graphics::DrawParam::new());
        let cx = sw / 2.0;
        let status = if self.reconnect_attempting {
            "正在重连…"
        } else {
            "连接已断开"
        };
        draw_text(canvas, ctx, status, 42.0, Color::from_rgb(255, 190, 90), Point2 { x: cx, y: sh * 0.38 }, true)?;
        draw_text(canvas, ctx, "按 R 从 host 拉取快照重连", 24.0, Color::from_rgb(200, 205, 220), Point2 { x: cx, y: sh * 0.38 + 70.0 }, true)?;
        Ok(())
    }

    /// 渲染学习阶段 / 整场结束的信息覆盖层（无依赖文本，用简笔几何表示）。
    fn draw_meta_overlay(&mut self, canvas: &mut Canvas, ctx: &Context) -> GameResult {
        let (sw, sh) = ui::view_size(ctx);

        let shop_transition = self.shop_transition_active();
        match if shop_transition { MatchPhase::Learning } else { self.meta.phase } {
            MatchPhase::Fighting => {
                // 延迟指示（Steam 联机才有 ping；没测出来显示“--”）。
                #[cfg(feature = "steam")]
                if self.steam_cli_ls.is_some() || self.steam_host_ls.is_some() {
                    let host_id = self.steam_participants.first().copied().unwrap_or(0);
                    let mine = if self.steam_cli_ls.is_some() {
                        self.steam_ping_of(host_id)
                    } else {
                        // host：显示到各 client 里最差的一个（帧同步等最慢的那端）。
                        let my_id = self.steam_my_id;
                        self.steam_pings
                            .iter()
                            .filter(|(id, _)| *id != my_id)
                            .map(|(_, ms)| *ms)
                            .max()
                    };
                    let txt = match mine {
                        Some(ms) => i18n::tf("延迟 {ms} ms", &[("ms", ms.to_string())]),
                        None => i18n::t("延迟 -- ms").to_string(),
                    };
                    draw_text(canvas, ctx, &txt, 18.0, Color::from_rgb(150, 175, 205), Point2 { x: 76.0, y: sh - 138.0 }, true)?;
                }
                // 自身状态面板（Dota2 风格，左下）：生命 / 状态 / 施法
                self.draw_self_status(canvas, ctx)?;
                if self.app == AppState::Solo {
                    self.draw_training_stats(canvas, ctx)?;
                }
                // 技能冷却 HUD：底部一排 8 个键位槽，显示绑定技能图标/名称 + 冷却遮罩
                let self_idx = self.self_index();
                if let (Some(me), Some(me_player)) = (
                    self.meta.profiles.iter().find(|p| p.player_id == self_idx),
                    self.world.players.get(self_idx as usize),
                ) {
                    let slot_w = 56.0;
                    let slot_h = 56.0;
                    let gap = 12.0;
                    let n = game_core::skill::CastKey::ALL.len() as f32;
                    let total_w = n * slot_w + (n - 1.0) * gap;
                    let x0 = (sw - total_w) / 2.0;
                    let y0 = sh - slot_h - 24.0;
                    for (i, key) in game_core::skill::CastKey::ALL.iter().enumerate() {
                        let bx = x0 + i as f32 * (slot_w + gap);
                        let rect = graphics::Rect::new(bx, y0, slot_w, slot_h);
                        // 底板
                        let bg = Mesh::new_rectangle(&ctx.gfx, DrawMode::fill(), rect, Color::from_rgba(15, 18, 26, 210))?;
                        canvas.draw(&bg, graphics::DrawParam::new());
                        let border = Mesh::new_rectangle(&ctx.gfx, DrawMode::stroke(2.0), rect, Color::from_rgba(90, 100, 120, 230))?;
                        canvas.draw(&border, graphics::DrawParam::new());
                        // P4-1 就绪脉冲：冷却归零瞬间金色描边闪现（纯客户端）。
                        let pulse = self.present_ready_pulse[i];
                        if pulse > 0.0 {
                            let a = (pulse / SKILL_READY_PULSE_LIFE).clamp(0.0, 1.0);
                            let flash = Mesh::new_rectangle(
                                &ctx.gfx,
                                DrawMode::stroke(3.0),
                                rect,
                                Color::from_rgba(255, 220, 120, (230.0 * a) as u8),
                            )?;
                            canvas.draw(&flash, graphics::DrawParam::new());
                        }

                        let skill = me.bound_skill(*key);
                        // 098c `AC` **逐技能槽沉默**：该树被沉默 → 底板变暗 + 紫色描边（与冷却的蓝色遮罩区分）。
                        let tree_silenced = skill.map(|s| me_player.tree_silenced(s.tree())).unwrap_or(false);
                        if tree_silenced {
                            let dim = Mesh::new_rectangle(&ctx.gfx, DrawMode::fill(), rect, Color::from_rgba(70, 25, 95, 150))?;
                            canvas.draw(&dim, graphics::DrawParam::new());
                            let sb = Mesh::new_rectangle(&ctx.gfx, DrawMode::stroke(3.0), rect, Color::from_rgba(195, 110, 255, 240))?;
                            canvas.draw(&sb, graphics::DrawParam::new());
                        }
                        let slot_center = Point2 { x: bx + slot_w / 2.0, y: y0 + 22.0 };
                        // 链激活时 Y 槽实为 S031「锁链附加」（Release/Induce）——098c 隐藏 S019、显示 S031。
                        let chain_here = if skill == Some(SkillId::S019) {
                            let tether = self.world.projectiles.iter().find_map(|p| match &p.kind {
                                game_core::world::ProjectileKind::Tether { owner, beam, .. } if *owner == me.player_id => Some(*beam),
                                _ => None,
                            });
                            tether.or_else(|| {
                                // 链弹飞行中（尚未吸附）：S031 L1 = Release（可取消）。
                                let inflight = self.world.projectiles.iter().any(|p| {
                                    p.owner == me.player_id
                                        && matches!(&p.kind, game_core::world::ProjectileKind::W098b { on_hit, .. }
                                            if matches!(on_hit, game_core::skill::W098bOnHit::ChainPull | game_core::skill::W098bOnHit::RedChain))
                                });
                                if inflight { Some(false) } else { None }
                            })
                        } else {
                            None
                        };
                        let form_on = skill
                            .map(|s| me.forms.get(s.as_u32() as usize).copied().unwrap_or(false))
                            .unwrap_or(false);
                        // 文字 + 形态角标 + 图标键三者同源（`slot_display`）。
                        let disp = slot_display(skill, form_on, chain_here);
                        // 有图标 → 画图标替换中部名字文字；缺图标 → 回退到文字（保持现状）。
                        let icon = disp.icon.and_then(|k| self.icon_bank.icon(ctx, k));
                        if let Some(img) = &icon {
                            icons::draw_fitted(
                                canvas, img,
                                graphics::Rect::new(bx + 4.0, y0 + 4.0, slot_w - 8.0, slot_h - 8.0),
                                Color::WHITE,
                            );
                        }
                        draw_text(canvas, ctx, &self.key_label(*key), 16.0, Color::from_rgb(200, 200, 215), Point2 { x: bx + 6.0, y: y0 + 4.0 }, true)?;
                        if icon.is_none() {
                            draw_text(canvas, ctx, disp.label, 15.0, Color::WHITE, slot_center, true)?;
                        }
                        // 冷却遮罩 + 倒计时
                        if let Some(s) = skill {
                            let rem = me_player.caster.cooldown_remaining(s);
                            if rem > Fix64::ZERO {
                                let def = game_core::skill::DefTable::def(s);
                                let total = Fix64::from_num(def.growth.cooldown_base.max(0.1));
                                if total > Fix64::ZERO {
                                    let frac = (rem / total).to_num::<f32>().clamp(0.0, 1.0);
                                    let shade_h = slot_h * frac;
                                    let shade = Mesh::new_rectangle(
                                        &ctx.gfx,
                                        DrawMode::fill(),
                                        graphics::Rect::new(bx, y0, slot_w, shade_h),
                                        Color::from_rgba(30, 40, 60, 180),
                                    )?;
                                    canvas.draw(&shade, graphics::DrawParam::new());
                                    draw_text(canvas, ctx, &format!("{:.1}", rem.to_num::<f32>()), 20.0, Color::from_rgb(120, 200, 255), Point2 { x: bx + slot_w / 2.0, y: y0 + slot_h / 2.0 }, true)?;
                                }
                            }
                            // 前摇提示：该技能正在蓄力（Windup）时高亮描边 + 提示字
                            if let game_core::skill::CastPhase::Windup { id, .. } = me_player.caster.phase() {
                                if id == s {
                                    let wring = Mesh::new_rectangle(&ctx.gfx, DrawMode::stroke(3.0), rect, Color::from_rgb(255, 180, 80))?;
                                    canvas.draw(&wring, graphics::DrawParam::new());
                                    draw_text(canvas, ctx, "蓄力中", 15.0, Color::from_rgb(255, 200, 120), Point2 { x: bx + slot_w / 2.0, y: y0 + slot_h - 14.0 }, true)?;
                                }
                            }
                            // 形态角标：多形态技能在槽右下角显示当前形态名（目标 / 区域 / 滚石…），
                            // 跟随切换；`disp.form_suffix` 已含「链激活不显示」的规则，且与图标同源。
                            if !disp.form_suffix.is_empty() {
                                let n = disp.form_suffix.chars().count() as f32;
                                let cx = bx + slot_w - 6.0 - n * 7.0;
                                draw_text(
                                    canvas, ctx,
                                    disp.form_suffix,
                                    14.0,
                                    ui::theme::accent(),
                                    Point2 { x: cx, y: y0 + slot_h - 14.0 },
                                    true,
                                )?;
                            }
                            // 逐槽沉默角标（098c `AC`）：紫色「默」（右上角，避开形态角标）。
                            if tree_silenced {
                                draw_text(canvas, ctx, "默", 15.0, Color::from_rgb(230, 165, 255), Point2 { x: bx + slot_w - 12.0, y: y0 + 9.0 }, true)?;
                            }
                        }
                    }
                    // P4-2 施法条：本机前摇进度（技能栏上方，纯客户端）。
                    if let (Some((cid, total)), game_core::skill::CastPhase::Windup { id, remaining, .. }) =
                        (self.present_cast, me_player.caster.phase())
                    {
                        if cid == id.as_u32() && total > 0.0 {
                            let frac = 1.0 - (remaining.to_num::<f32>() / total).clamp(0.0, 1.0);
                            let by = y0 - 14.0;
                            let track = graphics::Rect::new(x0, by, total_w, 8.0);
                            let cbg = Mesh::new_rectangle(&ctx.gfx, DrawMode::fill(), track, Color::from_rgba(12, 14, 20, 210))?;
                            canvas.draw(&cbg, graphics::DrawParam::new());
                            let fill = graphics::Rect::new(x0, by, total_w * frac, 8.0);
                            let cfg = Mesh::new_rectangle(&ctx.gfx, DrawMode::fill(), fill, Color::from_rgb(255, 180, 80))?;
                            canvas.draw(&cfg, graphics::DrawParam::new());
                            let cbd = Mesh::new_rectangle(&ctx.gfx, DrawMode::stroke(1.5), track, Color::from_rgba(255, 200, 140, 220))?;
                            canvas.draw(&cbd, graphics::DrawParam::new());
                        }
                    }
                }
                // 操作提示：shift 连招队列
                draw_text(
                    canvas, ctx,
                    "Shift+右键 排移动 / Shift+技能(Shift+左键点目标) 排施法 / S 清空指令队列",
                    16.0, Color::from_rgba(170, 180, 200, 220),
                    Point2 { x: sw / 2.0, y: sh - 92.0 }, true)?;
            }
            MatchPhase::Learning => {
                // 半透明遮罩
                let dim = Mesh::new_rectangle(
                    &ctx.gfx,
                    DrawMode::fill(),
                    graphics::Rect::new(0.0, 0.0, sw, sh),
                    Color::from_rgba(8, 10, 16, 210),
                )?;
                canvas.draw(&dim, graphics::DrawParam::new());

                let mouse = ui::mouse_design(ctx);
                self.learn_hitboxes.clear();
                let offers = Offers::for_player(&self.meta, self.self_index());
                let order_state = |rect: graphics::Rect, enabled: bool| {
                    if shop_transition || !enabled {
                        ui::RowState::Disabled
                    } else if rect.contains(mouse) {
                        ui::RowState::Hover
                    } else {
                        ui::RowState::Normal
                    }
                };

                // 标题 + 剩余时间（右上）
                let title = if shop_transition {
                    i18n::t("购物已截止").to_string()
                } else if self.meta.is_first_config() {
                    i18n::t("开局配置").to_string()
                } else {
                    i18n::tf(
                        "第 {round} / {total} 局结束 - 学习阶段",
                        &[("round", self.meta.round.to_string()), ("total", self.meta.config.total_rounds.to_string())],
                    )
                };
                ui::text_center(canvas, ctx, &title, 32.0, ui::theme::accent(), sw / 2.0, sh * 0.055)?;
                // 单机试验场不计时 → 不显示倒计时，改提示手动开始方式。
                #[cfg(feature = "steam")]
                let transition_note = || {
                    if let Some(seconds) = self.unified_transition_seconds() {
                        return i18n::tf("{secs}s 后开战", &[("secs", format!("{:.0}", seconds.ceil()))]);
                    }
                    let now = ctx.time.time_since_start().as_secs_f64();
                    let remaining = STEAM_SHOP_TRANSITION_SECS - (now - self.steam_cfg_wait_since);
                    if self.steam_cfg_wait_since > 0.0 && remaining > 0.0 {
                        i18n::tf("{secs}s 后开战", &[("secs", format!("{:.0}", remaining.ceil()))])
                    } else {
                        i18n::t("等待配置同步…").to_string()
                    }
                };
                #[cfg(not(feature = "steam"))]
                let transition_note = String::new;
                let learn_note = if shop_transition {
                    transition_note()
                } else if self.app == AppState::Solo || self.world.sandbox {
                    i18n::t("自由配置 · 空格 / P 开始").to_string()
                } else {
                    i18n::tf("剩余 {secs}s", &[("secs", format!("{:.0}", self.meta.learn_remaining.max(0.0).ceil()))])
                };
                ui::text_right(canvas, ctx, &learn_note, 20.0, ui::theme::ok(), sw - 16.0, sh * 0.055)?;

                // 我的档案（顶部一行）。兜底：索引对不上时也不空白（优先按 id，其次按位置，最后取首个）。
                let my_idx = self.self_index();
                let Some(me) = self
                    .meta
                    .profiles
                    .iter()
                    .find(|p| p.player_id == my_idx)
                    .or_else(|| self.meta.profiles.get(my_idx as usize))
                    .or_else(|| self.meta.profiles.first())
                else {
                    return Ok(());
                };
                let info = i18n::tf(
                    "金币 {gold}   击杀 {kills}   最佳名次 #{rank}",
                    &[
                        ("gold", me.gold.to_string()),
                        ("kills", me.total_kills.to_string()),
                        ("rank", me.best_placement.to_string()),
                    ],
                );
                ui::text_center(canvas, ctx, &info, 19.0, ui::theme::text(), sw / 2.0, sh * 0.10)?;

                // 页签（顶部居中一行，当前页高亮，可点击）
                // `0.16` 而非 `0.145`：上方信息行在 `sh*0.10`（字号 19），页签顶边 = tab_y-16，
                // 0.145 时两者几乎贴在一起，下移后与上方文字拉开距离且仍远高于面板（`sh*0.20`）。
                let tab_y = sh * 0.16;
                // 技能详情不是页签：由技能键 / 左栏技能槽进入；这里只保留商店/成长。
                let pages = [("[K]商店", 1u8), ("[L]成长", 2u8)];
                let tab_w = 150.0;
                let total_w = tab_w * pages.len() as f32;
                let mut tx = sw / 2.0 - total_w / 2.0 + tab_w / 2.0;
                for (label, pi) in pages {
                    let active = self.learn_page == pi;
                    let r = graphics::Rect::new(tx - tab_w / 2.0, tab_y - 16.0, tab_w, 32.0);
                    let hover = !shop_transition && r.contains(mouse);
                    let fill = Mesh::new_rectangle(
                        &ctx.gfx, DrawMode::fill(), r,
                        if active { ui::theme::row_selected() } else if hover { ui::theme::row_hover() } else { ui::theme::row_bg() },
                    )?;
                    canvas.draw(&fill, graphics::DrawParam::new());
                    let color = if active { ui::theme::accent() } else if hover { ui::theme::text() } else { ui::theme::text_dim() };
                    // 文字**垂直居中**：`text_center` 的 y 是文本**上缘**（不是中心），
                    // 所以取 `r.y + (r.h - 字号)/2`；之前直接传 `tab_y`（= r 的中心）
                    // 会让整行字整体下移半个字高，底部溢出按钮。
                    ui::text_center(canvas, ctx, label, 20.0, color, tx, r.y + (r.h - 20.0) / 2.0)?;
                    if !active {
                        self.learn_hitboxes.push((r, LearnAction::Page(pi)));
                    }
                    tx += tab_w;
                }

                // 面板几何：左「配装总览」常驻 + 右「当前页内容」。
                let pad = ui::theme::PAD;
                let left_w = (sw * 0.26).clamp(240.0, 340.0);
                let left_x = pad;
                let right_x = left_x + left_w + pad * 2.0;
                let right_w = sw - right_x - pad;
                let panel_y = sh * 0.20;
                let panel_h = sh * 0.74;
                let bot_edge = panel_y + panel_h;
                ui::panel(canvas, ctx, graphics::Rect::new(left_x, panel_y, left_w, panel_h), Some("配装总览"))?;
                ui::panel(canvas, ctx, graphics::Rect::new(right_x, panel_y, right_w, panel_h), None)?;

                // ============ 左栏：配装总览 ============
                let mut ly = panel_y + 42.0;
                ui::text_left(canvas, ctx, "技能槽（点击查看）", ui::theme::SMALL, ui::theme::text_dim(), left_x + pad, ly)?;
                ly += 22.0;
                for key in game_core::skill::CastKey::ALL {
                    let bound = me.bound_skill(key);
                    let lv = bound.map(|s| me.skill_level(s)).unwrap_or(0);
                    let txt = match bound {
                        Some(s) => format!("[{}] {} Lv{}", self.key_label(key), i18n::t(game_core::skill::DefTable::neutral_name(s)), lv),
                        None => i18n::tf("[{key}] 未绑定", &[("key", self.key_label(key))]),
                    };
                    let sel = self.learn_tree_key == Some(key);
                    let r = graphics::Rect::new(left_x + 4.0, ly, left_w - 8.0, ui::theme::ROW_H);
                    let hover = !shop_transition && r.contains(mouse);
                    let st = if sel {
                        ui::RowState::Selected
                    } else if hover {
                        ui::RowState::Hover
                    } else {
                        ui::RowState::Normal
                    };
                    ui::row(canvas, ctx, r, &txt, ui::theme::BODY, st)?;
                    self.learn_hitboxes.push((r, LearnAction::Tree(key)));
                    ly += ui::theme::ROW_H + 4.0;
                }
                ly += 8.0;
                ui::text_left(
                    canvas, ctx,
                    &i18n::tf("持有物品 ({n}/{cap})", &[("n", me.items.len().to_string()), ("cap", me.inventory_slots().to_string())]),
                    ui::theme::SMALL, ui::theme::text_dim(), left_x + pad, ly,
                )?;
                ly += 22.0;
                if me.items.is_empty() {
                    ui::text_left(
                        canvas, ctx, "（空）",
                        ui::theme::SMALL, ui::theme::text_dim(), left_x + pad, ly,
                    )?;
                    ly += 20.0;
                } else {
                    for &id in me.items.iter() {
                        let d = id.def();
                        ui::text_left(
                            canvas, ctx, &format!("· {}", i18n::t(d.name)),
                            ui::theme::SMALL, ui::theme::text(), left_x + pad, ly,
                        )?;
                        ly += 18.0;
                        match id.next_tier() {
                            Some(next) => {
                                let nd = next.def();
                                ui::text_left(
                                    canvas, ctx,
                                    &i18n::tf("  ↑ 升 {name} · {cost}G", &[("name", i18n::t(nd.name).to_string()), ("cost", nd.cost.to_string())]),
                                    ui::theme::SMALL, ui::theme::text_dim(), left_x + pad, ly,
                                )?;
                                ly += 18.0;
                            }
                            None => {
                                ui::text_left(
                                    canvas, ctx, "  (满级)",
                                    ui::theme::SMALL, ui::theme::text_dim(), left_x + pad, ly,
                                )?;
                                ly += 18.0;
                            }
                        }
                    }
                }
                ly += 6.0;
                let m = me.mastery;
                ui::text_left(
                    canvas, ctx,
                    &i18n::tf(
                        "精通  命{life} 范{range} 射{time} 包{bag}",
                        &[
                            ("life", m.life.to_string()),
                            ("range", m.range.to_string()),
                            ("time", m.time.to_string()),
                            ("bag", m.backpack.to_string()),
                        ],
                    ),
                    ui::theme::SMALL, ui::theme::text_dim(), left_x + pad, ly,
                )?;
                ly += 26.0;
                ui::text_left(
                    canvas, ctx,
                    "（技能整场锁定，购买后同树其余技能不可再选）",
                    ui::theme::SMALL, ui::theme::text_dim(), left_x + pad, ly,
                )?;

                // ============ 右栏：当前页内容 ============
                let rx = right_x + pad;
                let content_w = right_w - pad * 2.0;
                match self.learn_page {
                    0 => {
                        // 技能详情：点技能查看详情（描述/二形态/数值）→ 再点「购买/升级」按钮
                        match self.learn_tree_key {
                            Some(key) => {
                                ui::text_left(
                                    canvas, ctx,
                                    &i18n::tf("{tree} 树 — 点技能查看详情，再购买 / 升级", &[("tree", i18n::t(key.tree().name_zh()).to_string())]),
                                    ui::theme::BODY, ui::theme::accent(), rx, panel_y + 14.0,
                                )?;
                                let mut ry = panel_y + 46.0;
                                let tree_locked = me.slot_locked(key);
                                for (i, skill) in key.tree().skills_in_tree().iter().enumerate() {
                                    let bound_here = me.bound_skill(key) == Some(*skill);
                                    let selected = self.learn_skill_index == Some(i);
                                    let r = graphics::Rect::new(rx, ry, content_w, ui::theme::ROW_H);
                                    let hover = !shop_transition && r.contains(mouse);
                                    let purchasable = key.tree().is_purchasable();
                                    let cost = me.purchase_cost(*skill);
                                    let affordable = me.gold >= cost;
                                    // 行用中性基础名（去掉 ·形态 后缀；形态见详情面板）
                                    let form_name = i18n::t(game_core::skill::DefTable::neutral_name(*skill));
                                    // 行状态仅表达"当前选中/悬停/普通"，不可用程度由文案说明——因为任何技能都可点开详情
                                    let st = if selected {
                                        ui::RowState::Selected
                                    } else if hover {
                                        ui::RowState::Hover
                                    } else {
                                        ui::RowState::Normal
                                    };
                                    let label = if !purchasable {
                                        format!("{} {}  （原生技能）", i + 1, form_name)
                                    } else if bound_here {
                                        i18n::tf("{i} {name}  ✓已购", &[("i", (i + 1).to_string()), ("name", form_name.to_string())])
                                    } else if tree_locked {
                                        i18n::tf("{i} {name}  （同树已锁定）", &[("i", (i + 1).to_string()), ("name", form_name.to_string())])
                                    } else if affordable {
                                        format!("{} {}  ({}G)", i + 1, form_name, cost)
                                    } else {
                                        i18n::tf("{i} {name}  ({cost}G 金币不足)", &[("i", (i + 1).to_string()), ("name", form_name.to_string()), ("cost", cost.to_string())])
                                    };
                                    let on = me.forms.get(skill.as_u32() as usize).copied().unwrap_or(false);
                                    let icon = icon_pack::slot_state(Some(*skill), on, None)
                                        .and_then(|k| self.icon_bank.icon(ctx, k));
                                    ui::row_with_icon(canvas, ctx, r, icon.as_ref(), &label, ui::theme::BODY, st)?;
                                    // 任何技能（含已锁定/金币不足）都可点击查看详情，只是买不了
                                    self.learn_hitboxes.push((r, LearnAction::Skill(i)));
                                    ry += ui::theme::ROW_H + 4.0;
                                }
                                ry += 8.0;
                                // ---- 详情面板：名称 / 描述 / 数值 / 二形态 / 购买-升级按钮 ----
                                if let Some(i) = self.learn_skill_index {
                                    if let Some(&skill) = key.tree().skills_in_tree().get(i) {
                                        let owned = me.bound_skill(key) == Some(skill);
                                        let lv = if owned { me.skill_level(skill) } else { 1 };
                                        let cost = me.purchase_cost(skill);
                                        // 当前等级上限 = 基础上限 + 乔丹之石突破（2 × 次数）；
                                        // 直接写进标题，玩家能一眼看到上限随突破增长（base → +2 → +4 …）。
                                        let cap = game_core::skill::DefTable::max_level(skill) + me.cap_bonus_for_skill(skill);
                                        // 标题用中性基础名（去掉 ·形态 后缀）；当前形态见下方「二形态」区
                                        let on = me.forms.get(skill.as_u32() as usize).copied().unwrap_or(false);
                                        let name = game_core::skill::DefTable::neutral_name(skill);
                                        // 标题：名称 + 已购等级/上限 / 价格
                                        let head = if !key.tree().is_purchasable() {
                                            format!("{}  Lv{} （原生技能）", i18n::t(name), lv)
                                        } else if owned {
                                            let jb = me.jordan_breaks_for_skill(skill);
                                            if jb > 0 {
                                                i18n::tf("{name}  Lv{lv} / {cap}  （已购买，乔丹 +{jb}）", &[("name", i18n::t(name).to_string()), ("lv", lv.to_string()), ("cap", cap.to_string()), ("jb", (2 * jb).to_string())])
                                            } else {
                                                i18n::tf("{name}  Lv{lv} / {cap}  （已购买）", &[("name", i18n::t(name).to_string()), ("lv", lv.to_string()), ("cap", cap.to_string())])
                                            }
                                        } else {
                                            format!("{}  {cost}G", i18n::t(name))
                                        };
                                        ui::text_left(canvas, ctx, &head, ui::theme::BODY, ui::theme::accent(), rx, ry)?;
                                        ry += 22.0;
                                        // 技能描述（长文案自动换行，返回下一行 y）
                                        ry = ui::text_wrapped(
                                            canvas, ctx, i18n::t(game_core::skill::DefTable::desc(skill)),
                                            ui::theme::SMALL, ui::theme::text_dim(), rx, ry, content_w,
                                        )?;
                                        ry += 2.0;
                                        // 关键数值（未购按 1 级预览）
                                        let st = game_core::skill::DefTable::def(skill).stats_at(lv);
                                        ui::text_left(
                                            canvas, ctx,
                                            &i18n::tf(
                                                "Lv{lv} / 上限{cap}  伤害 {dmg}  冷却 {cd}s  射程 {rng}",
                                                &[
                                                    ("lv", lv.to_string()),
                                                    ("cap", cap.to_string()),
                                                    ("dmg", format!("{:.1}", st.damage.to_num::<f32>())),
                                                    ("cd", format!("{:.1}", st.cooldown.to_num::<f32>())),
                                                    ("rng", format!("{:.0}", st.range.to_num::<f32>())),
                                                ],
                                            ),
                                            ui::theme::SMALL, ui::theme::text_dim(), rx, ry,
                                        )?;
                                        ry += 22.0;
                                        // 二形态：同时列出两种形态名 + 当前出战形态 + 一键切换（按钮直接写出目标形态名，不再用「开/关」）
                                        if game_core::skill::DefTable::has_alt(skill) {
                                            let a = game_core::skill::DefTable::def_for(skill, false).name;
                                            let b = game_core::skill::DefTable::def_for(skill, true).name;
                                            ui::text_left(
                                                canvas, ctx,
                                                &i18n::tf("二形态  形态A：{a}   ⇄   形态B：{b}", &[("a", i18n::t(a).to_string()), ("b", i18n::t(b).to_string())]),
                                                ui::theme::SMALL, ui::theme::text_dim(), rx, ry,
                                            )?;
                                            ry += 22.0;
                                            ui::text_left(
                                                canvas, ctx,
                                                &i18n::tf("当前出战：{name}", &[("name", i18n::t(if on { b } else { a }).to_string())]),
                                                ui::theme::SMALL, ui::theme::accent(), rx, ry,
                                            )?;
                                            ry += 22.0;
                                            let fr = graphics::Rect::new(rx, ry, content_w, ui::theme::ROW_H);
                                            let fst = order_state(fr, true);
                                            ui::row(
                                                canvas, ctx, fr,
                                                &i18n::tf("切换为 {name}  (B)", &[("name", i18n::t(if on { a } else { b }).to_string())]),
                                                ui::theme::BODY, fst,
                                            )?;
                                            if let Some(order) = offers.and_then(|o| o.form(skill)) {
                                                self.learn_hitboxes.push((fr, LearnAction::Order(order)));
                                            }
                                            ry += ui::theme::ROW_H + 6.0;
                                        } else {
                                            ui::text_left(canvas, ctx, "二形态：无", ui::theme::SMALL, ui::theme::text_dim(), rx, ry)?;
                                            ry += 22.0;
                                        }
                                        // 购买 / 升级按钮：未拥有=购买 1 级，已拥有=升级；已满级=乔丹之石突破。
                                        // 098c `Hf`：一颗戒指（5G）只换一次 +2、用掉即消耗，**想再 +2 必须再花 5 金**（无次数上限）。
                                        let can_break = owned && lv >= cap;
                                        let (label, enabled) = if !key.tree().is_purchasable() {
                                            ("（原生技能，不可购买）".to_string(), false)
                                        } else if owned {
                                            if lv >= cap {
                                                if can_break {
                                                    // 098c `Hf`：一颗戒指（5G）只换一次 +2，用掉即消耗，但**可反复购买**。
                                                    // 乔丹之石不占物品栏。
                                                    let n = me.jordan_breaks_for_skill(skill);
                                                    let extra = if n > 0 { i18n::tf("，已突破 ×{n}", &[("n", n.to_string())]) } else { String::new() };
                                                    (
                                                        i18n::tf(
                                                            "突破上限 +2（乔丹之石 · {price}G{extra}）  {hint}",
                                                            &[
                                                                ("price", game_core::meta::JORDAN_PRICE.to_string()),
                                                                ("extra", extra),
                                                                ("hint", self.confirm_hint().to_string()),
                                                            ],
                                                        ),
                                                        true,
                                                    )
                                                } else {
                                                    (i18n::tf("已满级 Lv{lv}", &[("lv", lv.to_string())]), false)
                                                }
                                            } else {
                                                {
                                                    // 升级价与购买价是**两套**（且升级价会随已购法术数涨价），
                                                    // 此前这里误显示了 `cost`（= learn_cost）—— 修正为实际扣款价。
                                                    let ucost = me.upgrade_cost_escalated(skill);
                                                    (i18n::tf("升级到 Lv{lv} ({cost}G)  [= / 回车]", &[("lv", (lv + 1).to_string()), ("cost", ucost.to_string())]), true)
                                                }
                                            }
                                        } else if tree_locked {
                                            ("同树已锁定，不可购买".to_string(), false)
                                        } else if me.gold >= cost {
                                            (i18n::tf("购买 ({cost}G)  [= / 回车]", &[("cost", cost.to_string())]), true)
                                        } else {
                                            (i18n::tf("购买 ({cost}G) — 金币不足", &[("cost", cost.to_string())]), false)
                                        };
                                        let br = graphics::Rect::new(rx, ry, content_w, ui::theme::ROW_H);
                                        let bst = order_state(br, enabled);
                                        ui::row(canvas, ctx, br, &label, ui::theme::BODY, bst)?;
                                        if enabled {
                                            if let Some(order) = offers.and_then(|o| o.skill(skill)) {
                                                self.learn_hitboxes.push((br, LearnAction::Order(order)));
                                            }
                                        }
                                    }
                                } else {
                                    ui::text_left(
                                        canvas, ctx, "← 点击上方技能查看详情 / 购买 / 切形态",
                                        ui::theme::SMALL, ui::theme::text_dim(), rx, ry,
                                    )?;
                                }
                            }
                            None => {
                                ui::text_left(
                                    canvas, ctx,
                                    "← 在左侧「配装总览」里点一个技能槽来配置",
                                    ui::theme::BODY, ui::theme::text_dim(), rx, panel_y + 14.0,
                                )?;
                            }
                        }
                    }
                    1 => {
                        // 商店页：左小栏三大类（只筛选「可购买」区）+ 右明细（**两区并列**：可购买 / 持有可卖）。
                        // 不再有「买/卖模式」：每行自带 `[买]`/`[卖]` 前缀，数字选中、= / 回车 执行该行动作。
                        // 商店页：与技能页同构 —— 顶部选分类 → 中部物品列表（数字选中）→
                        // 详情区显示描述 + 「购买」「卖出」两个按钮（各带快捷键，不可用时置灰并写明原因）。
                        let cat_w = (content_w / 3.0) - 6.0;
                        let mut cy = panel_y + 14.0;
                        for (ci, name) in game_core::item::SHOP_CATEGORIES.iter().enumerate() {
                            let sel = ci as u8 == self.shop_category;
                            let r = graphics::Rect::new(rx + ci as f32 * (cat_w + 9.0), cy, cat_w, ui::theme::ROW_H);
                            let hover = !shop_transition && r.contains(mouse);
                            let st = if sel {
                                ui::RowState::Selected
                            } else if hover {
                                ui::RowState::Hover
                            } else {
                                ui::RowState::Normal
                            };
                            ui::row(canvas, ctx, r, &format!("[{}] {}", game_core::item::SHOP_CATEGORY_KEYS[ci], i18n::t(name)), ui::theme::BODY, st)?;
                            self.learn_hitboxes.push((r, LearnAction::Category(ci as u8)));
                        }
                        cy += ui::theme::ROW_H + 10.0;
                        ui::text_left(
                            canvas, ctx,
                            &i18n::tf("物品栏 {n}/{cap}    金币 {gold}G", &[("n", me.items.len().to_string()), ("cap", me.inventory_slots().to_string()), ("gold", me.gold.to_string())]),
                            ui::theme::SMALL, ui::theme::accent(), rx, cy,
                        )?;
                        cy += 24.0;

                        let rows = Self::shop_rows(me, self.shop_category);
                        let rows_len = rows.len();
                        let visible = 8usize;
                        let (start, end) = ui::scroll_window(rows_len, visible, self.shop_scroll);
                        let keys = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"];
                        // 选中行克隆一份供详情区使用（避免与行列表的借用冲突）。
                        let selected_row: Option<ShopRow> = self
                            .learn_shop_sel
                            .and_then(|sel| rows.iter().find(|r| r.contains(sel)).cloned());
                        let mut iy = cy;
                        for (ni, row) in rows.iter().enumerate().take(end).skip(start) {
                            let key = keys.get(ni - start).copied().unwrap_or("");
                            let r = graphics::Rect::new(rx, iy, content_w, ui::theme::ROW_H);
                            let hover = !shop_transition && r.contains(mouse);
                            // 高亮与详情区用**同一判定**（`shop_row_selected`）：升级后选中值变成
                            // “已持有”那件，只比买入目标会让同一行不再高亮（视觉上像丢了选中）。
                            let selected = Self::shop_row_selected(row, self.learn_shop_sel);
                            let st = if selected {
                                ui::RowState::Selected
                            } else if hover {
                                ui::RowState::Hover
                            } else {
                                ui::RowState::Normal
                            };
                            let icon = row
                                .buy
                                .or(row.sell)
                                .and_then(|id| self.icon_bank.icon(ctx, icon_pack::IconKey::item(id.as_u32())));
                            ui::row_with_icon(canvas, ctx, r, icon.as_ref(), &format!("[{key}] {}", row.label), ui::theme::BODY, st)?;
                            if let Some(id) = row.select_id() {
                                self.learn_hitboxes.push((r, LearnAction::ShopSelect(id)));
                            }
                            iy += ui::theme::ROW_H + 4.0;
                        }
                        iy += 6.0;

                        // ---- 详情区：名称 / 描述 / 购买按钮 / 卖出按钮 ----
                        match &selected_row {
                            Some(row) => {
                                let did = row.buy.or(row.sell);
                                let name = did.map(|id| id.def().name).unwrap_or("");
                                let name_x = if let Some(img) = did.and_then(|id| self.icon_bank.icon(ctx, icon_pack::IconKey::item(id.as_u32()))) {
                                    icons::draw_fitted(canvas, &img, graphics::Rect::new(rx, iy, 20.0, 20.0), Color::WHITE);
                                    rx + 26.0
                                } else {
                                    rx
                                };
                                ui::text_left(canvas, ctx, name, ui::theme::BODY, ui::theme::accent(), name_x, iy)?;
                                iy += 24.0;
                                if !row.desc.is_empty() {
                                    iy = ui::text_wrapped(canvas, ctx, i18n::t(row.desc), ui::theme::SMALL, ui::theme::text_dim(), rx, iy, content_w)?;
                                }
                                iy += 4.0;
                                // 购买按钮：不可买时置灰并写明原因。
                                let buy_block = Self::shop_buy_block(me, row);
                                let (buy_label, buy_ok) = match (row.buy, buy_block) {
                                    (Some(t), None) => (i18n::tf("{hint} 购买 {name}（{cost}G）", &[("hint", self.confirm_hint().to_string()), ("name", i18n::t(t.def().name).to_string()), ("cost", t.def().cost.to_string())]), true),
                                    (Some(t), Some(reason)) => (i18n::tf("{hint} 购买 {name}（{cost}G）— {reason}", &[("hint", self.confirm_hint().to_string()), ("name", i18n::t(t.def().name).to_string()), ("cost", t.def().cost.to_string()), ("reason", i18n::t(reason).to_string())]), false),
                                    (None, _) => (i18n::tf("{hint} 购买 — 已满级", &[("hint", self.confirm_hint().to_string())]), false),
                                };
                                let br = graphics::Rect::new(rx, iy, content_w, ui::theme::ROW_H);
                                let bst = order_state(br, buy_ok);
                                ui::row(canvas, ctx, br, &buy_label, ui::theme::BODY, bst)?;
                                if buy_ok {
                                    if let Some(t) = row.buy {
                                        if let Some(o) = offers {
                                            let order = o.order(ShopCommand::BuyItem(t));
                                            self.learn_hitboxes.push((br, LearnAction::Order(order)));
                                        }
                                    }
                                }
                                iy += ui::theme::ROW_H + 4.0;
                                // 卖出按钮：未持有时置灰。
                                let (sell_label, sell_ok) = match row.sell {
                                    Some(sid) => (i18n::tf("{hint} 卖出 {name}（+{gold}G）", &[("hint", self.sell_hint().to_string()), ("name", i18n::t(sid.def().name).to_string()), ("gold", sid.def().sell.to_string())]), true),
                                    None => (i18n::tf("{hint} 卖出 — 未持有该物品", &[("hint", self.sell_hint().to_string())]), false),
                                };
                                let sr = graphics::Rect::new(rx, iy, content_w, ui::theme::ROW_H);
                                let sst = order_state(sr, sell_ok);
                                ui::row(canvas, ctx, sr, &sell_label, ui::theme::BODY, sst)?;
                                if sell_ok {
                                    if let Some(sid) = row.sell {
                                        if let Some(o) = offers {
                                            let order = o.order(ShopCommand::SellItem(sid));
                                            self.learn_hitboxes.push((sr, LearnAction::Order(order)));
                                        }
                                    }
                                }
                            }
                            None => {
                                ui::text_left(
                                    canvas, ctx, "← 点上方物品查看详情 / 购买 / 卖出",
                                    ui::theme::SMALL, ui::theme::text_dim(), rx, iy,
                                )?;
                            }
                        }
                        let range = if rows_len == 0 { i18n::t("（无）").to_string() } else { format!("（{}-{}）", start + 1, end) };
                        ui::text_left(
                            canvas, ctx,
                            &i18n::tf("共 {n} 条 · 滚轮/↑↓ 滚动 {range} · 数字选中", &[("n", rows_len.to_string()), ("range", range)]),
                            ui::theme::SMALL, ui::theme::text_dim(), rx, bot_edge - 22.0,
                        )?;
                    }
                    _ => {
                        // 成长页：精通列表（数字选中）→ 详情区显示描述 + 「购买」按钮
                        // （带快捷键，金币不足/满级时置灰并写明原因）。
                        let mut ay = panel_y + 14.0;
                        ui::text_left(canvas, ctx, &i18n::tf("金币 {n}G", &[("n", me.gold.to_string())]), ui::theme::SMALL, ui::theme::accent(), rx, ay)?;
                        ay += 24.0;
                        for (kind, (name, _)) in MASTERY_INFO.iter().enumerate() {
                            let lv = Self::mastery_level(me, kind);
                            let r = graphics::Rect::new(rx, ay, content_w, ui::theme::ROW_H);
                            let hover = !shop_transition && r.contains(mouse);
                            let st = if self.learn_growth_sel == Some(kind) {
                                ui::RowState::Selected
                            } else if hover {
                                ui::RowState::Hover
                            } else {
                                ui::RowState::Normal
                            };
                            let label = format!("[{}] {}  Lv{}/{}", kind + 1, i18n::t(name), lv, game_core::meta::Mastery::CAPS[kind]);
                            ui::row(canvas, ctx, r, &label, ui::theme::BODY, st)?;
                            self.learn_hitboxes.push((r, LearnAction::Mastery(kind)));
                            ay += ui::theme::ROW_H + 4.0;
                        }
                        ay += 8.0;
                        // ---- 详情区：名称 / 描述 / 购买按钮 ----
                        match self.learn_growth_sel {
                            Some(kind) => {
                                let (name, desc) = MASTERY_INFO[kind];
                                let lv = Self::mastery_level(me, kind);
                                let cost = me.mastery_cost(kind);
                                let cap = game_core::meta::Mastery::CAPS[kind];
                                ui::text_left(canvas, ctx, &format!("{}  Lv{lv} / {cap}", i18n::t(name)), ui::theme::BODY, ui::theme::accent(), rx, ay)?;
                                ay += 24.0;
                                ay = ui::text_wrapped(canvas, ctx, i18n::t(desc), ui::theme::SMALL, ui::theme::text_dim(), rx, ay, content_w)?;
                                ay += 4.0;
                                let block = Self::mastery_block(me, kind);
                                let (label, enabled) = match block {
                                    None => (i18n::tf("{hint} 购买（{cost}G）", &[("hint", self.confirm_hint().to_string()), ("cost", cost.to_string())]), true),
                                    Some(reason) => (i18n::tf("{hint} 购买（{cost}G）— {reason}", &[("hint", self.confirm_hint().to_string()), ("cost", cost.to_string()), ("reason", i18n::t(reason).to_string())]), false),
                                };
                                let br = graphics::Rect::new(rx, ay, content_w, ui::theme::ROW_H);
                                let bst = order_state(br, enabled);
                                ui::row(canvas, ctx, br, &label, ui::theme::BODY, bst)?;
                                if enabled {
                                    if let Some(order) = offers.and_then(|o| o.research(kind)) {
                                        self.learn_hitboxes.push((br, LearnAction::Order(order)));
                                    }
                                }
                            }
                            None => {
                                ui::text_left(
                                    canvas, ctx, "← 点上方精通查看详情 / 购买",
                                    ui::theme::SMALL, ui::theme::text_dim(), rx, ay,
                                )?;
                            }
                        }
                        ui::text_left(
                            canvas, ctx,
                            "（技能上限突破在「技能」页详情里用乔丹之石，不在此页）",
                            ui::theme::SMALL, ui::theme::text_dim(), rx, bot_edge - 22.0,
                        )?;
                    }
                }

                // 留下配装与金币供检查，截止后不再显示快捷键提示或保留可点击区域。
                if shop_transition {
                    self.learn_hitboxes.clear();
                    return Ok(());
                }

                // 底部快捷键提示（面板之外，避免与商店滚动指示重叠）：**按当前页给出**，
                // 否则在商店/成长页会显示技能页的键，造成误导。键位跟随自定义绑定。
                let (hi, si) = (self.confirm_hint(), self.sell_hint());
                let form = self.local_settings.bind_key(local_settings::BindAction::FormSwitch).label();
                let cats = self
                    .local_settings
                    .key_shop_cat
                    .iter()
                    .map(|k| k.label())
                    .collect::<Vec<_>>()
                    .join("/");
                let hint = match self.learn_page {
                    0 => format!("技能键 / 左侧技能槽 选树 · 数字选技能看详情 · {hi} 购买/升级/乔丹突破 · {form} 切形态 · K/L 商店/成长"),
                    1 => format!("{cats} 选分类 · 数字选中 · {hi} 购买/升级 · {si} 卖出 · 滚轮/↑↓ 滚动 · K/L 商店/成长"),
                    _ => format!("数字选精通 · {hi} 购买 · K/L 商店/成长（技能上限突破在技能详情）"),
                };
                ui::text_center(
                    canvas, ctx, &hint,
                    ui::theme::SMALL, ui::theme::text_dim(), sw / 2.0, sh - 14.0,
                )?;
            }
            MatchPhase::Finished => {
                // 终局结算
                let dim = Mesh::new_rectangle(
                    &ctx.gfx,
                    DrawMode::fill(),
                    graphics::Rect::new(0.0, 0.0, sw, sh),
                    Color::from_rgba(8, 10, 16, 230),
                )?;
                canvas.draw(&dim, graphics::DrawParam::new());
                let cx = sw / 2.0;
                let mut y = sh * 0.2;
                let title = if self.meta.top_score_tied() { "对局结束 · 平局" } else { "对局结束" };
                draw_text(canvas, ctx, title, 40.0, Color::from_rgb(255,190,90), Point2 { x: cx, y }, true)?;
                y += 70.0;
                // 按最佳名次排序展示所有玩家
                let mut sorted: Vec<_> = self.meta.profiles.iter().collect();
                sorted.sort_by_key(|p| p.best_placement);
                for p in sorted.iter() {
                    let line = i18n::tf(
                        "{name}  金币{gold}  击杀{kills}  伤害{dmg}  最佳名次#{rank}",
                        &[
                            ("name", self.player_label(p.player_id)),
                            ("gold", p.gold.to_string()),
                            ("kills", p.total_kills.to_string()),
                            ("dmg", format!("{:.0}", p.total_damage)),
                            ("rank", p.best_placement.to_string()),
                        ],
                    );
                    draw_text(canvas, ctx, &line, 24.0, Color::WHITE, Point2 { x: cx, y }, true)?;
                    y += 40.0;
                }
                y += 10.0;
                // 同分同名次，所有并列第一使用相同高亮。
                draw_text(canvas, ctx, "最终得分排名", 22.0, Color::from_rgb(255, 210, 120), Point2 { x: cx, y }, true)?;
                y += 36.0;
                for (rank, pid, score) in self.meta.final_standings() {
                    let color = if rank == 1 { Color::from_rgb(255, 220, 90) } else { Color::from_rgb(200, 210, 225) };
                    let line = i18n::tf("#{rank}  {name}  {score} 分", &[("rank", rank.to_string()), ("name", self.player_label(pid)), ("score", score.to_string())]);
                    draw_text(canvas, ctx, &line, 22.0, color, Point2 { x: cx, y }, true)?;
                    y += 34.0;
                }
                y += 10.0;
                y += 30.0;
                // Steam：统计（后台配置后才有值）+ 榜单前几名 + 成就提示。
                #[cfg(feature = "steam")]
                if let Some(s) = self.steam_stats_snapshot {
                    let f = |v: Option<i32>| v.map(|n| n.to_string()).unwrap_or_else(|| "--".to_string());
                    let line = i18n::tf(
                        "Steam 统计：场次 {matches}    胜场 {wins}    击杀 {kills}",
                        &[("matches", f(s.matches)), ("wins", f(s.wins)), ("kills", f(s.kills))],
                    );
                    draw_text(canvas, ctx, &line, 20.0, Color::from_rgb(170, 190, 215), Point2 { x: cx, y }, true)?;
                    y += 34.0;
                    // 榜单前 5（异步下载；没下载到就显示一行提示）。
                    let rows = self.steam_lb_rows.lock().unwrap().clone();
                    if rows.is_empty() {
                        draw_text(canvas, ctx, "排行榜：暂无数据（需在 Steamworks 后台建榜）", 18.0, Color::from_rgb(140, 150, 168), Point2 { x: cx, y }, true)?;
                        y += 30.0;
                    } else {
                        draw_text(canvas, ctx, "排行榜 TOP5", 20.0, Color::from_rgb(255, 210, 120), Point2 { x: cx, y }, true)?;
                        y += 30.0;
                        for r in rows.iter().take(5) {
                            let name = self
                                .steam_transport()
                                .map(|t| t.friends().get_friend(net_steam::steamworks::SteamId::from_raw(r.steam_id)).name())
                                .unwrap_or_default();
                            let who = if name.is_empty() { format!("{}", r.steam_id) } else { name };
                            draw_text(canvas, ctx, &i18n::tf("#{rank}  {name}  {score} 分", &[("rank", r.rank.to_string()), ("name", who), ("score", r.score.to_string())]), 18.0, Color::from_rgb(205, 212, 225), Point2 { x: cx, y }, true)?;
                            y += 26.0;
                        }
                    }
                }
                draw_text(canvas, ctx, "按 Q 返回主菜单", 22.0, Color::from_rgb(150, 200, 255), Point2 { x: cx, y: y + 30.0 }, true)?;
            }
        }
        Ok(())
    }
}

impl Game {
    /// 表现层：推进并采样客户端表现（飘字 / 横幅）。每帧绘制时调一次。
    ///
    /// 事件来源是**客户端上帧状态差分**（hp 下降=伤害、上升=治疗、alive→dead=阵亡），
    /// 不往 `World` 加任何字段、不进快照（PRESENTATION_PLAN §5 纪律）。
    fn update_presentation(&mut self, dt: f32) {
        self.float_texts.retain_mut(|f| {
            f.life -= dt;
            f.life > 0.0
        });
        self.banners.retain_mut(|b| {
            b.life -= dt;
            b.life > 0.0
        });
        self.kill_feed.retain_mut(|e| {
            e.life -= dt;
            e.life > 0.0
        });
        self.fx.update(dt);
        self.present_hit_cooldown = (self.present_hit_cooldown - dt).max(0.0);
        self.present_oob_warn_cooldown = (self.present_oob_warn_cooldown - dt).max(0.0);
        for p in &mut self.present_ready_pulse {
            *p = (*p - dt).max(0.0);
        }
        self.present_clock += dt;
        // 098c 播报事件（由确定性模拟产生，纯表现消费）：每帧取走，避免重复播放。
        let combat_events: Vec<game_core::world::CombatEvent> = self.world.combat_events.drain(..).collect();

        let n = self.world.players.len();
        // 世界重建（人数变化）→ 重新采样，不产生事件。
        if self.present_prev_hp.len() != n {
            self.reseed_presentation();
        }
        // 新一局（reset_round）：清表现并重新采样，避免把“复活回血/重生”误报成治疗/击杀。
        if self.world.round_number != self.present_round {
            self.reseed_round_presentation();
            return;
        }
        if !self.combat_ui_active() {
            // 非对局阶段只同步采样（进对局第一帧不误报）。
            for i in 0..n {
                self.present_prev_hp[i] = self.world.players[i].hp.to_num::<f32>();
                self.present_dmg_accum[i] = 0.0;
                self.present_prev_alive[i] = self.world.players[i].alive;
                self.present_prev_oob[i] = self.world.players[i].pos.length() > self.world.arena_radius;
            }
            return;
        }
        // 098c `Vo`（GameFound）：首局开局时播一次「开局」。
        // P5: shrink warning cues at 5/3/1s (at most one cue per frame).
        let shrink_remaining = self.world.shrink_remaining_secs();
        if shrink_remaining > SHRINK_WARN_SECS[0] {
            self.present_shrink_warn_mask = 0;
        } else if shrink_remaining > 0.0 {
            let newly = shrink_warn_bits(shrink_remaining, self.present_shrink_warn_mask);
            if newly != 0 {
                self.audio.play(audio::AudioCue::FlowShrinkWarn);
                self.present_shrink_warn_mask |= newly;
            }
        }
        if self.world.round_number == 1 && !self.present_match_started {
            self.present_match_started = true;
            self.audio.play(audio::AudioCue::AnnGameStart);
        }
        // 战斗事件播报（098c：Hattrick/Vampire/Silencer/Pancake 音效 + 头顶漂字）。
        for ev in combat_events {
            use game_core::world::CombatEvent;
            match ev {
                CombatEvent::Trace { .. } => {}
                CombatEvent::MultiHit { pos, vampire, .. } => {
                    if vampire {
                        self.audio.play(audio::AudioCue::AnnVampire);
                        self.push_float(pos, "Vampire".to_string(), Color::from_rgb(120, 255, 255));
                    } else {
                        self.audio.play(audio::AudioCue::AnnHattrick);
                        self.push_float(pos, "Hattrick".to_string(), Color::from_rgb(120, 255, 255));
                    }
                }
                CombatEvent::Pancake { pos, .. } => {
                    self.audio.play(audio::AudioCue::AnnPancake);
                    self.push_float(pos, "Pancake".to_string(), Color::from_rgb(255, 255, 120));
                }
                CombatEvent::Silencer { pos, .. } => {
                    self.audio.play(audio::AudioCue::AnnSilencer);
                    self.push_float(pos, "Silencer".to_string(), Color::from_rgb(255, 120, 120));
                }
                CombatEvent::Burnout { pos, .. } => {
                    self.audio.play(audio::AudioCue::AnnBurnout);
                    self.push_float(pos, "Burn out".to_string(), Color::from_rgb(255, 255, 80));
                }
                CombatEvent::Denied { pos, .. } => {
                    self.audio.play(audio::AudioCue::AnnDenied);
                    self.push_float(pos, "Denied".to_string(), Color::from_rgb(255, 80, 80));
                }
                CombatEvent::PillarBreak { pos } => {
                    // P3-3 柱子碎裂：碎片向四周飞散 + 尘环（纯客户端）。
                    let px = pos.x.to_num::<f32>();
                    let py = pos.y.to_num::<f32>();
                    for k in 0..6 {
                        let ang = k as f32 * std::f32::consts::FRAC_PI_3 + 0.4;
                        let d = 7.0 + k as f32 * 2.0;
                        self.fx.spawn(fx::Fx {
                            kind: fx::FxKind::Debris,
                            pos: [px + ang.cos() * d, py + ang.sin() * d],
                            color: [0.72, 0.72, 0.78, 0.9],
                            life: PILLAR_DEBRIS_LIFE,
                            max_life: PILLAR_DEBRIS_LIFE,
                            radius: 4.0,
                        });
                    }
                    self.fx.spawn(fx::Fx {
                        kind: fx::FxKind::Ring,
                        pos: [px, py],
                        color: [0.8, 0.78, 0.75, 0.7],
                        life: PILLAR_DEBRIS_LIFE,
                        max_life: PILLAR_DEBRIS_LIFE,
                        radius: 12.0,
                    });
                }
                CombatEvent::Explode { pos, radius } => {
                    // P3-3 爆炸：精确作用半径（淡填充 + 亮环）。
                    self.fx.spawn(fx::Fx {
                        kind: fx::FxKind::Blast,
                        pos: [pos.x.to_num::<f32>(), pos.y.to_num::<f32>()],
                        color: [1.0, 0.6, 0.3, 0.9],
                        life: EXPLODE_RING_LIFE,
                        max_life: EXPLODE_RING_LIFE,
                        radius: radius.to_num::<f32>(),
                    });
                }
                CombatEvent::Splash { pos, radius } => {
                    // 接触 AoE（冲锋/燃烧撞人）：精确半径橙红环。
                    self.fx.spawn(fx::Fx {
                        kind: fx::FxKind::Blast,
                        pos: [pos.x.to_num::<f32>(), pos.y.to_num::<f32>()],
                        color: [1.0, 0.5, 0.25, 0.85],
                        life: SPLASH_RING_LIFE,
                        max_life: SPLASH_RING_LIFE,
                        radius: radius.to_num::<f32>(),
                    });
                }
                CombatEvent::HealPulse { pos, radius } => {
                    // 虔诚队友回血范围：双绿环（无填充，区别于伤害圈）。
                    self.fx.spawn(fx::Fx {
                        kind: fx::FxKind::HealRing,
                        pos: [pos.x.to_num::<f32>(), pos.y.to_num::<f32>()],
                        color: [0.35, 0.95, 0.5, 0.9],
                        life: HEAL_PULSE_LIFE,
                        max_life: HEAL_PULSE_LIFE,
                        radius: radius.to_num::<f32>(),
                    });
                }
            }
        }
        let me = self.self_index();
        // P4-1 技能就绪脉冲：本机各技能槽冷却从 >0 跳到 0（且绑定未变）时，槽位高亮一闪。
        {
            let mut slot_ready = [false; 8];
            let mut slot_bound: [Option<u32>; 8] = [None; 8];
            if let (Some(profile), Some(me_player)) = (
                self.meta.profiles.iter().find(|p| p.player_id == me),
                self.world.players.get(me as usize),
            ) {
                for (slot, key) in game_core::skill::CastKey::ALL.iter().enumerate() {
                    if let Some(s) = profile.bound_skill(*key) {
                        slot_bound[slot] = Some(s.as_u32());
                        slot_ready[slot] = me_player.caster.cooldown_remaining(s) <= Fix64::ZERO;
                    }
                }
            }
            for slot in 0..8 {
                if ready_pulse_edge(
                    self.present_slot_bound[slot],
                    self.present_slot_ready[slot],
                    slot_bound[slot],
                    slot_ready[slot],
                ) {
                    self.present_ready_pulse[slot] = SKILL_READY_PULSE_LIFE;
                }
                self.present_slot_bound[slot] = slot_bound[slot];
                self.present_slot_ready[slot] = slot_ready[slot];
            }
        }
        // P4-2 施法条：记录本机当前前摇技能与总时长（首个观察帧的 remaining 作总数）。
        match self.world.players.get(me as usize).map(|p| p.caster.phase()) {
            Some(game_core::skill::CastPhase::Windup { id, remaining, .. }) => {
                let idv = id.as_u32();
                match self.present_cast {
                    Some((cid, _)) if cid == idv => {}
                    _ => self.present_cast = Some((idv, remaining.to_num::<f32>().max(0.001))),
                }
            }
            _ => self.present_cast = None,
        }
        for i in 0..n {
            let hp = self.world.players[i].hp.to_num::<f32>();
            let alive = self.world.players[i].alive;
            let was_alive = self.present_prev_alive[i];
            let prev_hp = self.present_prev_hp[i];
            if was_alive && !alive {
                if let Some(s) = self.present_dmg_accum.get_mut(i) {
                    *s = 0.0;
                }
                // 阵亡 → 击杀横幅（含首杀 / 连杀）；本人连杀清零。
                // 098c：单位死亡由 War3 引擎发声；此处用自制音等效。
                self.audio.play(audio::AudioCue::CombatDeath);
                // P3-2 死亡视觉：残影 + 扩散圆环（世界坐标特效，纯客户端）。
                {
                    let dp = self.world.players[i].pos;
                    let dr = self.world.players[i].radius.to_num::<f32>();
                    let dpx = dp.x.to_num::<f32>();
                    let dpy = dp.y.to_num::<f32>();
                    self.fx.spawn(fx::Fx {
                        kind: fx::FxKind::Afterimage,
                        pos: [dpx, dpy],
                        color: [0.85, 0.85, 0.9, 0.45],
                        life: DEATH_AFTERIMAGE_LIFE,
                        max_life: DEATH_AFTERIMAGE_LIFE,
                        radius: dr,
                    });
                    self.fx.spawn(fx::Fx {
                        kind: fx::FxKind::Ring,
                        pos: [dpx, dpy],
                        color: [1.0, 0.55, 0.4, 0.85],
                        life: DEATH_RING_LIFE,
                        max_life: DEATH_RING_LIFE,
                        radius: dr,
                    });
                }
                let victim = self.world.players[i].id;
                if let Some(slot) = self.present_streak.get_mut(i) {
                    *slot = 0;
                }
                let killer = self.world.players[i].last_hit_by.filter(|k| *k != victim);
                self.push_kill_feed(killer, victim);
                if let Some(k) = killer {
                    self.audio.play(audio::AudioCue::CombatKill);
                    let free_for_all = self.world.mode == 1 && self.meta.config.team_count == 1;
                    let count = if free_for_all && self.world.eliminated_before(k, victim) {
                        0
                    } else if let Some(slot) = self.present_streak.get_mut(k as usize) {
                        *slot += 1;
                        *slot
                    } else {
                        1
                    };
                    let who = self.player_label(k);
                    let vl = self.player_label(victim);
                    if !self.present_first_blood {
                        self.present_first_blood = true;
                        self.audio.play(audio::AudioCue::AnnFirstBlood);
                        self.push_banner("First Blood!".to_string(), Color::from_rgb(255, 210, 90));
                    }
                    let text = match game_core::meta::MatchState::streak_label(count) {
                        Some(label) => i18n::tf(
                            "{who} 击杀了 {victim}  ·  {label} ×{count}",
                            &[
                                ("who", who.clone()),
                                ("victim", vl.clone()),
                                ("label", i18n::t(label).to_string()),
                                ("count", count.to_string()),
                            ],
                        ),
                        None => i18n::tf("{who} 击杀了 {victim}", &[("who", who), ("victim", vl)]),
                    };
                    if let Some(cue) = spree_cue(count) {
                        self.audio.play(cue);
                    }
                    self.push_banner(text, Color::from_rgb(255, 150, 90));
                    // 098c 多重击杀：同一击杀者 9s（`Wn`）内的连续击杀数（2/3/4/5/6 → Double..Monster）。
                    let ki = k as usize;
                    if ki < self.present_last_kill_at.len() {
                        let within = self.present_clock - self.present_last_kill_at[ki] <= MULTIKILL_WINDOW_SECS;
                        self.present_multikill[ki] = if within { self.present_multikill[ki] + 1 } else { 1 };
                        self.present_last_kill_at[ki] = self.present_clock;
                        if let Some((cue, label)) = multikill_cue(self.present_multikill[ki]) {
                            self.audio.play(cue);
                            self.push_banner(label.to_string(), Color::from_rgb(255, 120, 80));
                        }
                    }
                    // 098c Ludicrous Kill（`Io`）：击杀**本轮 0 伤害**的对手（`Rn[NI]==0`）。
                    // 098c Ludicrous Kill：击杀**本回合造成 0 伤害**的对手（`Rn[NI]==0`）。
                    // 用实时伤害矩阵；`meta.damage_this_round` 仅在回合结束填充并立即清零，不可用于实时判定。
                    let victim_zero_dmg = is_ludicrous_kill(&self.world, victim);
                    if victim_zero_dmg {
                        self.audio.play(audio::AudioCue::AnnLudicrousKill);
                        self.push_banner("Ludicrous Kill!".to_string(), Color::from_rgb(220, 130, 255));
                    }
                } else {
                    let vl = self.player_label(victim);
                    self.push_banner(i18n::tf("{name} 阵亡", &[("name", vl)]), Color::from_rgb(180, 180, 190));
                }
            } else if was_alive && alive {
                // 持续伤害（DoT）每帧只掉 <1 血，若直接按帧差判断会一直不出字；
                // 这里：伤害先累积到阈值再飘；治疗只在单帧明显变化时飘（避免基础回血刷屏）。
                let delta = hp - prev_hp;
                let txt_opt: Option<String> = if delta < 0.0 {
                    self.present_dmg_accum
                        .get_mut(i)
                        .and_then(|slot| accumulate_damage_float(slot, delta, PRESENTATION_MIN_DELTA))
                } else {
                    if let Some(slot) = self.present_dmg_accum.get_mut(i) {
                        *slot = 0.0; // 回血会抵消掉未满阈值的累积伤害
                    }
                    health_delta_text(prev_hp, hp) // 离散治疗（如天罚自愈/奉献）
                };
                if let Some(txt) = txt_opt {
                    let color = if txt.starts_with('-') {
                        if i as u32 == me {
                            Color::from_rgb(255, 120, 110)
                        } else {
                            Color::from_rgb(255, 235, 180)
                        }
                    } else {
                        Color::from_rgb(120, 225, 150)
                    };
                    let pos = self.world.players[i].pos;
                    let damaged = txt.starts_with('-');
                    if damaged
                        && i as u32 != me
                        && self.world.players[i].last_hit_by == Some(me)
                    {
                        self.present_max_hit = self.present_max_hit.max(-delta);
                    }
                    self.push_float(pos, txt, color);
                    if damaged {
                        // P3-1 命中视觉：受击者闪光 + 命中点火花（世界坐标特效，纯客户端）。
                        let r = self.world.players[i].radius.to_num::<f32>();
                        let px = pos.x.to_num::<f32>();
                        let py = pos.y.to_num::<f32>();
                        self.fx.spawn(fx::Fx {
                            kind: fx::FxKind::HitFlash,
                            pos: [px, py],
                            color: [1.0, 0.85, 0.5, 0.9],
                            life: HIT_FLASH_LIFE,
                            max_life: HIT_FLASH_LIFE,
                            radius: r,
                        });
                        for k in 0..4 {
                            let ang = k as f32 * std::f32::consts::FRAC_PI_2 + i as f32;
                            self.fx.spawn(fx::Fx {
                                kind: fx::FxKind::Spark,
                                pos: [px + ang.cos() * r, py + ang.sin() * r],
                                color: [1.0, 0.8, 0.45, 0.9],
                                life: HIT_SPARK_LIFE,
                                max_life: HIT_SPARK_LIFE,
                                radius: 5.0,
                            });
                        }
                    }
                    // 098c：命中/治疗由 War3 引擎发声；自制音等效，命中做最小间隔防刷屏。
                    if damaged {
                        if self.present_hit_cooldown <= 0.0 {
                            self.audio.play(audio::AudioCue::CombatHit);
                            self.present_hit_cooldown = 0.06;
                        }
                    } else {
                        self.audio.play(audio::AudioCue::CombatHeal);
                    }
                }
            }
            self.present_prev_hp[i] = hp;
            self.present_prev_alive[i] = alive;
            // Last Second Save（098c `wx`）：从出界岩浆区（外环 `qa`）回到场内（`Qa`）
            // 且残血极低（`Fn <= 6*To+0.5`，`Fn`=当前 HP）。仅对该玩家所在队显示/发声。
            let oob = alive
                && self.world.players[i].pos.length() > self.world.arena_radius;
            // P5: periodic own-OOB warning (rate limited).
            if i as u32 == me && oob && self.present_oob_warn_cooldown <= 0.0 {
                self.audio.play(audio::AudioCue::FlowOobWarn);
                self.present_oob_warn_cooldown = 2.0;
            }
            if was_alive
                && alive
                && self.present_prev_oob.get(i).copied().unwrap_or(false)
                && !oob
            {
                let my_team = self.world.players.get(me as usize).map(|p| p.team).unwrap_or(0);
                // 098c `To` 默认 .9 ↔ 我们 `lava_damage_mult` 默认 1.0，故阈值 ≈ 5.4×倍率+0.5。
                let threshold = 5.4 * self.world.lava_damage_mult.to_num::<f32>() + 0.5;
                if self.world.players[i].team == my_team && hp <= threshold {
                    let pos = self.world.players[i].pos;
                    self.audio.play(audio::AudioCue::AnnLastSecondSave);
                    self.push_float(pos, "Last Second Save".to_string(), Color::from_rgb(255, 80, 255));
                }
            }
            if let Some(slot) = self.present_prev_oob.get_mut(i) {
                *slot = oob;
            }
        }
    }

    fn reseed_round_presentation(&mut self) {
        self.present_round = self.world.round_number;
        self.present_prev_hp = self.world.players.iter().map(|p| p.hp.to_num::<f32>()).collect();
        self.present_dmg_accum = vec![0.0; self.world.players.len()];
        self.present_prev_alive = self.world.players.iter().map(|p| p.alive).collect();
        // 新一场（回到第 1 局）：重置终局音效标记，跨局清空多重击杀窗口。
        if self.world.round_number <= 1 {
            self.present_result_played = false;
            self.present_match_started = false;
        }
        self.present_last_kill_at = vec![-1e9; self.world.players.len()];
        self.present_multikill = vec![0; self.world.players.len()];
        self.present_prev_oob = vec![false; self.world.players.len()];
        self.present_max_hit = 0.0;
        self.float_texts.clear();
        self.fx.clear();
        self.present_ready_pulse = [0.0; 8];
        self.present_slot_ready = [true; 8];
        self.present_slot_bound = [None; 8];
        self.present_cast = None;
    }

    /// 采样数组按当前世界重建（人数/轮号），并清空本场首杀标记。
    fn reseed_presentation(&mut self) {
        self.present_prev_hp = self.world.players.iter().map(|p| p.hp.to_num::<f32>()).collect();
        self.present_dmg_accum = vec![0.0; self.world.players.len()];
        self.present_prev_alive = self.world.players.iter().map(|p| p.alive).collect();
        self.present_streak = vec![0; self.world.players.len()];
        self.present_round = self.world.round_number;
        self.present_first_blood = false;
        self.present_result_played = false;
        self.present_match_started = false;
        self.present_hit_cooldown = 0.0;
        self.present_ready_pulse = [0.0; 8];
        self.present_slot_ready = [true; 8];
        self.present_slot_bound = [None; 8];
        self.present_cast = None;
        self.present_clock = 0.0;
        self.present_last_kill_at = vec![-1e9; self.world.players.len()];
        self.present_multikill = vec![0; self.world.players.len()];
        self.present_prev_oob = vec![false; self.world.players.len()];
        self.present_shrink_warn_mask = 0;
        self.present_oob_warn_cooldown = 0.0;
        self.present_max_hit = 0.0;
        self.float_texts.clear();
        self.banners.clear();
        self.kill_feed.clear();
        self.fx.clear();
    }

    /// 压入一条飘字（带上限，超出丢最旧）。
    fn push_float(&mut self, pos: Vec2, text: String, color: Color) {
        if self.float_texts.len() >= PRESENTATION_MAX_FLOATS {
            self.float_texts.remove(0);
        }
        self.float_texts.push(FloatText {
            pos,
            text,
            color,
            life: FLOAT_TEXT_LIFE,
            max_life: FLOAT_TEXT_LIFE,
        });
    }

    /// 压入一条横幅（同文案去重抬到最新；带上限）。
    fn push_kill_feed(&mut self, killer: Option<u32>, victim: u32) {
        let me = self.self_index();
        let victim_label = self.player_label(victim);
        let (text, color) = match killer {
            Some(k) => (
                format!("{}  ⚔  {}", self.player_label(k), victim_label),
                player_color(k, me),
            ),
            None => (
                i18n::tf("{name} 阵亡", &[("name", victim_label)]),
                Color::from_rgb(170, 175, 185),
            ),
        };
        if self.kill_feed.len() >= KILL_FEED_MAX {
            self.kill_feed.remove(0);
        }
        self.kill_feed.push(KillFeedEntry {
            text,
            color,
            life: KILL_FEED_LIFE,
            max_life: KILL_FEED_LIFE,
        });
    }

    fn push_banner(&mut self, text: String, color: Color) {
        self.banners.retain(|b| b.text != text);
        if self.banners.len() >= PRESENTATION_MAX_BANNERS {
            self.banners.remove(0);
        }
        self.banners.push(Banner {
            text,
            color,
            life: BANNER_LIFE,
            max_life: BANNER_LIFE,
        });
    }

    /// 绘制飘字（世界坐标 → 屏幕）与横幅（屏幕中上）。在 `draw_scene` 末尾调用。
    fn draw_presentation(&self, canvas: &mut Canvas, ctx: &Context) -> GameResult {
        for f in &self.float_texts {
            let t = (f.life / f.max_life).clamp(0.0, 1.0); // 1 → 0
            let rise = (1.0 - t) * 42.0;
            let x = f.pos.x.to_num::<f32>() * self.scale + self.offset.x;
            let y = f.pos.y.to_num::<f32>() * self.scale + self.offset.y - rise;
            let mut c = f.color;
            c.a = (t * 1.6).clamp(0.0, 1.0);
            draw_text(canvas, ctx, &f.text, 20.0, c, Point2 { x, y: y - 16.0 }, true)?;
        }
        let (sw, sh) = ui::view_size(ctx);
        let mut y = sh * 0.12;
        for b in &self.banners {
            let t = (b.life / b.max_life).clamp(0.0, 1.0);
            let mut c = b.color;
            c.a = (t * 1.6).clamp(0.0, 1.0);
            draw_text(canvas, ctx, &b.text, 26.0, c, Point2 { x: sw / 2.0, y }, true)?;
            y += 34.0;
        }
        // Kill feed (top-right, newest first).
        let mut ky = if self.app == AppState::Solo { 150.0 } else { 12.0 };
        for e in self.kill_feed.iter().rev() {
            let t = (e.life / e.max_life).clamp(0.0, 1.0);
            let mut c = e.color;
            c.a = (t * 1.3).clamp(0.0, 1.0);
            ui::text_right(canvas, ctx, &e.text, 17.0, c, sw - 12.0, ky)?;
            ky += 22.0;
        }

        // P5: shrink countdown only（收缩期间不再显示文字） + own out-of-bounds vignette.
        if self.combat_ui_active() {
            let rem = self.world.shrink_remaining_secs();
            if rem > 0.0 && rem <= SHRINK_WARN_SECS[0] {
                let text = i18n::tf("缩圈倒计时 {secs}s", &[("secs", format!("{rem:.1}"))]);
                let size = if rem <= 3.0 { 26.0 } else { 22.0 };
                draw_text(
                    canvas,
                    ctx,
                    &text,
                    size,
                    Color::from_rgb(255, 215, 100),
                    Point2 { x: sw / 2.0, y: sh * 0.17 },
                    true,
                )?;
            }
            let me = self.self_index() as usize;
            let oob = self
                .world
                .players
                .get(me)
                .map(|p| p.alive && p.pos.length() > self.world.arena_radius)
                .unwrap_or(false);
            if oob {
                let pulse = 0.35 + 0.25 * (self.present_clock * 5.0).sin().abs();
                let band = 18.0 + 10.0 * pulse;
                let color = Color::from_rgba(255, 40, 40, (90.0 * pulse) as u8);
                for r in [
                    graphics::Rect::new(0.0, 0.0, sw, band),
                    graphics::Rect::new(0.0, sh - band, sw, band),
                    graphics::Rect::new(0.0, 0.0, band, sh),
                    graphics::Rect::new(sw - band, 0.0, band, sh),
                ] {
                    let mesh = Mesh::new_rectangle(&ctx.gfx, DrawMode::fill(), r, color)?;
                    canvas.draw(&mesh, graphics::DrawParam::new());
                }
                draw_text(
                    canvas,
                    ctx,
                    i18n::t("出界！返回场地"),
                    24.0,
                    Color::from_rgb(255, 190, 170),
                    Point2 { x: sw / 2.0, y: sh * 0.9 },
                    true,
                )?;
            }
        }
        Ok(())
    }

    /// HUD 自身状态面板（Dota2 风格，左下）：生命 + 状态图标 + 施法状态。
    /// Solo training stats: damage / DPS / max hit / dummies alive.
    fn draw_training_stats(&self, canvas: &mut Canvas, ctx: &Context) -> GameResult {
        let me = self.self_index();
        if self.world.players.get(me as usize).is_none() {
            return Ok(());
        }
        let dmg = self.world.round_damage_of(me);
        let secs = self.world.time().to_num::<f64>().max(0.1);
        let dps = dmg / secs;
        let bots_alive = self.world.players.iter().skip(1).filter(|p| p.alive).count();
        let (sw, _) = ui::view_size(ctx);
        let x = sw - 212.0;
        let y = 12.0;
        let lines = [
            i18n::t("训练统计").to_string(),
            i18n::tf("总伤害 {n}", &[("n", format!("{dmg:.0}"))]),
            i18n::tf("DPS {n}", &[("n", format!("{dps:.1}"))]),
            i18n::tf("最大单击 {n}", &[("n", format!("{:.0}", self.present_max_hit))]),
            i18n::tf("靶子存活 {n}", &[("n", bots_alive.to_string())]),
        ];
        let bg = Mesh::new_rectangle(
            &ctx.gfx,
            DrawMode::fill(),
            graphics::Rect::new(x - 12.0, y - 6.0, 204.0, 118.0),
            Color::from_rgba(10, 12, 18, 160),
        )?;
        canvas.draw(&bg, graphics::DrawParam::new());
        for (i, line) in lines.iter().enumerate() {
            let color = if i == 0 { ui::theme::accent() } else { ui::theme::text() };
            draw_text(
                canvas,
                ctx,
                line,
                16.0,
                color,
                Point2 { x, y: y + i as f32 * 20.0 },
                false,
            )?;
        }
        Ok(())
    }

    fn draw_self_status(&self, canvas: &mut Canvas, ctx: &Context) -> GameResult {
        use game_core::skill::{CastPhase, DefTable};
        let me = self.self_index();
        let Some(p) = self.world.players.get(me as usize) else { return Ok(()) };
        if !p.alive {
            return Ok(());
        }
        let (_, sh) = ui::view_size(ctx);
        let x = 10.0;
        let w = 250.0;
        let h = 126.0;
        let y = sh - h - 12.0;
        let bg = Mesh::new_rectangle(&ctx.gfx, DrawMode::fill(), graphics::Rect::new(x, y, w, h), Color::from_rgba(10, 12, 18, 200))?;
        canvas.draw(&bg, graphics::DrawParam::new());
        let bd = Mesh::new_rectangle(&ctx.gfx, DrawMode::stroke(1.5), graphics::Rect::new(x, y, w, h), Color::from_rgba(90, 110, 140, 160))?;
        canvas.draw(&bd, graphics::DrawParam::new());

        // 生命条 + 数值
        let ratio = (p.hp / p.max_hp).to_num::<f32>().clamp(0.0, 1.0);
        let bar = graphics::Rect::new(x + 10.0, y + 26.0, w - 20.0, 14.0);
        let bar_bg = Mesh::new_rectangle(&ctx.gfx, DrawMode::fill(), bar, Color::from_rgba(28, 18, 22, 220))?;
        canvas.draw(&bar_bg, graphics::DrawParam::new());
        let bar_fg = Mesh::new_rectangle(&ctx.gfx, DrawMode::fill(), graphics::Rect::new(bar.x, bar.y, bar.w * ratio, bar.h), hp_color(ratio))?;
        canvas.draw(&bar_fg, graphics::DrawParam::new());
        ui::text_left(canvas, ctx, &i18n::tf("生命 {cur} / {max}", &[("cur", format!("{:.0}", p.hp.to_num::<f32>())), ("max", format!("{:.0}", p.max_hp.to_num::<f32>()))]), 15.0, Color::WHITE, x + 12.0, y + 6.0)?;

        // 状态图标行
        ui::text_left(canvas, ctx, "状态", 14.0, Color::from_rgb(150, 165, 190), x + 10.0, y + 47.0)?;
        let icons = active_status_icons(p);
        let mut ix = x + 48.0;
        let iy = y + 44.0;
        for ic in &icons {
            let cell = graphics::Rect::new(ix, iy, 20.0, 20.0);
            let cb = Mesh::new_rectangle(&ctx.gfx, DrawMode::fill(), cell, Color::from_rgba(12, 14, 20, 220))?;
            canvas.draw(&cb, graphics::DrawParam::new());
            let c = Color::from_rgb(ic.color[0], ic.color[1], ic.color[2]);
            let cbd = Mesh::new_rectangle(&ctx.gfx, DrawMode::stroke(1.5), cell, c)?;
            canvas.draw(&cbd, graphics::DrawParam::new());
            draw_text(canvas, ctx, ic.label, 16.0, c, Point2 { x: ix + 10.0, y: iy + 1.0 }, true)?;
            ix += 23.0;
        }
        if icons.is_empty() {
            ui::text_left(canvas, ctx, "—", 14.0, Color::from_rgb(130, 140, 160), x + 48.0, y + 47.0)?;
        }

        // 施法状态（前摇/后摇）
        let cast = match p.caster.phase() {
            CastPhase::Windup { id, remaining, .. } => {
                (i18n::tf("施法中 · {name} {secs}s", &[("name", i18n::t(DefTable::neutral_name(id)).to_string()), ("secs", format!("{:.1}", remaining.to_num::<f32>()))]), Color::from_rgb(255, 200, 110))
            }
            CastPhase::Recovery { id, remaining } => {
                (i18n::tf("收招 · {name} {secs}s", &[("name", i18n::t(DefTable::neutral_name(id)).to_string()), ("secs", format!("{:.1}", remaining.to_num::<f32>()))]), Color::from_rgb(160, 200, 255))
            }
            CastPhase::Idle => (i18n::t("待命").to_string(), Color::from_rgb(140, 150, 170)),
        };
        ui::text_left(canvas, ctx, &cast.0, 15.0, cast.1, x + 10.0, y + 75.0)?;

        // 物品冷却（目前仅熔岩靴有 CD：熔岩上用天罚/虔诚激活熔岩抵抗，进入 25s CD）。
        // 最省事的文本指示：就绪=绿、冷却=橙 + 剩余秒数；未持有则显示占位。
        let lava_boots = p
            .items
            .iter()
            .any(|it| it.def().family == game_core::item::ItemFamily::LavaBoots);
        let (item_txt, item_col) = if lava_boots && p.lava_boot_cd > Fix64::ZERO {
            (
                i18n::tf("熔岩靴 冷却 {secs}s", &[("secs", format!("{:.1}", p.lava_boot_cd.to_num::<f32>()))]),
                Color::from_rgb(255, 170, 90),
            )
        } else if lava_boots {
            (i18n::t("熔岩靴 就绪").to_string(), Color::from_rgb(140, 220, 160))
        } else {
            (i18n::t("物品 —").to_string(), Color::from_rgb(130, 140, 160))
        };
        ui::text_left(canvas, ctx, &item_txt, 15.0, item_col, x + 10.0, y + 98.0)?;
        Ok(())
    }
}

impl event::EventHandler for Game {
    fn update(&mut self, ctx: &mut Context) -> GameResult {
        // Preserve real presses even when a release was delivered before this update.
        let match_menu_keys = std::mem::take(&mut self.match_menu_keys);
        // 帧计数（用于 IME 去重，见 `last_ime_commit_frame`）。每帧递增，含提前返回的分支。
        self.frame = self.frame.wrapping_add(1);
        let dt = ctx.time.delta().as_secs_f64();

        // 文本编辑和改绑期间，按键归当前输入控件。
        if !self.editing_text() && !self.keybinds_capture && self.mute_just(ctx) {
            let muted = self.local_settings.toggle_mute();
            self.audio.apply(&self.local_settings);
            local_settings::save(&self.local_settings_path, &self.local_settings);
            eprintln!("[audio] 静音 -> {muted}（F10）");
            self.push_banner(
                i18n::t(if muted { "音频已静音 [F10]" } else { "音频已开启 [F10]" }).to_string(),
                Color::from_rgb(200, 220, 255),
            );
        }

        // 显示设置（分辨率/全屏）：改设置后带 `ctx` 应用。
        if self.pending_display_apply {
            self.pending_display_apply = false;
            self.apply_display_settings(ctx);
        }
        // 音频包/BGM（纯客户端）：改包后重扫重载；每帧推进 BGM 场景 + 淡入淡出。
        if self.pending_audio_reload {
            self.pending_audio_reload = false;
            self.audio_packs = audio_pack::discover(&audio_pack::default_roots());
            self.audio.reload(&self.local_settings, &self.audio_packs);
            // 图标包同批重扫（I1 暂借音频“改包”信号；I3 加图标设置项后独立触发）。
            self.rescan_icon_packs();
        }
        let is_menu = self.app == AppState::MainMenu;
        let finished = self.meta.phase == game_core::meta::MatchPhase::Finished;
        let scene = self
            .audition_scene
            .unwrap_or_else(|| audio_pack::scene_for(is_menu, self.pre_game_config, finished));
        self.audio.update(dt as f32, scene);
        #[cfg(feature = "steam")]
        let join_request = {
            if is_menu && self.steam_lobby_pending.is_none() && self.steam_transport().is_none() {
                self.steam_ensure_session();
            }
            // 所有界面共用一次回调分发。加入请求只活在本次 update 内，
            // 连接中、取消、房间、对局等分支返回时都不会把点击带到下一帧。
            let join = self.steam_transport().and_then(|t| {
                t.run_callbacks();
                t.take_join_request()
            });
            self.poll_workshop_publish();
            // 键位/显示偏好云同步：会话可用后仅做一次（云端较新则覆盖本地）。
            if !self.cloud_settings_synced && self.steam_transport().is_some() {
                self.sync_settings_from_cloud();
                self.cloud_settings_synced = true;
            }
            join
        };

        // S12：进行中的大厅操作（建厅/加入）是帧驱动异步，由 `update` 每帧 `run_callbacks` 后 `tick_lobby` 推进。
        // 连接期间跳过其余菜单/房间输入（也不应被认为已进房），只泵回调 + 推进，完成后才落地进房。
        #[cfg(feature = "steam")]
        if self.steam_lobby_pending.is_some() {
            // 取消：Q / Esc 放弃正在进行的建房/加入，回到大厅主界面（异步回调仍在跑，
            // 但不再轮询落地，已创建的房会被放弃；代价最小、避免卡在黑屏）。
            let cancel = ctx
                .keyboard
                .is_logical_key_just_pressed(&ggez::input::keyboard::Key::Named(winit::keyboard::NamedKey::Escape))
                || self.char_just(ctx, "q");
            if cancel {
                // 归队特例（真机 2026-10-17）：按 Y 归队会先清掉提示（`steam_rejoin_prompt=None`）并置
                // `steam_rejoin_target`；若此时 Esc/Q 取消，**必须把提示/会话恢复**——否则提示再也回不来
                // （H4 探活只在有提示时跑）→ 玩家表现“无法回连”。
                // 成功可能刚刚派发，也可能在下一次操作之后才到。由会话统一回收。
                if let Some(sess) = self.steam_sess.as_mut() {
                    sess.cancel_lobby();
                    if self.net_diag {
                        eprintln!("[steam-sess] cancelled pending lobby operation");
                    }
                }
                if let Some(rj) = self.steam_rejoin_target.take() {
                    self.refresh_rejoin_prompt();
                    self.menu_hint = i18n::t("已取消连接上一局（可按 Y 重试）").to_string();
                    eprintln!("[steam-rejoin] 用户取消归队尝试（lobby={}）→ 已恢复提示", rj.lobby_id);
                }
                self.steam_lobby_pending = None;
                self.steam_lobby_pending_since = None;
                // 关键：把 app 收回主菜单态。CLI `--steam-host/--steam-join` 直通时 app 是 SteamHost/SteamJoin，
                // 若不清回，下一帧会落入「单机带 AI」分支导致崩溃（bot_targets 越界）且大厅菜单也不显示。
                self.app = AppState::MainMenu;
                self.steam_lobby_menu = true;
                self.steam_lobby_create = false;
                self.steam_lobby_list = false;
                self.accumulator = 0.0;
                return Ok(());
            }
            self.steam_poll_lobby_pending(ctx);
            self.accumulator = 0.0;
            return Ok(());
        }

        #[cfg(feature = "steam")]
        let room_now = ctx.time.time_since_start();
        #[cfg(feature = "steam")]
        if self.steam_in_lobby {
            if let Some(reason) = self.steam_waiting_room_error(room_now) {
                eprintln!("[steam-admission] late roster, leaving lobby={:?} reason={reason}", self.steam_lobby_id);
                self.steam_leave_room();
                self.menu_hint = i18n::t(reason).to_string();
                return Ok(());
            }
        }
        #[cfg(feature = "unified-ffa")]
        if self.steam_rejoin_handshaking && self.unified_away.is_some() {
            self.poll_unified_return(ctx);
            return Ok(());
        }
        #[cfg(feature = "steam")]
        if self.steam_room_clock.waiting() {
            let waited = self.steam_room_clock.waited(room_now);
            if self.steam_lobby_check_owner(waited.as_secs_f64()) {
                self.steam_room_clock = steam::room_time::RoomClock::enter(room_now);
                self.accumulator = 0.0;
                return Ok(());
            }
            if !self.steam_room_clock.remaining(room_now).is_zero() {
                // 仍在等待（覆盖层显示“正在等待 Steam 移交房主…”）。
                self.accumulator = 0.0;
                return Ok(());
            }
            // 超时（Steam 一直未移交）→ 允许用户回主菜单（保留会话）。
            let dismiss = ctx
                .keyboard
                .is_logical_key_just_pressed(&ggez::input::keyboard::Key::Named(winit::keyboard::NamedKey::Escape))
                || self.char_just(ctx, "q")
                || ctx
                    .keyboard
                    .is_logical_key_just_pressed(&ggez::input::keyboard::Key::Named(winit::keyboard::NamedKey::Enter));
            if dismiss {
                self.steam_leave_room();
                self.accumulator = 0.0;
                return Ok(());
            }
            self.accumulator = 0.0;
            return Ok(());
        }

        // Steam 房间/就绪阶段：进房间就绪界面（每帧仍要跑大厅心跳/上行/就绪）。
        #[cfg(feature = "steam")]
        if self.steam_in_lobby {
            return self.steam_lobby_update(ctx, dt);
        }

        // 主菜单：方向键 ↑/↓ 选中 + 回车确认 + 数字快捷；局域网（S3 完成前）保留命令行提示。
        if self.app == AppState::MainMenu {
            #[cfg(feature = "steam")]
            {
                if self.steam_in_lobby || self.steam_cli_ls.is_some() || self.steam_host_ls.is_some() {
                    self.accumulator = 0.0;
                    return Ok(());
                }
                if let Some(req) = join_request {
                    // 查房同步失败也独占本帧，不能让同一次按键再触发建房或归队。
                    self.steam_enter_from_invite(ctx, req);
                    self.accumulator = 0.0;
                    return Ok(());
                }
                // H4：对“提示中的上一局”做大厅探活（节流；不在列表 → 标 ended 并撤下提示）。
                self.steam_rejoin_probe_tick(room_now);
                // 会话就绪后读取 Steam 语言并应用（`Auto` 偏好时生效；手动固定不受影响）。
                self.steam_sync_language();
            }
            use ggez::input::keyboard::Key;
            use winit::keyboard::NamedKey;
            use ggez::input::mouse::MouseButton;
            let just = |k: char| ctx.keyboard.is_logical_key_just_pressed(&Key::Character(k.to_string().into()));
            let just_named = |n: NamedKey| ctx.keyboard.is_logical_key_just_pressed(&Key::Named(n));
            // 本机设置界面（主菜单 4 号入口）独占输入。
            if self.settings_open {
                self.settings_update(ctx);
                self.accumulator = 0.0;
                return Ok(());
            }
            // 训练场设置面板（主菜单 1 号入口）独占输入。
            if self.training_open {
                self.training_update(ctx);
                self.accumulator = 0.0;
                return Ok(());
            }
            // 大厅子界面（主/建房设置/房间列表）内不响应主菜单的方向键/数字。
            #[cfg(feature = "steam")]
            let in_lobby_menu = self.steam_lobby_menu || self.steam_lobby_create || self.steam_lobby_list;
            #[cfg(not(feature = "steam"))]
            let in_lobby_menu = false;
            // 建房设置界面输入（房间名/备注/人数，回车创建 / Q 取消）。
            #[cfg(feature = "steam")]
            if self.steam_lobby_create {
                self.steam_lobby_create_update(ctx);
                self.accumulator = 0.0;
                return Ok(());
            }
            // 房间列表界面输入（浏览公开大厅，方向键+回车加入 / R 刷新 / Q 返回）。
            #[cfg(feature = "steam")]
            if self.steam_lobby_list {
                self.steam_lobby_list_update(ctx);
                self.accumulator = 0.0;
                return Ok(());
            }
            // Steam 大厅主界面（创建 / 加入 / 返回）：独立处理并返回，不落到下面主菜单动作块。
            // 放在主菜单动作处理【之前】，避免“刚进入大厅那一帧”把触发键（回车/鼠标）又当成大厅里的选择再触发一次（会直接进创建房间）。
            #[cfg(feature = "steam")]
            if self.steam_lobby_menu {
                // 上下箭头切换选中。
                if just_named(NamedKey::ArrowUp) {
                    self.steam_lobby_selection = (self.steam_lobby_selection + 2) % 3;
                } else if just_named(NamedKey::ArrowDown) {
                    self.steam_lobby_selection = (self.steam_lobby_selection + 1) % 3;
                }
                // 鼠标点击行（绘制时登记命中盒）：命中即执行，与键盘共用 steam_lobby_act。
                let mut act: Option<usize> = None;
                if ctx.mouse.button_just_pressed(MouseButton::Left) {
                    let p = ui::mouse_design(ctx);
                    for hit in self.lobby_hitboxes.hits_at(p) {
                        match hit {
                            LobbyListAction::MenuCreate => act = Some(0),
                            LobbyListAction::MenuJoin => act = Some(1),
                            LobbyListAction::MenuBack => act = Some(2),
                            _ => {}
                        }
                    }
                }
                if act.is_none() {
                    if just('h') || just('H') || just(' ') {
                        act = Some(0);
                    } else if just('j') || just('J') {
                        act = Some(1);
                    } else if just('q') || just('Q') {
                        act = Some(2);
                    } else if just_named(NamedKey::Enter) || just('\r') {
                        act = Some(self.steam_lobby_selection);
                    }
                }
                if let Some(i) = act {
                    self.steam_lobby_selection = i;
                    self.steam_lobby_act(i);
                }
                self.accumulator = 0.0;
                return Ok(());
            }
            // 归队提示只在主菜单卡片页可见。子界面（含改键和建房输入）
            // 已经消费本帧输入并返回，Y / Delete 不会再误操作上一局。
            #[cfg(feature = "steam")]
            if let Some(rj) = self.steam_rejoin_prompt.clone() {
                if just('y') || just('Y') {
                    #[cfg(feature = "unified-ffa")]
                    if self.unified_away.is_some()
                        && !rj.is_fresh(unix_now(), self.local_settings.rejoin_window.secs())
                    {
                        self.refresh_rejoin_prompt();
                        return Ok(());
                    }
                    // 冷却：避免连按 Y 造成 `JoinLobby` 突发（Steam 对大厅加入有速率限制，
                    // 连发可能适得其反 → 直接被拒）。
                    let now = ctx.time.time_since_start().as_secs_f64();
                    if now < self.steam_rejoin_retry_at {
                        let secs = (self.steam_rejoin_retry_at - now).ceil() as u32;
                        self.menu_hint = i18n::tf("请稍候 {n} 秒再试", &[("n", secs.to_string())]);
                        self.accumulator = 0.0;
                        return Ok(());
                    }
                    let lobby = rj.lobby_id;
                    self.steam_rejoin_prompt = None;
                    self.steam_rejoin_target = Some(rj);
                    self.steam_join_lobby_id = Some(lobby);
                    self.steam_lobby_menu = false;
                    self.steam_lobby_create = false;
                    self.steam_lobby_list = false;
                    self.steam_ensure_session();
                    self.enter_steam_mode(ctx, false, 2, None, None);
                    self.accumulator = 0.0;
                    return Ok(());
                } else if just_named(NamedKey::Delete) {
                    // H1/H2：用户忽略 → 标“已结束”（不删历史，也不再提示）。用 Delete 而非 Esc（防空误触）。
                    rejoin::mark_ended(&rejoin::default_path(), rj.lobby_id);
                    #[cfg(feature = "unified-ffa")]
                    self.forget_unified_return(rj.lobby_id);
                    self.steam_rejoin_prompt = None;
                    self.accumulator = 0.0;
                    return Ok(());
                }
            }
            // 方向键移动选中（在 Steam 大厅子菜单里不干扰，只影响主菜单选中）。
            if !in_lobby_menu {
                if just_named(NamedKey::ArrowUp) {
                    self.menu_selection = (self.menu_selection + MENU_COUNT - 1) % MENU_COUNT;
                    eprintln!("[menu] select={}", self.menu_selection);
                } else if just_named(NamedKey::ArrowDown) {
                    self.menu_selection = (self.menu_selection + 1) % MENU_COUNT;
                    eprintln!("[menu] select={}", self.menu_selection);
                }
            }
            // 执行选中项对应的动作（回车 / 数字直选共用）。
            let mut act: Option<usize> = None;
            // 鼠标点击主菜单卡片（与键盘共用 menu_selection + act）。
            if !in_lobby_menu && ctx.mouse.button_just_pressed(MouseButton::Left) {
                let p = ui::mouse_design(ctx);
                let sw = ui::view_size(ctx).0;
                for i in 0..MENU_COUNT {
                    if main_menu_card_rect(sw, i).contains(p) {
                        self.menu_selection = i;
                        act = Some(i);
                    }
                }
            }
            if in_lobby_menu {
                act = None;
            } else if just_named(NamedKey::Enter) || just('\r') {
                act = Some(self.menu_selection);
            } else if just('1') {
                self.menu_selection = 0;
                act = Some(0);
            } else if just('2') {
                self.menu_selection = 1;
                act = Some(1);
            } else if just('3') {
                self.menu_selection = 2;
                act = Some(2);
            } else if just('4') {
                self.menu_selection = 3;
                act = Some(3);
            }
            if let Some(sel) = act {
                match sel {
                    0 => {
                        // 单机训练场：先开「训练场设置」面板（靶子数量/移动），面板里按回车/点「开始训练」才真正进。
                        // （此前直接入场，没有设置入口；`--solo` 直通仍然直接开始。）
                        eprintln!("[menu] -> 训练场设置");
                        self.menu_hint.clear();
                        self.training_open = true;
                        self.training_row = 0;
                    }
                    1 => {
                        // 局域网对战尚未在 GUI 内接通：提示用户改用命令行启动（避免只 eprintln 看不到）。
                        eprintln!("[menu] 局域网建设中：需命令行 --host <port> / --join <host:port>");
                        self.menu_hint = "局域网对战需命令行启动：--host <port> 创建，或 --join <host:port> 加入（GUI 暂未接入）".to_string();
                    }
                    2 => {
                        // 进入 Steam 大厅选择子菜单（H 创建 / J 加入 / Q 返回）。
                        #[cfg(feature = "steam")]
                        {
                            eprintln!("[menu] -> Steam lobby menu");
                            self.menu_hint.clear();
                            self.steam_lobby_menu = true;
                            self.steam_lobby_create = false;
                            self.steam_lobby_list = false;
                            // 进入大厅前初始化一次 Steam 会话（读本机昵称；建房/加入复用，避免重复 init 单实例）。
                            if self.steam_sess.is_none() {
                                match net_steam::session::SteamSession::init(APP_ID, STEAM_VIRTUAL_PORT) {
                                    Ok(s) => {
                                        self.steam_my_display_name = s.transport.friends()
                                            .get_friend(net_steam::steamworks::SteamId::from_raw(s.transport.steam_id()))
                                            .name();
                                        self.steam_sess = Some(s);
                                        eprintln!("[steam] session ready, display name='{}'", self.steam_my_display_name);
                                    }
                                    Err(e) => {
                                        eprintln!("[steam] session init failed: {e:?}");
                                        self.steam_sess = None;
                                    }
                                }
                            }
                        }
                        #[cfg(not(feature = "steam"))]
                        eprintln!("[menu] Steam 未启用（需 --features client/steam 构建）");
                    }
                    3 => {
                        // 本机设置（音量 / 静音）：纯本地，不进房间同步。
                        eprintln!("[menu] -> Settings");
                        self.menu_hint.clear();
                        self.settings_open = true;
                        self.settings_row = 0;
                        self.settings_scroll = 0;
                        // 打开设置时重扫音频包（新订阅的创意工坊物品/新放的本地包能立即出现在列表里）。
                        self.pending_audio_reload = true;
                        self.refresh_workshop_counts();
                        self.audio.play(audio::AudioCue::UiConfirm);
                    }
                    _ => {}
                }
            }
            self.accumulator = 0.0;
            return Ok(());
        }

        let match_input = self.route_match_input(ctx, &match_menu_keys);
        if match_input == MatchInput::LeftMatch {
            return Ok(());
        }
        // 单机/训练场的 Esc 菜单仍暂停模拟。联机只让界面接管本次输入，网络与时钟继续推进。
        if self.escape_menu && self.app == AppState::Solo {
            self.accumulator = 0.0;
            return Ok(());
        }
        let gameplay_input = match_input == MatchInput::Gameplay;

        // 全局帧计数（用于 Steam 周期性自检的节流：自栅栏 / 孤岛检测等）+ 重连后刷新大厅状态。
        #[cfg(feature = "steam")]
        {
            self.steam_net_ticks = self.steam_net_ticks.wrapping_add(1);
            self.steam_lobby_refresh_tick();
            // #4 诊断：暂停状态变化时打一行日志（便于把暂停与其它行为关联分析）。
            self.steam_pause_log_tick();
            // H1.2：**对局中**每 ~10s 刷新一次归队会话（记录轮次/参与者；崩溃也能保住最近一局）。
            #[cfg(feature = "unified-ffa")]
            if self.unified.is_some() {
                if self.meta.phase != MatchPhase::Finished {
                    self.unified_update(ctx, dt, gameplay_input);
                    return Ok(());
                }
                self.unified_service_results();
            }
            if !self.unified_active() {
                if self.steam_active() && !self.steam_in_lobby && self.steam_net_ticks % 600 == 1 {
                    self.persist_rejoin_session();
                }
                self.steam_takeover_finished_if_owner()?;
                service_finished_steam_recovery(self.meta.phase, self.steam_host_ls.as_mut());
            }
        }

        match self.meta.phase {
            MatchPhase::Finished => {
                self.accumulator = 0.0;
                if !self.present_result_played {
                    self.present_result_played = true;
                    self.audio.play(if self.meta.top_score_tied() {
                        audio::AudioCue::AnnDraw
                    } else {
                        audio::AudioCue::AnnVictory
                    });
                }
                // Steam：整场结束上报一次战绩（统计 + 成就 + 排行榜），内部有“只上报一次”保护。
                #[cfg(feature = "steam")]
                if self.steam_active() && !self.unified_active() {
                    self.steam_record_match_result(ctx.time.time_since_start().as_secs_f64());
                }
                // 允许回主菜单：按 Q。
                use ggez::input::keyboard::Key;
                let q = ctx.keyboard.is_logical_key_just_pressed(&Key::Character("q".into()))
                    || ctx.keyboard.is_logical_key_just_pressed(&Key::Character("Q".into()));
                if q && gameplay_input {
                    eprintln!("[meta] finished -> back to main menu");
                    // 098c `yx`（Rescue）是终局过场的第二音；我们在离开结算画面时播一次。
                    self.audio.play(audio::AudioCue::AnnFinish);
                    // 对局结束：干净离场 → 清会话。
                    self.reset_to_main_menu(false);
                }
                Ok(())
            }
            MatchPhase::Learning => {
                // 恢复期间快照可能替换本地配置。冻结倒计时时也停止接受学习操作，网络仍继续推进。
                let paused = {
                    #[cfg(feature = "steam")]
                    {
                        self.steam_active() && self.steam_learning_paused()
                    }
                    #[cfg(not(feature = "steam"))]
                    {
                        false
                    }
                };
                if gameplay_input && !paused {
                    self.poll_shop_ui(ctx);
                }
                // Steam 联机：学习期轻量网络节拍（心跳 + 静态快照 + 掉线判定 + 归队握手）。
                #[cfg(feature = "steam")]
                if self.steam_active() {
                    self.steam_learning_net_tick(ctx.time.time_since_start().as_secs_f64())?;
                    // 归队/迁移可能在本帧把阶段切到 Fighting（快照显示对局已开）→
                    // 按旧阶段继续走“学习倒计时”会立即滑进 `ClientWait` 卡死（画面冻结）。
                    if self.meta.phase != MatchPhase::Learning {
                        self.accumulator = 0.0;
                        return Ok(());
                    }
                }

                // 局域网 host：首局配置阶段仍收 client 加入（避免先到的 client 握手超时）。
                if self.meta.is_first_config() && self.net_host_ls.is_none() {
                    self.poll_host_join_phase();
                }

                // 单机试验场（含主菜单入口）：配置阶段**不计时**——想试多久就试多久，
                // 空格 / P 手动开始。回车留给学习页和对局菜单的确认。
                // 此前首局只靠 `pre_game_timer` 兜底自动开、局间还会走 30s 倒计时 → 试验场会自己跑起来。
                let solo_config = !self.steam_active()
                    && self.net_link.is_none()
                    && self.net_host.is_none()
                    && self.net_host_ls.is_none()
                    && (self.app == AppState::Solo || self.world.sandbox);
                if solo_config {
                    use ggez::input::keyboard::Key;
                    let done = space_just(ctx)
                        || ctx.keyboard.is_logical_key_just_pressed(&Key::Character("p".into()))
                        || ctx.keyboard.is_logical_key_just_pressed(&Key::Character("P".into()));
                    if done && gameplay_input {
                        eprintln!("[solo] config done -> manual start");
                        if self.meta.is_first_config() {
                            self.meta.finish_first_round_config();
                        } else {
                            self.meta.start_next_round();
                        }
                        self.teardown_round_end();
                        self.pre_game_config = false;
                    }
                    self.accumulator = 0.0;
                    return Ok(());
                }

                // 局域网 host：client 尚未全部加入（握手未完、net_host_ls 未建）时先暂停倒计时。
                // 否则倒计时归零会因 host_side/client_side 都为 false 而走「单机开局」分支
                // （下面的 teardown_round_end），导致 client 后续加入时两端不同步。
                if matches!(self.app, AppState::LanHost { .. })
                    && self.net_host.is_some()
                    && self.net_host_ls.is_none()
                {
                    self.accumulator = 0.0;
                    return Ok(());
                }

                // S4：Steam 联机——迁移/归队/本端离线期间**冻结学习倒计时**（自动暂停），
                // 避免在等 Steam 移交 owner 时数到 0 滑进 `ClientWait` 卡死。恢复后自动继续。
                #[cfg(feature = "steam")]
                if self.steam_active() && self.steam_learning_paused() {
                    self.accumulator = 0.0;
                    return Ok(());
                }

                // 其余（联机首局/局间、单机局间）：倒计时；归零后单机直接下一局、联机进配置同步。
                let now = self.meta.tick_learning(dt.min(0.25));
                if self.meta.phase == MatchPhase::Fighting {
                    let client_side = self.net_link.is_some()
                        || {
                            #[cfg(feature = "steam")]
                            {
                                self.steam_cli_ls.is_some()
                            }
                            #[cfg(not(feature = "steam"))]
                            {
                                false
                            }
                        };
                    let host_side = self.net_host_ls.is_some()
                        || {
                            #[cfg(feature = "steam")]
                            {
                                self.steam_host_ls.is_some()
                            }
                            #[cfg(not(feature = "steam"))]
                            {
                                false
                            }
                        };
                    if client_side || host_side {
                        // 进入配置同步前，清掉上一局残留的移动目标/施法请求：否则配置同步期间会随
                        // 输入上行传给 host（host 产帧后用它设 move_target）→ 下一局角色走向上一局目标。
                        self.player_target = None;
                        self.pending_cast = None;
                        let sync = if client_side {
                            NetCfgSync::ClientWait
                        } else {
                            NetCfgSync::HostGather
                        };
                        eprintln!("[meta] round {} learning done -> {} (config sync)", self.meta.round, if client_side { "ClientWait" } else { "HostGather" });
                        self.net_cfg = sync;
                        #[cfg(feature = "steam")]
                        if self.steam_active() {
                            self.steam_cfg_wait_since = ctx.time.time_since_start().as_secs_f64();
                            self.steam_cfg_pause_time = ShopPauseTime::default();
                            logging::log(&format!("[cfg-sync] shop cutoff round={}", self.meta.round));
                        }
                        // host 进入配置同步：重置“已清空在途旧包”标记，首帧会 drain + reset（避免收到旧包当本轮配置）。
                        if sync == NetCfgSync::HostGather {
                            self.host_cfg_drained = false;
                            self.host_cfg_settle = 0;
                        }
                    } else {
                        eprintln!("[meta] round {} learning done -> next round (single)", self.meta.round);
                        self.teardown_round_end();
                    }
                }
                let _ = now;
                Ok(())
            }
            MatchPhase::Fighting => {
                if gameplay_input && (!self.steam_active() || self.net_cfg == NetCfgSync::Idle) {
                    self.poll_input(ctx);
                }
                self.accumulator = accumulate_tick(self.accumulator, dt);
                let ticking = Fix64::from_num(TICK);
                #[cfg(feature = "steam")]
                {
                    // Rich Presence：对局中 → “对局中（第 N 局）”（带 connect，好友可加入同一房间）。
                    self.steam_refresh_presence(ctx.time.time_since_start().as_secs_f64());
                    // 对局中也刷新 ping（HUD 显示到对端的延迟，卡顿来源一眼可辨）。
                    self.steam_refresh_network_info(ctx);
                    if let Some(mut host) = std::mem::take(&mut self.steam_host_ls) {
                        steam::refresh_takeover_authority(&mut host, self.steam_lobby_id);
                        // 注：**不再因“所有客户端都掉线”而自动退出**——host 继续单人对桩子打下去（用户定调）。
                        // 真正的“被取代/P2P 隔离”由下方**自栅栏**（按 Steam `lobby_owner`）处理。
                        // R4②：host 自栅栏——定期查 Steam 仲裁的 lobby owner；若已不是自己 → 判定被取代，退位。
                        // 走 Steam 后端（lobby_owner），即使与新旧 host 的 P2P 被隔离也能生效，封堵“僵尸 host”。
                        if self.steam_net_ticks % 30 == 1 {
                            if let Some(lid) = self.steam_lobby_id {
                                let owner = net_steam::session::lobby_owner(host.transport_ref(), lid);
                                if self.net_diag {
                                    eprintln!(
                                        "[netdiag] SELF-FENCE check(fighting): owner={owner} me={} participants={:?}",
                                        self.steam_my_id, self.steam_participants
                                    );
                                }
                                if steam::should_self_fence(owner, self.steam_my_id, &self.steam_participants) {
                                    eprintln!(
                                        "[steam-host] SELF-FENCE: lobby owner is {owner}, not me ({}); stepping down",
                                        self.steam_my_id
                                    );
                                    // R6b：优先转 client 归队到新的 lobby owner；失败才回主菜单。
                                    if self.steam_begin_rejoin_as_client(host, owner) {
                                        self.accumulator = 0.0;
                                        return Ok(());
                                    }
                                    // 转 client 归队失败：回菜单但保留会话（可再试）。
                                    self.reset_to_main_menu(true);
                                    self.accumulator = 0.0;
                                    return Ok(());
                                }
                            }
                        }
                        // R7：登记本端身份 + 同步房间设置的暂停额度 + 处理暂停/恢复请求 + 推进暂停状态机（每 update 一次）。
                        host.set_local_identity(self.steam_my_id);
                        host.set_pause_budget_default(self.match_cfg.pause_budget);
                        if let Some(want) = self.pause_pending.take() {
                            let ok = if want { host.request_pause(self.steam_my_id) } else { host.request_resume() };
                            if !ok && want {
                                let now = ctx.time.time_since_start().as_secs_f64();
                                self.pause_toast = (i18n::t("暂停次数已用尽或冷却中").to_string(), now + 2.5);
                            }
                        }
                        host.tick_pause();
                        // Steam host：开局配置·配置同步阶段——收齐各端 PlayerCfg(含自身) → 广播 PlayerCfgAll → 统一开战。
                        // （与局域网 HostGather 同构；用可靠的 RoomState/每帧上行通道 + cfg 包，host 收齐即广播。）
                        if self.net_cfg == NetCfgSync::HostGather {
                            self.jit_stall_reason = "cfg-sync";
                            // From the shop cutoff through verification, rejoiners must wait
                            // for the committed combat baseline instead of the stale shop snapshot.
                            host.begin_shop_transition();
                            let now = ctx.time.time_since_start().as_secs_f64();
                            host.set_config_round(self.meta.round);
                            // 保活：HostGather 阶段也收 client 心跳（RoomState，更新在场/配好）+ 广播就绪快照当心跳，双向保活。
                            let mut k_rcv = vec![0u8; 4096];
                            host.poll(&mut k_rcv);
                            host.broadcast_roster_ready(self.steam_local_ready, 0);
                            let mut g_rcv = vec![0u8; 256 * 1024];
                            host.poll_cfg(&mut g_rcv);
                            let cfg_bytes = self.local_player_cfg();
                            let local_cfg_ready = !cfg_bytes.is_empty();
                            if local_cfg_ready {
                                host.set_local_cfg(cfg_bytes);
                            }
                            // 诊断（节流）：HostGather 里等“谁”。本地配置是否就绪 + 已收到几个客户端配置 + 在场/配好 + 传输收发统计。
                            self.steam_lobby_wait_ticks = self.steam_lobby_wait_ticks.wrapping_add(1);
                            if self.steam_lobby_wait_ticks % 60 == 1 {
                                let st = host.transport_ref().send_stats();
                                let tc = host.transport_ref().recv_tag_counts();
                                eprintln!(
                                    "[steam-host] HostGather waiting: local_cfg={local_cfg_ready} cfgReady={} pres={} bd={}/{} exp={} stats(recv={},queued={}) tags(total={},skill={},room={}) cfgSeen={}",
                                    host.cfg_ready_count(),
                                    host.present_clients_count(),
                                    host.build_done_clients_count(),
                                    host.expected_clients(),
                                    host.expected_clients(),
                                    st.2,
                                    st.1,
                                    tc.0,
                                    tc.1,
                                    tc.2,
                                    host.player_cfg_packets_seen(),
                                );
                            }
                            if now - self.steam_cfg_wait_since >= STEAM_SHOP_HOST_STAGE_TIMEOUT_SECS {
                                for slot in host.drop_shop_waiters(false) {
                                    eprintln!("[cfg-sync] slot {slot} timed out submitting final shop configuration");
                                }
                            }
                            if host.all_final_cfgs() {
                                // 提前记住参与玩家数（host 只读）与首局标志，归还 host 后据此重建 world。
                                let p = host.participants_count();
                                let stage_first = self.pre_game_config;
                                let mut all = match host.collect_cfgs() {
                                    Some(a) => a,
                                    None => {
                                        eprintln!("[cfg-sync] 配置未收齐（竞态），本轮放弃同步，下一帧重试");
                                        self.steam_host_ls = Some(host);
                                        self.accumulator = 0.0;
                                        return Ok(());
                                    }
                                };
                                all.retain(|(_, bytes)| game_core::progress::PlayerConfig::decode(bytes).is_some());
                                // **host 权威补齐**：把未被各端 cfg 覆盖的参与者（如已掉线的旧 host）从 host 的 `meta`
                                // 补成条目，让**各端应用同一份**（否则各端按各自 local meta 当种子 → 分叉/立即 DESYNC）。
                                // 注：必须在 `stage_world_for_participants` 之前读（它会重置 `self.meta`）。
                                for (i, orig) in host.config_participant_slots().into_iter().enumerate() {
                                    if !all.iter().any(|(index, _)| usize::from(*index) == i) {
                                        let profile_id = if stage_first { u32::from(orig) } else { i as u32 };
                                        if let Some(profile) = self.meta.profiles.iter().find(|p| p.player_id == profile_id) {
                                            all.push((i as u8, game_core::progress::PlayerConfig::from_profile(profile).encode()));
                                        }
                                    }
                                }
                                all.sort_by_key(|(index, _)| *index);
                                // 诊断：host 收集到各端配置的绑定（确认 client 上报的绑定是否到了 host）。
                                for (h_i, h_bytes) in &all {
                                    if let Some(h_cfg) = game_core::progress::PlayerConfig::decode(h_bytes) {
                                        eprintln!("[cfg-sync] HOST COLLECT idx={} binds={:?}", h_i, h_cfg.key_slots.iter().map(|s| s.map(|x| x.as_u32())).collect::<Vec<_>>());
                                    }
                                }
                                // First-round team assignment uses the finalized participant slots.
                                if stage_first {
                                    self.stage_world_for_participants(p, STEAM_SEED);
                                    self.begin_steam_replay(&host);
                                }
                                assign_steam_shop_teams(&self.meta, &mut all);
                                host.broadcast_final_cfgs(&all);
                                // 广播本局参与玩家 SteamID（按 new index），供各端在 host 掉线时确定性选举新 host。
                                let pids = host.participant_ids(self.steam_my_id);
                                host.broadcast_participants(&pids);
                                // 配置同步的全量列表只保证 `steam_participants`；“在线子集”（含“已离开”标记）
                                // 需紧接着广播一次，否则 client 的 `steam_online` 停在“全量” → 与 host 的标记不一致。
                                host.mark_online_dirty();
                                let stage = if stage_first { "pre-game" } else { "next round" };
                                eprintln!("[steam-host] synced {} player configs -> {stage} (round {}), participants={p}, ids={pids:?}", all.len(), self.meta.round);
                                let next_seq = host.next_seq();
                                self.steam_host_ls = Some(host); // 归还 host，释放 borrow 后重建 world
                                self.apply_player_cfgs(&all);
                                if !shop_configs_match(&self.meta, &all) {
                                    eprintln!("[cfg-sync] host could not apply round {} shop configuration", self.meta.round);
                                    self.broadcast_steam_leave();
                                    self.reset_to_main_menu(true);
                                    return Ok(());
                                }
                                self.teardown_round_end();
                                self.record_steam_replay_shop(next_seq, &all);
                                self.net_cfg = NetCfgSync::HostVerify(now);
                                self.pre_game_config = false;
                                self.accumulator = 0.0;
                                return Ok(()); // 同步阶段不推进战斗
                            }
                            self.steam_host_ls = Some(host);
                            self.accumulator = 0.0;
                            return Ok(()); // 同步阶段不推进战斗
                        }
                        if let NetCfgSync::HostVerify(since) = self.net_cfg {
                            self.jit_stall_reason = "cfg-sync";
                            let now = ctx.time.time_since_start().as_secs_f64();
                            let mut rcv = vec![0; 256 * 1024];
                            host.poll(&mut rcv);
                            host.broadcast_roster_ready(self.steam_local_ready, 0);
                            if self.frame % 30 == 0 {
                                host.resend_unverified_cfgs();
                            }
                            if now - since >= STEAM_SHOP_HOST_STAGE_TIMEOUT_SECS {
                                for slot in host.drop_shop_waiters(true) {
                                    eprintln!("[cfg-sync] slot {slot} timed out verifying the authoritative shop configuration");
                                }
                            }
                            if host.all_cfgs_verified() && !host.is_paused()
                                && now - self.steam_cfg_wait_since >= STEAM_SHOP_TRANSITION_SECS
                            {
                                host.reset_cfgs();
                                host.reset_round_inputs();
                                let world = game_core::world_ser::world_to_bytes(&self.world);
                                host.commit_combat_snapshot(game_core::world_ser::pack_snapshot(&world, &self.meta));
                                self.net_cfg = NetCfgSync::Idle;
                                self.steam_cfg_wait_since = 0.0;
                                self.log_steam_shop_verified();
                            }
                            self.steam_host_ls = Some(host);
                            self.accumulator = 0.0;
                            return Ok(());
                        }
                        // Steam host：配置同步完成后这里直接产帧（收齐各端输入才产，seq=0 即统一开始）。
                        let mut hrcv = vec![0u8; 256 * 1024];
                        let mut takeover_bcast = self.steam_host_broadcasting_takeover;
                        while self.accumulator >= TICK {
                            let me = self.local_player_input();
                            host.set_local_input(Some(game_core::netcode::encode_player_input(&me)));
                            host.poll_with_recovery_snapshot(&mut hrcv, || {
                                let world = game_core::world_ser::world_to_bytes(&self.world);
                                game_core::world_ser::pack_snapshot(&world, &self.meta)
                            });
                            // S2/S4：本 host 收到新 host 的 Takeover → 已被取缔（如客户端误判旧 host 掉线）。
                            // 停止作为权威、退回主菜单，避免与新 host 双权威脑裂（孤儿 host 续产帧）。
                            if host.is_superseded() {
                                eprintln!("[steam-host] SUPERSEDED: 收到新 host 的 Takeover，已取缔，转入归队");
                                // R6b：记录到的新 host（Takeover 来源）→ 转 client 归队；无来源则回主菜单。
                                let new_host = match host.superseded_by() {
                                    Some(net::transport::Peer::Steam { id, .. }) => id,
                                    _ => 0,
                                };
                                if self.steam_begin_rejoin_as_client(host, new_host) {
                                    self.accumulator = 0.0;
                                    return Ok(());
                                }
                                // 无法定位新 host：退回主菜单但保留会话（可重试归队）。
                                self.reset_to_main_menu(true);
                                self.accumulator = 0.0;
                                return Ok(());
                            }
                            // 迁移接管后：持续广播 Takeover（基线=快照 seq + 更新后的在线参与集），直到首个在线 client 连上产帧才停。
                            if takeover_bcast {
                                if let Some((_, bseq)) = host.current_snapshot() {
                                    host.broadcast_takeover(*bseq, self.steam_online.clone());
                                }
                            }
                            // 掉线判定（Steam 战斗端）：某 client 连续未上行超时 → 自动 drop（默认输入占位），其余端继续，不空转等它。
                            for dropped_idx in host.auto_drop_silent(ctx.time.time_since_start().as_secs_f64(), STEAM_CLIENT_SILENT_SECS) {
                                let sid = self.steam_participants.get(dropped_idx as usize).copied().unwrap_or(0);
                                logging::log(&format!("[steam-host] AUTO-DROP client {dropped_idx} (steamid={sid}, idle timeout) -> game continues"));
                            }
                            // 在线集变化（主动离开/掉线/重连）→ 立即广播；否则每 ~2s 兜底重播（重连端握手期会丢非 Snapshot 包）。
                            // 同时用同一份刷新**房主自己**的 `steam_online`，使房主界面也正确标“已离开”。
                            let online_periodic = self.host_frame_count % ONLINE_BCAST_EVERY == 0;
                            if host.take_online_dirty() || online_periodic {
                                self.steam_participants = host.participant_ids(self.steam_my_id);
                                let ids = host.online_ids(self.steam_my_id);
                                host.broadcast_participants(&ids);
                                self.steam_online = ids.clone();
                            }
                            if let Some((seq, frame)) = host.try_emit() {
                                takeover_bcast = false; // 首个在线 client 已连上，停止广播 Takeover
                                if seq < 30 {
                                    logging::log(&format!("[steam-host] emit seq={seq}, n_entries={}", frame.len()));
                                }
                                let recorded = self.steam_replay.as_ref().map(|_| frame.clone());
                                let inputs = authority_inputs(self.world.players.len(), frame);
                                self.step_sim(inputs, ticking);
                                let deathmatch_finished = self.meta.settle_deathmatch_frame(&mut self.world);
                                self.note_self_cast();
                                // 诊断：host 产帧间隔（>2 TICK 才打印；同时计入 5s 统计窗口）。
                                {
                                    let now = ctx.time.time_since_start().as_secs_f64();
                                    if self.last_step_wall > 0.0 {
                                        let gap_ms = ((now - self.last_step_wall) * 1000.0) as f32;
                                        self.host_emit_stats.record(gap_ms);
                                        if gap_ms > (2.0 * TICK * 1000.0) as f32 {
                                            logging::log(&format!("[jit] host sim gap {gap_ms:.0}ms at seq={seq} reason={}", self.jit_stall_reason));
                                            self.jit_stall_reason = "plain";
                                        }
                                    }
                                    self.last_step_wall = now;
                                }
                                self.host_frame_count += 1;
                                let checkpoint = steam::Checkpoint::sample(
                                    &mut host, &self.world, seq, self.host_frame_count,
                                );
                                // 周期统计（每 5s）：产帧间隔分布 + 因等输入而停摆的累计次数 + 最差 ping。
                                if self.host_frame_count % 300 == 0 {
                                    let ping_max = self
                                        .steam_pings
                                        .iter()
                                        .filter(|(id, _)| *id != self.steam_my_id)
                                        .map(|(_, ms)| *ms)
                                        .max()
                                        .unwrap_or(0);
                                    logging::log(&format!(
                                        "[stat] host frames={} seq={seq} wait_ticks={} ping_max={}ms emit=[{}] send=(direct={},queued={})",
                                        self.host_frame_count,
                                        self.steam_lobby_wait_ticks,
                                        ping_max,
                                        self.host_emit_stats.summary(),
                                        host.transport_ref().send_stats().0,
                                        host.transport_ref().send_stats().1
                                    ));
                                    self.host_emit_stats.reset();
                                }
                                let terminal = self.finish_steam_battle_frame(seq, deathmatch_finished);
                                if let Some(entries) = recorded {
                                    self.record_steam_replay_frame(seq, entries, terminal);
                                }
                                checkpoint.publish(&mut host, &self.world, &self.meta, terminal);
                                if terminal {
                                    self.accumulator = 0.0;
                                    break;
                                }
                                self.accumulator -= TICK;
                            } else {
                                // 诊断（节流）：尝试产帧但没收到 client 输入 → 说明 host→client 帧/输入链可能断。
                                self.steam_lobby_wait_ticks = self.steam_lobby_wait_ticks.wrapping_add(1);
                                if self.steam_lobby_wait_ticks % 120 == 1 {
                                    logging::log(&format!("[steam-host] trying to emit but waiting for client input (present={})", host.present_clients_count()));
                                }
                                break;
                            }
                        }
                        self.steam_host_broadcasting_takeover = takeover_bcast;
                        let host_paused = host.is_paused();
                        self.steam_host_ls = Some(host);
                        if host_paused {
                            // 暂停中：保持每 update 一次轮询（收暂停/恢复请求），但不让 accumulator 无限堆积。
                            self.jit_stall_reason = "paused";
                            self.accumulator = TICK;
                        }
                    } else if let Some(mut cli) = std::mem::take(&mut self.steam_cli_ls) {
                        // 本帧墙钟（判活/心跳用；与学习期同口径）。
                        let now = ctx.time.time_since_start().as_secs_f64();
                        // Steam client：开局配置·配置同步阶段——上报我的 PlayerCfg，等 host 广播 PlayerCfgAll 后完成。
                        if !self.steam_migrating && matches!(self.net_cfg, NetCfgSync::ClientWait | NetCfgSync::ClientVerify(_)) {
                            cli.set_config_round(self.meta.round);
                            self.jit_stall_reason = "cfg-sync";
                            // Fix2：配置同步期间判活**有界豁免** + 硬超时兜底。
                            // 配置同步期间会分派并缓存运行期消息，但不会应用权威帧。
                            // 有界判活豁免避免刚完成配置便误报静默；收不到本轮配置时仍用硬超时进入迁移探测。
                            if self.steam_cfg_wait_since <= 0.0 {
                                self.steam_cfg_wait_since = now;
                            }
                            let cfg_wait_secs = now - self.steam_cfg_wait_since;
                            let mut c_rcv = vec![0u8; 256 * 1024];
                            let host_traffic = cli.pump_learning(&mut c_rcv)?;
                            let host_left = cli.take_host_left().is_some();
                            let local_online = cli.transport_ref().servers_online();
                            if host_traffic || !local_online {
                                self.steam_note_host_alive(now);
                            }
                            let host_silent = local_online && cfg_wait_secs >= CFG_SYNC_LIVENESS_GRACE_SECS
                                && now - self.steam_last_host_pkt_at >= STEAM_HOST_SILENT_SECS;
                            let paused = cli.pause_view().paused;
                            let active_wait = self.steam_cfg_pause_time.active_wait(now, self.steam_cfg_wait_since, paused);
                            let timed_out = host_silent
                                || (!paused && active_wait >= STEAM_SHOP_CLIENT_WAIT_SECS);
                            if host_left || timed_out {
                                eprintln!(
                                    "[steam-client] shop synchronization interrupted: host_left={host_left} wait={cfg_wait_secs:.1}s active_wait={active_wait:.1}s -> migration probe"
                                );
                                self.steam_cfg_wait_since = 0.0;
                                self.steam_migrating = true;
                                self.steam_migrate_ticks = if host_left { MIGRATE_PROBE_TICKS } else { 0 };
                                self.steam_new_host_id = 0;
                                self.steam_cli_stale_ticks = 0;
                                self.steam_cli_ls = Some(cli);
                                self.accumulator = 0.0;
                                return Ok(());
                            }
                            // 保活：配置同步阶段也每帧上行（就绪 + 配好 + 在场输入），既防止 P2P 空闲被拆，
                            // 也持续向 host 续报 build_done=true（host 端判定“所有端配完”始终成立）。
                            let ref_enc = game_core::netcode::encode_player_input(&PlayerInput::default());
                            let _ = cli.send_room_state(self.steam_local_ready, false, /* build_done 已废弃：本流程用 all_cfgs+倒计时，不再用「配好」确认 */ &ref_enc);
                            self.steam_send_pending_pause(&mut cli);
                            if let NetCfgSync::ClientVerify(digest) = self.net_cfg {
                                if cfg_wait_secs >= STEAM_SHOP_TRANSITION_SECS {
                                    let _ = cli.send_cfg_verified(digest);
                                    if !cli.pause_view().paused && cli.pending_len() > 0 {
                                        self.net_cfg = NetCfgSync::Idle;
                                        self.steam_cfg_wait_since = 0.0;
                                        self.log_steam_shop_verified();
                                    }
                                }
                                self.steam_cli_ls = Some(cli);
                                self.accumulator = 0.0;
                                return Ok(());
                            }
                            // 上报我的 PlayerCfg（client 每帧发一次，确保 host 无论如何进入 HostGather 都能收到；
                            // Steam 可靠通道保证送达，重发仅为覆盖“host 尚未开始收集”的时序）。
                            let cfg_bytes = self.local_player_cfg();
                            let cfg_len = cfg_bytes.len();
                            let send_ok = if cfg_bytes.is_empty() {
                                false
                            } else {
                                cli.send_final_cfg(&cfg_bytes).is_ok()
                            };
                            // 诊断（节流）：确认 ClientWait 每帧真的在发 PlayerCfg（大小/发送是否成功/直发还是入队补发队列）。
                            self.steam_lobby_wait_ticks = self.steam_lobby_wait_ticks.wrapping_add(1);
                            if self.steam_lobby_wait_ticks % 60 == 1 {
                                let st = cli.transport_ref().send_stats();
                                eprintln!(
                                    "[steam-client] ClientWait sending cfg len={cfg_len} ok={send_ok} expect_seq={} stats(direct={},queued={},recv={})",
                                    cli.expect_seq(),
                                    st.0,
                                    st.1,
                                    st.2,
                                );
                            }
                            if let Some((all, participants)) = cli.recv_cfg_all(&mut c_rcv)? {
                                let encoded = net::Packet::PlayerCfgAll { round: self.meta.round,
                                    entries: all.clone(), participants: participants.clone() }.encode();
                                let digest = game_core::world_ser::state_hash_bytes(&encoded);
                                let stage_first = self.pre_game_config;
                                let stage = if stage_first { "pre-game" } else { "next round" };
                                eprintln!("[steam-client] got {} player configs -> {stage} (round {}), participants={}", all.len(), self.meta.round, participants.len());
                                // 收 host 广播的本局参与玩家 SteamID（按 new index），供 host 掉线时确定性选举新 host。
                                if let Ok(Some(ids)) = cli.recv_participants(&mut c_rcv) {
                                    self.steam_participants = ids.clone();
                                    self.steam_rebuild_roster(cli.transport_ref()); // S6：参与名单确定后按它重建头像/名单（对齐世界索引）
                                    // 注意：**不**在此设 `steam_online`（它=在线子集，由 host 随后广播），
                                    // 否则 client 会停在“全量在线” → 与 host 的“已离开”标记不一致。
                                    eprintln!("[steam-client] got participants ids={ids:?}");
                                }
                                let cli_next_seq_for_trace = cli.expect_seq();
                                self.steam_cli_ls = Some(cli); // 归还 cli，释放 borrow 后重建 world
                                // 首局开局：用 host 广播的参与玩家数重建 world/meta（不满员时两端角色一致），
                                // 并把本机索引更新为“在参与列表中的位置”（原 index 可能因缺席而收缩）。
                                if stage_first && !participants.is_empty() {
                                    let p = participants.len();
                                    let me_orig = self.steam_my_index;
                                    let me_new = participants.iter().position(|&x| x == me_orig).unwrap_or(0) as u8;
                                    self.stage_world_for_participants(p, STEAM_SEED);
                                    self.steam_my_index = me_new;
                                    eprintln!("[steam-client] reindexed me orig={me_orig} -> new={me_new}");
                                }
                                self.apply_player_cfgs(&all);
                                if !shop_configs_match(&self.meta, &all) {
                                    eprintln!("[cfg-sync] client could not verify round {} shop configuration", self.meta.round);
                                    self.steam_rejoin_handshaking = true;
                                    self.steam_rejoin_ticks = 0;
                                    self.net_cfg = NetCfgSync::Idle;
                                    self.accumulator = 0.0;
                                    return Ok(());
                                }
                                self.teardown_round_end();
                                self.trace_steam_replay_checkpoint("shop", cli_next_seq_for_trace, true);
                                self.net_cfg = NetCfgSync::ClientVerify(digest);
                                self.pre_game_config = false;
                                self.accumulator = 0.0;
                                return Ok(()); // 同步阶段不推进战斗
                            }
                            self.steam_cli_ls = Some(cli);
                            self.accumulator = 0.0;
                            return Ok(()); // 同步阶段不推进战斗
                        }
                        // Fix2：不在配置同步中 → 清掉同步计时（下次进入 ClientWait 重新起算）。
                        self.steam_cfg_wait_since = 0.0;
                        // Steam client：就绪/配置已完成；这里上行输入 + 严格按权威帧推进（乐观预测关）。
                        // 上行用 `send_room_state`（合包，Steam P2P 下实测可靠）；`send_input` 单独发送曾实测间歇丢。
                        let mut c_rcv = vec![0u8; 256 * 1024];
                        // R5c：归队握手——等 host 快照重建 world+meta 后再进入正常推进；超时回菜单。
                        if self.steam_rejoin_handshaking {
                            self.jit_stall_reason = "rejoin";
                            if self.steam_rejoin_started_at <= 0.0 {
                                self.steam_rejoin_started_at = now;
                            }
                            let host_traffic = cli.pump_learning(&mut c_rcv).unwrap_or(false);
                            let got = cli
                                .rejoin_world_step(&mut c_rcv, self.steam_my_id, self.steam_rejoin_ticks, RECONNECT_REQ_EVERY as u32)
                                .ok()
                                .flatten();
                            self.steam_rejoin_ticks = self.steam_rejoin_ticks.saturating_add(1);
                            let host_left = cli.take_host_left().is_some();
                            if host_traffic {
                                self.steam_note_host_alive(now);
                            }
                            if let Some(rejoin) = got {
                                let seq = rejoin.seq;
                                self.install_rejoined_world(rejoin);
                                self.steam_rejoin_handshaking = false;
                                self.steam_rejoin_ticks = 0;
                                self.steam_rejoin_started_at = 0.0;
                                self.steam_new_host_id = 0;
                                self.steam_note_host_alive(now);
                                self.steam_rebuild_roster(cli.transport_ref()); // S6：归队后按参与顺序重建名单（恢复角色头像）
                                eprintln!("[steam-rejoin] resumed from snapshot seq={seq}");
                                self.steam_cli_ls = Some(cli);
                                self.persist_rejoin_session();
                                self.accumulator = 0.0;
                                return Ok(());
                            } else if host_left
                                || self.steam_host_timeout(now, host_traffic, cli.transport_ref().servers_online(), false).is_some()
                            {
                                eprintln!(
                                    "[steam-rejoin] host lost during handshake (left={host_left}) -> migration"
                                );
                                self.steam_migrating = true;
                                self.steam_migrate_ticks = if host_left { MIGRATE_PROBE_TICKS } else { 0 };
                                self.steam_new_host_id = 0;
                                self.steam_cli_stale_ticks = 0;
                                self.steam_last_host_pkt_at = 0.0;
                                self.steam_rejoin_handshaking = false;
                                self.steam_rejoin_ticks = 0;
                                self.steam_rejoin_started_at = 0.0;
                                self.steam_cli_ls = Some(cli);
                                self.accumulator = 0.0;
                                return Ok(());
                            } else if self.steam_rejoin_started_at > 0.0
                                && now - self.steam_rejoin_started_at >= STEAM_REJOIN_TIMEOUT_SECS
                            {
                                eprintln!(
                                    "[steam-rejoin] handshake timeout after {:.1}s -> return to menu",
                                    now - self.steam_rejoin_started_at
                                );
                                self.steam_cli_ls = Some(cli);
                                self.steam_rejoin_handshaking = false;
                                self.steam_rejoin_ticks = 0;
                                self.steam_rejoin_started_at = 0.0;
                                self.steam_new_host_id = 0;
                                // 归队握手超时：保留会话（可重试），仅回菜单。
                                self.reset_to_main_menu(true);
                                self.menu_hint = i18n::t("无法重新加入上一局，已返回主菜单").to_string();
                                self.accumulator = 0.0;
                                return Ok(());
                            }
                            self.steam_cli_ls = Some(cli);
                            self.accumulator = 0.0;
                            return Ok(());
                        }
                        // 正处于「主机迁移/重连探测」流程：推进迁移状态机（**先探测原 host 是否还在→在则重连接回；
                        // 否则选举新 host 迁移**），不推进世界（避免与最终权威分叉）。
                        // 注：Steam 掉线统一走这里（D2-A）；旧的 `poll_steam_reconnect` 因依赖从未置位的 `conn_dropped`
                        // 而不可达，已删除。
                        if self.steam_migrating {
                            self.jit_stall_reason = "migrating";
                            let leftover = self.poll_steam_migration(cli, &mut c_rcv, now)?;
                            // 若是新 host 已消费 cli（转为 host_ls），则不归还；否则归还 cli。
                            if let Some(cli) = leftover {
                                self.steam_cli_ls = Some(cli);
                                self.persist_rejoin_session();
                            }
                            self.accumulator = 0.0;
                            return Ok(());
                        }
                        // 输入**每模拟 tick 上行一条**（与 host 每帧消耗 1 条一一对应）。
                        // 注：不能改成“每次 update 只发一条”——若 client 渲染<60fps，发送率会低于 host
                        // 产帧率，host `try_emit` 就会因缺输入而停摆（实测：sim 掉到 ~20–30Hz 且抖）。
                        self.steam_send_pending_pause(&mut cli);
                        // R8：有界 backlog 追赶——正常按 accumulator 步进；若 backlog 超过阈值，
                        // 则在本 update 内额外消费 pending（最多 CATCHUP_MAX_PER_UPDATE 步），尽快回到 live。
                        // 追赶步不由 accumulator 供资（不扣 accumulator），避免追赶后 accumulator 欠账变慢。
                        let mut steps_this_update: usize = 0;
                        while should_step_more(self.accumulator, cli.pending_len(), steps_this_update) {
                            let funded = self.accumulator >= TICK;
                            // 诊断（每 5s 汇总）：上行输入间隔。
                            {
                                let now = ctx.time.time_since_start().as_secs_f64();
                                if self.last_input_send_wall > 0.0 {
                                    self.client_input_stats
                                        .record(((now - self.last_input_send_wall) * 1000.0) as f32);
                                }
                                self.last_input_send_wall = now;
                            }
                            let enc = game_core::netcode::encode_player_input(&self.local_player_input());
                            let _ = cli.send_room_state(self.steam_local_ready, false, /* build_done 已废弃：本流程用 all_cfgs+倒计时，不再用「配好」确认 */ &enc);
                            let was_paused = cli.pause_view().paused;
                            let (stepped, host_traffic) = cli.step_frame_with_host_activity(&mut c_rcv).unwrap_or_default();
                            // L4：host 广播的统一在线集（离开/掉线/重连）→ 更新"已离开"标记依据（不动 steam_participants）。
                            if let Some(ids) = cli.take_online_participants() {
                                if self.steam_online != ids {
                                    logging::log(&format!("[steam-client] online set updated -> {ids:?}"));
                                    self.steam_online = ids;
                                }
                            }
                            if let Some(ents) = stepped {
                                self.steam_note_host_alive(now); // 收到权威帧 → 判活时间器清零
                                self.client_pending_max = self.client_pending_max.max(cli.pending_len());
                                // 诊断：模拟帧间隔（>2 TICK 才打印；同时计入 5s 统计窗口）。
                                {
                                    let now = ctx.time.time_since_start().as_secs_f64();
                                    if self.last_step_wall > 0.0 {
                                        let gap_ms = ((now - self.last_step_wall) * 1000.0) as f32;
                                        self.client_frame_stats.record(gap_ms);
                                        if gap_ms > (2.0 * TICK * 1000.0) as f32 {
                                            logging::log(&format!("[jit] client sim gap {:.0}ms (next seq {} reason={})", gap_ms, cli.expect_seq(), self.jit_stall_reason));
                                            self.jit_stall_reason = "plain";
                                        }
                                    }
                                    self.last_step_wall = now;
                                }
                                let inputs = authority_inputs(self.world.players.len(), ents);
                                self.step_sim(inputs, ticking);
                                let deathmatch_finished = self.meta.settle_deathmatch_frame(&mut self.world);
                                self.note_self_cast();
                                // 诊断：推进到哪一帧（不再逐帧打印，改由 5s [stat] 汇总）。
                                let last = cli.expect_seq().saturating_sub(1);
                                // 分歧检测：若 host 广播过该 seq 的世界哈希，与本端比对；不一致即帧同步分歧。
                                if let Some(host_hash) = cli.take_state_hash_for(last) {
                                    let mine = game_core::world_ser::state_hash(&self.world);
                                    if mine != host_hash {
                                        logging::log(&format!("[steam-client] DESYNC at seq={last}: host={host_hash:#018x} mine={mine:#018x}"));
                                        self.desync_detected = true;
                                    }
                                }
                                // 周期统计（每 5s）：帧间隔分布 + 输入上行间隔 + pending 峰值 + 到 host 的延迟。
                                if last % 300 == 0 {
                                    let host_id = self.steam_participants.first().copied().unwrap_or(0);
                                    logging::log(&format!(
                                        "[stat] client me={} seq={last} stale={} pending_max={} ping_host={:?}ms recv={} pending={} req={} frame=[{}] in=[{}]",
                                        self.steam_my_index,
                                        self.steam_cli_stale_ticks,
                                        self.client_pending_max,
                                        self.steam_ping_of(host_id),
                                        cli.transport_ref().recv_tag_counts().0,
                                        cli.pending_len(),
                                        cli.frame_requests_sent(),
                                        self.client_frame_stats.summary(),
                                        self.client_input_stats.summary()
                                    ));
                                    self.client_frame_stats.reset();
                                    self.client_input_stats.reset();
                                    self.client_pending_max = 0;
                                }
                                let terminal = self.finish_steam_battle_frame(last, deathmatch_finished);
                                self.trace_steam_replay_checkpoint("frame", last, terminal);
                                if terminal {
                                    self.accumulator = 0.0;
                                    break;
                                }
                                if funded {
                                    self.accumulator -= TICK;
                                }
                                steps_this_update += 1;
                            } else {
                                // 房主主动离开广播 → 立即进入迁移选举（跳过 3s stale + probe）。
                                // M1 诊断：打印离开者身份 + 发送者(self.host) —— 用于查清"那条 Leave 到底谁发的"。
                                if let Some(left_id) = cli.take_host_left() {
                                    let hp = cli.host_peer();
                                    logging::log(&format!(
                                        "[steam-client] host broadcast Leave (leaver={left_id}, sender/host={hp:?}) -> immediate migration"
                                    ));
                                    self.steam_migrating = true;
                                    self.steam_migrate_ticks = MIGRATE_PROBE_TICKS; // 跳过探测阶段，直接选举
                                    self.steam_new_host_id = 0;
                                    self.steam_note_host_alive(now);
                                    self.accumulator = 0.0;
                                    break;
                                }
                                let paused = cli.pause_view().paused;
                                if paused {
                                    self.jit_stall_reason = "paused";
                                }
                                // 暂停时房主仍重播 PauseState。只有收到新包才刷新判活。
                                if let Some(silent_secs) = self.steam_host_timeout(now, (was_paused || paused) && host_traffic, cli.transport_ref().servers_online(), !paused) {
                                    eprintln!("[steam-client] NO frames for {silent_secs:.1}s ({} ticks) -> entering reconnect-probe / host-migration (host={:?}, paused={paused})", self.steam_cli_stale_ticks, cli.host_peer());
                                    self.steam_migrating = true;
                                    self.steam_migrate_ticks = 0;
                                    self.steam_new_host_id = 0;
                                    self.steam_cli_stale_ticks = 0;
                                    self.steam_last_host_pkt_at = 0.0; // 迁移期间暂停判活（由归队快照重新启用）
                                    self.accumulator = 0.0;
                                    break;
                                }
                                break; // 等权威帧（不扣 accumulator；上限由 accumulate_tick 夹住，避免无限增长后一帧快进过多）
                            }
                        }
                        if cli.pause_view().paused {
                            // 暂停中：保持每 update 一次轮询（收 host 的恢复广播），但不堆积 accumulator。
                            self.accumulator = TICK;
                        }
                        self.steam_cli_ls = Some(cli);
                    }
                }
                // 非 Steam 模式才走 UDP host/client/单机 分支（Steam 已在上面的块里推进了世界）。
                if !self.steam_active() {
                // 联网 · 开房作 host：接收 client 加入，全部到齐后移交 HostLockstep（不强制 READY/GO，
                // 由“host 收齐输入即产首帧”自然统一起始。）。
                self.poll_host_join_phase();
                if let Some(mut host) = std::mem::take(&mut self.net_host_ls) {
                    // 多于局：学习结束后的「配置同步」阶段——收齐各端配置(含自身) → 广播 PlayerCfgAll → 完成。
                    if self.net_cfg == NetCfgSync::HostGather {
                        // 本轮配置同步首次进入：清空上一轮残留（cfgs）+ 在途旧包，避免收到旧包当本轮配置（局间绑定被清空的竞态）。
                        if !self.host_cfg_drained {
                            self.host_cfg_drained = true;
                            host.reset_cfgs();
                            host.drain_cfg();
                        }
                        let mut g_rcv = vec![0u8; 256 * 1024];
                        host.poll_cfg(&mut g_rcv);
                        let cfg_bytes = self.local_player_cfg();
                        if !cfg_bytes.is_empty() {
                            host.set_local_cfg(cfg_bytes);
                        }
                        if host.all_cfgs() {
                            // 竞态保护：等配置稳定（连续 HOST_CFG_SETTLE_TICKS 帧）再收集，避免上一局在途旧包让 all_cfgs 提前满足、广播旧配置。
                            if self.host_cfg_settle < HOST_CFG_SETTLE_TICKS {
                                self.host_cfg_settle += 1;
                                self.net_host_ls = Some(host);
                                return Ok(());
                            }
                            let all = match host.collect_cfgs() {
                                Some(a) => a,
                                None => {
                                    eprintln!("[cfg-sync] 配置未收齐（竞态），本轮放弃同步，下一帧重试");
                                    self.net_host_ls = Some(host);
                                    return Ok(());
                                }
                            };
                            // 诊断：host 收集到各端配置的绑定（确认 client 上报的绑定是否到了 host）。
                            for (h_i, h_bytes) in &all {
                                if let Some(h_cfg) = game_core::progress::PlayerConfig::decode(h_bytes) {
                                    eprintln!("[cfg-sync] HOST COLLECT idx={} binds={:?}", h_i, h_cfg.key_slots.iter().map(|s| s.map(|x| x.as_u32())).collect::<Vec<_>>());
                                }
                            }
                            host.broadcast_cfgs(&all);
                            let stage = if self.pre_game_config { "pre-game" } else { "next round" };
                            eprintln!("[meta] host synced {} player configs -> {stage} (round {})", all.len(), self.meta.round);
                            self.apply_player_cfgs(&all);
                            self.teardown_round_end();
                            host.reset_cfgs(); // 为下一局复用
                            self.net_cfg = NetCfgSync::Idle;
                            self.pre_game_config = false;
                        } else {
                            self.host_cfg_settle = 0;
                        }
                        self.net_host_ls = Some(host);
                        return Ok(()); // 同步阶段不推进战斗
                    }
                    // 联网 · host 运行：等齐 N 端输入才产 seq 帧（try_emit Some），用同帧喂自己 world 并广播。
                    let mut host_rcv = vec![0u8; 4096];
                    while self.accumulator >= TICK {
                        let me = self.local_player_input();
                        host.set_local_input(Some(game_core::netcode::encode_player_input(&me)));
                        host.poll(&mut host_rcv);
                        // 掉线判定：任一 client 空闲超时才自动 mark_dropped（不卡全队）。
                        for dropped_idx in host.auto_drop_idle(HOST_DROP_TICKS) {
                            logging::log(&format!("[host] AUTO-DROP client {dropped_idx} (idle timeout) -> game continues"));
                        }
                        if let Some((seq, frame)) = host.try_emit() {
                            if seq == 0 {
                                eprintln!("[host] emit seq=0: started, n_entries={}", frame.len());
                            }
                            let n = self.world.players.len();
                            let mut inputs = vec![PlayerInput::default(); n];
                            for (idx, bytes) in frame {
                                if (idx as usize) < n {
                                    inputs[idx as usize] =
                                        game_core::netcode::decode_player_input(&bytes).unwrap_or_default();
                                }
                            }
                            self.step_sim(inputs, ticking);
                            self.note_self_cast();
                            // 周期保存快照（供掉线者重连时拉取当前状态接回）。
                            self.host_frame_count += 1;
                            // 周期性世界状态哈希（client 推进到同 seq 时比对，判定帧同步分歧）+ 本地快照（重连用）。
                            // 局域网无主机迁移，故**不广播**快照（只本地保存，供掉线重连按需单发）。
                            let before_scoring = if self.host_frame_count % SNAPSHOT_EVERY == 0 {
                                let wb = game_core::world_ser::world_to_bytes(&self.world);
                                // LAN's NetLink checks the hash before applying the frame's score.
                                host.broadcast_state_hash(seq, game_core::world_ser::state_hash_bytes(&wb));
                                Some(wb)
                            } else {
                                None
                            };
                            let deathmatch_finished = self.meta.settle_deathmatch_frame(&mut self.world);
                            if let Some(wb) = before_scoring {
                                let wb = if self.world.mode == 2 { game_core::world_ser::world_to_bytes(&self.world) } else { wb };
                                let sb = game_core::world_ser::pack_snapshot(&wb, &self.meta);
                                host.set_snapshot(sb, host.next_seq());
                            }
                            if deathmatch_finished {
                                self.accumulator = 0.0;
                                break;
                            }
                            self.accumulator -= TICK;
                        } else {
                            break; // 未收齐本帧：停在此 tick，下一帧 host.poll 会再收、补发缺失帧
                        }
                    }
                    self.net_host_ls = Some(host);
                } else if let Some(mut link) = std::mem::take(&mut self.net_link) {
                    // 缓存本机序号：net_link 已被 take，期间的 self_index()/local_player_cfg() 不能回落到 PLAYER_ID=0。
                    self.lan_my_index = link.my_index();
                    // 多于局：学习结束后的「配置同步」阶段——上报我的配置，等 host 广播 PlayerCfgAll 后完成。
                    if self.net_cfg == NetCfgSync::ClientWait {
                        let cfg_bytes = self.local_player_cfg();
                        if !cfg_bytes.is_empty() {
                            link.upload_cfg(&cfg_bytes)?;
                        }
                        if let Some(all) = link.recv_cfg_all()? {
                            let stage = if self.pre_game_config { "pre-game" } else { "next round" };
                            eprintln!("[meta] client got {} player configs -> {stage} (round {})", all.len(), self.meta.round);
                            self.apply_player_cfgs(&all);
                            self.teardown_round_end();
                            self.net_cfg = NetCfgSync::Idle;
                            self.pre_game_config = false;
                        }
                        self.net_link = Some(link);
                        return Ok(()); // 同步阶段不推进战斗
                    }
                    // 联网：加入者 —— 每帧持续上行输入（让 host 能收齐并产首帧），并收帧推进。
                    // 收到首帧即开始（started 首帧凭底）；丢帧由 lockstep 自动补发，不会永久不同步。
                    // 若已判定掉线（conn_dropped）：冻结世界，等待重连入口（按 R）。
                    if self.conn_dropped {
                        // 只做重连尝试，不推进世界（避免与 host 分叉）。
                        self.poll_reconnect(ctx, &mut link);
                        self.net_link = Some(link);
                        self.accumulator = 0.0;
                        return Ok(());
                    }
                    // 输入**每模拟 tick 上行一条**（与 host 每帧消耗 1 条一一对应）；
                    // 不能改成“每次 update 只发一条”（会因 client 帧率<60 而使 host 缺输入停摆）。
                    while self.accumulator >= TICK {
                        let enc = game_core::netcode::encode_player_input(&self.local_player_input());
                        // 无条件上行（无论是否已收到首帧）。
                        link.upload(&enc)?;
                        // 收到权威帧则按权威推进（严格 lockstep，保证逐位一致）。
                        // 未收到帧【不乐观预测】——等待 host 的权威帧即可。乐观预测（4.7 阶段一）会与后续
                        // 权威帧叠加、导致本地 World 与 host 分叉（若要乐观手感需配完整回滚，见 LATENCY_MASKING 阶段二）。
                        // 渲染插值：局域网 client 由 `link.step_frame` 内部推进世界，故先记上一帧位置。
                        self.prev_player_pos = self.world.players.iter().map(|p| p.pos).collect();
                        if link.step_frame(&mut self.world, ticking)?.is_some() {
                            self.note_self_cast();
                            // 诊断（本轮加）：模拟帧间隔异常（>2 TICK）打印（局域网路径）。
                            {
                                let now = ctx.time.time_since_start().as_secs_f64();
                                let gap = now - self.last_step_wall;
                                if self.last_step_wall > 0.0 && gap > 2.0 * TICK {
                                    logging::log(&format!("[jit] lan client sim gap {:.0}ms", gap * 1000.0));
                                }
                                self.last_step_wall = now;
                            }
                            // 分歧检测：step_frame 内比对了 host 世界哈希，不一致则标记并警示。
                            if let Some(seq) = link.take_desync_seq() {
                                eprintln!("[client] DESYNC detected at seq={seq} -> 帧同步分歧，本局后续可能不一致");
                                self.desync_detected = true;
                            }
                            if self.meta.settle_deathmatch_frame(&mut self.world) {
                                self.accumulator = 0.0;
                                break;
                            }
                            self.accumulator -= TICK;
                        } else {
                            link.bump_stale();
                            if link.stale_ticks() >= CLIENT_STALE_TICKS {
                                // 太久没收到权威帧 → 判定掉线，进入重连界面。
                                eprintln!("[client] NO frames for {} ticks -> connection dropped, waiting for reconnect (R)",
                                    link.stale_ticks());
                                self.conn_dropped = true;
                                return Ok(());
                            }
                            // 本 tick 不推进，等权威帧补齐（帧会由 lockstep 补发/排队，稍后追上）。
                            // 注意：不扣 accumulator；上限由 accumulate_tick 夹住，避免无限增长后一帧快进过多。
                            break;
                        }
                    }
                    self.net_link = Some(link);
                } else {
                    // host 尚未收齐 client（net_host 仍在 handshake 阶段、未转 HostLockstep）：不推进世界，
                    // 否则会误走下面的“单机带 AI”分支（bot_targets 为空）导致索引越界崩溃。
                    if self.net_host.is_some() {
                        self.accumulator = 0.0;
                        return Ok(());
                    }
        // 单机：Solo 训练场用「本机输入 + 靶子 AI」；否则带 AI 机器人。
                    let is_solo = self.app == AppState::Solo;
                    while self.accumulator >= TICK {
                        if is_solo {
                            let me = self.self_index();
                            let n = self.world.players.len();
                            let mut inputs = vec![PlayerInput::default(); n];
                            if (me as usize) < n {
                                inputs[me as usize] = self.local_player_input();
                            }
                            self.bot_inputs(&mut inputs);
                            self.step_sim(inputs, ticking);
                            self.note_self_cast();
                        } else {
                            let inputs = self.compute_inputs();
                            self.step_sim(inputs, ticking);
                            self.note_self_cast();
                        }
                        if self.meta.settle_deathmatch_frame(&mut self.world) {
                            self.accumulator = 0.0;
                            break;
                        }
                        self.accumulator -= TICK;
                    }
                }
                } // end 非 Steam 分支
                // 本局结束 → 结算并进入学习/技能配置阶段。
                // 训练场（Solo）额外规则：**玩家阵亡也算本轮结束**（否则靶子互不打，会卡着干等）。
                let is_solo = self.app == AppState::Solo;
                let self_alive = self.world.players.first().map(|p| p.alive).unwrap_or(false);
                if self.world.mode != 2 && !uses_steam_round_boundary(self.steam_active(), &self.world, &self.meta)
                    && training_round_over(self.world.round_over(), is_solo, self_alive)
                {
                    self.settle_round();
                }
                Ok(())
            }
        }
    }

    fn mouse_button_down_event(
        &mut self,
        _ctx: &mut Context,
        _button: ggez::input::mouse::MouseButton,
        _x: f32,
        _y: f32,
    ) -> GameResult {
        // 鼠标点击统一在 `poll_input` 里轮询处理；事件回调保持默认（无操作）。
        Ok(())
    }

    /// 诊断（本次会话加）：打印收到的键盘事件 + 窗口焦点变化。
    /// 作用：区分“按键根本没到本进程（窗口无焦点/多窗口）”与“到了但逻辑没处理”。
    /// ggez 的键盘由 winit 事件分发，**窗口无焦点时不发 KeyboardInput**，直接观察日志即可定位。
    fn key_down_event(&mut self, _ctx: &mut Context, input: ggez::input::keyboard::KeyInput, repeated: bool) -> GameResult {
        #[cfg(feature = "steam")]
        if self.text_focus() == Some(TextField::Chat) && !self.ime_composing {
            if let Some(text) = input.event.text.as_deref() {
                append_text_limited(&mut self.lobby_chat.key_text, text, net_steam::lobby_chat::MAX_TEXT_CHARS);
            }
        }
        let mods = input.mods;
        #[cfg(feature = "steam")]
        if !repeated && !self.editing_text() && self.chat_input_available() {
            self.lobby_chat.note_shortcut(self.frame, &input.event.logical_key, mods.shift_key());
        }
        if !repeated && !self.editing_text() && !mods.control_key() && !mods.alt_key() && !mods.super_key() {
            if let Some(binding) = ime_shortcut_binding(&input.event.logical_key, input.event.physical_key) {
                let combat = self.combat_ui_active() && !self.escape_menu;
                #[cfg(feature = "steam")]
                let combat = combat && !self.steam_in_lobby;
                let stop = if combat {
                    self.local_settings.bind_key(local_settings::BindAction::Stop)
                } else {
                    local_settings::BindKey::Unbound
                };
                self.ime_shortcuts.press(binding, input.event.physical_key, stop);
            }
        }
        if self.editing_text() { return Ok(()); }
        #[cfg(feature = "steam")]
        if !repeated && self.room_cfg_edit && !self.ime_composing
            && (self.steam_in_lobby || self.steam_lobby_create)
            && !self.steam_room_clock.waiting() && self.steam_lobby_pending.is_none()
            && !mods.control_key() && !mods.alt_key() && !mods.super_key()
        {
            steam::room_edit::navigate(
                &mut self.room_cfg_group,
                &mut self.room_cfg_row,
                &input.event.logical_key,
            );
        }
        eprintln!("[input] key_down focused logical={:?} physical={:?} repeated={repeated}", input.event.logical_key, input.event.physical_key);
        Ok(())
    }

    fn key_up_event(&mut self, _ctx: &mut Context, input: ggez::input::keyboard::KeyInput) -> GameResult {
        self.ime_shortcuts.release(input.event.physical_key);
        Ok(())
    }

    fn focus_event(&mut self, _ctx: &mut Context, gained: bool) -> GameResult {
        if !gained {
            #[cfg(feature = "steam")]
            self.lobby_chat.cancel_shortcut();
            self.ime_shortcuts = ImeShortcutInput::default();
            self.match_menu_keys = MatchMenuKeys::default();
        }
        eprintln!("[input] window focus gained={gained}");
        Ok(())
    }

    /// 鼠标滚轮（U3）：仅在学习阶段 + 商店页驱动明细滚动；
    /// 其余阶段/页无滚动内容，忽略。y>0 上滚、y<0 下滚（与 ↑↓ 方向一致）。
    /// winit 循环已在 main.rs:5842 把 `MouseWheel` 转发到此。
    fn mouse_wheel_event(&mut self, _ctx: &mut Context, _x: f32, y: f32) -> GameResult {
        use game_core::meta::MatchPhase;
        #[cfg(feature = "steam")]
        if self.text_focus() == Some(TextField::Chat) {
            return Ok(());
        }
        // 对局内 Esc 菜单：滚轮上/下移动选择（与 ↑/↓ 同义），并**不**驱动相机缩放。
        if y != 0.0 && self.escape_menu {
            let up = y > 0.0;
            let n = escape_menu_items(self.steam_active()).len();
            self.escape_menu_selection =
                next_escape_selection(self.escape_menu_selection, if up { -1 } else { 1 }, n);
            self.escape_menu_confirm = None;
            self.audio.play(audio::AudioCue::UiMove);
            return Ok(());
        }
        // 菜单滚轮 = 选中项上下移动（与 ↑/↓ 同义；y>0 上、y<0 下）。各界面用自己的选中字段/范围。
        if y != 0.0 && self.settings_open {
            let up = y > 0.0;
            if self.keybinds_open {
                let n = local_settings::BIND_ACTIONS.len();
                if n > 0 {
                    self.keybinds_sel = if up { (self.keybinds_sel + n - 1) % n } else { (self.keybinds_sel + 1) % n };
                    self.audio.play(audio::AudioCue::UiMove);
                }
            } else if self.workshop_open {
                let n = self.workshop_row_views().len();
                if n > 0 {
                    self.workshop_sel = if up { (self.workshop_sel + n - 1) % n } else { (self.workshop_sel + 1) % n };
                    self.audio.play(audio::AudioCue::UiMove);
                }
            } else {
                let n = SETTINGS_ROWS.len();
                self.settings_row = if up { (self.settings_row + n - 1) % n } else { (self.settings_row + 1) % n };
                self.settings_scroll = scroll_to_show(self.settings_row, self.settings_scroll, SETTINGS_VISIBLE, n);
                self.audio.play(audio::AudioCue::UiMove);
            }
            return Ok(());
        }
        // 训练场设置：滚轮移动选中行。
        if y != 0.0 && self.training_open {
            let up = y > 0.0;
            self.training_row = if up { (self.training_row + TRAINING_ROWS - 1) % TRAINING_ROWS } else { (self.training_row + 1) % TRAINING_ROWS };
            self.audio.play(audio::AudioCue::UiMove);
            return Ok(());
        }
        // Steam 大厅子菜单 / 房间列表。
        #[cfg(feature = "steam")]
        {
            if y != 0.0 && self.steam_lobby_menu {
                let up = y > 0.0;
                self.steam_lobby_selection = if up { (self.steam_lobby_selection + 2) % 3 } else { (self.steam_lobby_selection + 1) % 3 };
                self.audio.play(audio::AudioCue::UiMove);
                return Ok(());
            }
            if y != 0.0 && self.steam_lobby_list {
                let n = self.steam_list_lobbies.len();
                if n > 0 {
                    let up = y > 0.0;
                    self.steam_list_selection = if up { (self.steam_list_selection + n - 1) % n } else { (self.steam_list_selection + 1) % n };
                    self.audio.play(audio::AudioCue::UiMove);
                }
                return Ok(());
            }
        }
        // 主菜单卡片（无子界面时）。
        if y != 0.0 && self.app == AppState::MainMenu {
            let up = y > 0.0;
            self.menu_selection = if up { (self.menu_selection + MENU_COUNT - 1) % MENU_COUNT } else { (self.menu_selection + 1) % MENU_COUNT };
            return Ok(());
        }
        // 对战阶段：滚轮交给 `update_camera` 做光标锚点缩放（行/像素增量归一化，避免像素滚轮一下跳满）。
        if self.combat_ui_active() {
            let n = if y.abs() > 5.0 { y / 100.0 } else { y };
            self.wheel += n;
            return Ok(());
        }
        if self.shop_transition_active() || self.meta.phase != MatchPhase::Learning || self.learn_page != 1 {
            return Ok(());
        }
        let owned_items: Vec<game_core::item::ItemId> = self
            .meta
            .profiles
            .iter()
            .find(|p| p.player_id == self.self_index())
            .map(|p| p.items.clone())
            .unwrap_or_default();
        let entries = game_core::item::shop_category_entries(self.shop_category, &owned_items);

        let visible = 11usize; // U3：可见行数 clamp 到 11（与 1..9/0/- 键对齐）
        let max_scroll = entries.len().saturating_sub(visible);
        let step = 1usize;
        if y > 0.0 {
            self.shop_scroll = self.shop_scroll.saturating_sub(step);
        } else if y < 0.0 {
            self.shop_scroll = (self.shop_scroll + step).min(max_scroll);
        }
        Ok(())
    }

    fn draw(&mut self, ctx: &mut Context) -> GameResult {
        // S12：大厅操作进行中（连接中）显示「连接中…」，不进房间/菜单界面。
        #[cfg(feature = "steam")]
        if self.steam_lobby_pending.is_some() {
            return self.draw_steam_connecting(ctx);
        }
        #[cfg(feature = "steam")]
        if self.steam_room_clock.waiting() {
            return self.draw_steam_host_left_overlay(ctx);
        }
        if self.app == AppState::MainMenu {
            return self.draw_menu(ctx);
        }
        self.draw_scene(ctx)
    }
}

impl Game {
    /// 当前文本输入焦点；`None` = 非文本态（字母快捷键生效）。见 `TextField`。
    #[cfg(feature = "steam")]
    fn text_focus(&self) -> Option<TextField> {
        if self.lobby_chat.draft.is_some() && self.chat_input_available() {
            return Some(TextField::Chat);
        }
        if self.room_cfg_edit {
            // 设置编辑器打开时：只有正在自定义输入某行才接管文本，否则快捷键（分组/导航）照常。
            return if self.room_cfg_input.is_some() {
                Some(TextField::CfgCustom)
            } else {
                None
            };
        }
        None
    }

    /// 按焦点取文本缓冲（[`Self::text_focus`] 的对应写入目标）。
    #[cfg(feature = "steam")]
    fn text_buffer_mut(&mut self, f: TextField) -> Option<&mut String> {
        match f {
            TextField::Chat => self.lobby_chat.draft.as_mut(),
            TextField::CfgCustom => self.room_cfg_input.as_mut(),
        }
    }

    /// 文本输入回调（由自定义事件循环在 winit 的 `Ime::Commit` 事件上调用）：
    /// 把输入法确认提交的字符追加到 [`Self::text_focus`] 指向的文本字段（支持中文 IME）。
    /// 注意：winit 0.30 已移除 `ReceivedCharacter`，文本只走 `Ime::Commit`（见事件循环 `WindowEvent::Ime` 分支）。
    fn on_text_input(&mut self, text: &str) {
        // 标记最近一次 IME 提交发生在下一帧（即 `just(c)` 将要运行的帧），供 ASCII 白名单去重（C8）。
        self.last_ime_commit_frame = self.frame.wrapping_add(1);
        #[cfg(feature = "steam")]
        {
            // 剔除控制字符（\r \n \t 等）；中文全角字符/空格都保留。
            let clean: String = text.chars().filter(|c| !c.is_control()).collect();
            if clean.is_empty() {
                return;
            }
            let Some(focus) = self.text_focus() else { return };
            let limit = if focus == TextField::Chat {
                self.lobby_chat.key_text.clear();
                if self.net_diag {
                    eprintln!("[room-chat] ime_commit chars={} bytes={}", clean.chars().count(), clean.len());
                }
                net_steam::lobby_chat::MAX_TEXT_CHARS
            } else { TEXT_FIELD_MAX_CHARS };
            if let Some(buf) = self.text_buffer_mut(focus) {
                append_text_limited(buf, &clean, limit);
            }
        }
        #[cfg(not(feature = "steam"))]
        {
            let _ = text;
        }
    }

    /// 完成开局前的技能配置：第一局前同步各端 build（局域网走 HostGather/ClientWait），单机直接开打。
    /// 联网 host：接收 client 加入，全部到齐后把 `net_host` 移交为 `net_host_ls`。
    /// 在“开局配置”阶段与 Fighting 阶段都调用，确保 host 在等人时就开始收人（否则先到的 client 会握手超时）。
    fn poll_host_join_phase(&mut self) {
        if let Some(mut hs) = std::mem::take(&mut self.net_host) {
            let mut host_rcv = vec![0u8; 4096];
            hs.poll_join(&mut host_rcv);
            if hs.joined >= hs.expected() {
                eprintln!("[host] ALL {} clients joined -> hand to HostLockstep", hs.joined);
                let n = self.world.players.len();
                // 读各 client 槽位的稳定身份（Steam=SteamID，局域网=握手随机/指定），交付给 HostLockstep 供重连按身份找回。
                let expected_clients = n.saturating_sub(1); // host 参与占 player 0
                let identities: Vec<Option<u64>> = (0..expected_clients)
                    .map(|c| hs.identity_of((1 + c) as u8))
                    .collect();
                let transport = hs.into_transport();
                let mut host_ls = net::lockstep::HostLockstep::new(transport, n, true);
                host_ls.set_client_identities(&identities);
                self.net_host_ls = Some(host_ls);
            } else {
                self.net_host = Some(hs); // 尚未收齐 client，继续等
            }
        }
    }

    /// 把整场对抗（Finished）退回主菜单：放弃当前网络连接，重建为 MainMenu 的训练场占位世界/meta，并清空所有运行状态。
    /// `keep_rejoin`：是否**保留归队会话**并可回主菜单重新加入。
    /// - `true`（我离开本局/迁移失败/归队超时）→ 保留磁盘会话 + 回填主菜单提示；
    /// - `false`（对局结束/干净退出房间）→ 清会话与提示。
    #[cfg_attr(not(feature = "steam"), allow(unused_variables))]
    fn reset_to_main_menu(&mut self, keep_rejoin: bool) {
        #[cfg(feature = "unified-ffa")]
        {
            if self.unified.is_some() {
                if !keep_rejoin {
                    self.discard_unified_checkpoint();
                }
                self.unified_away = if keep_rejoin { self.remember_unified_return() } else { None };
            }
            self.unified = None;
            self.unified_gate = Default::default();
        }
        #[cfg(feature = "steam")]
        {
            self.discard_room_cfg();
            self.room_rules = Default::default();
            self.lobby_chat = Default::default();
            self.steam_replay_chat_advertised = false;
        }
        #[cfg(feature = "steam")]
        self.end_partial_steam_replay("returned to main menu");
        // 主菜单与 Solo 共用同一份训练场世界/配置（金币 9999 / 轮数不终局）。
        let (w, m) = solo_world_and_meta_with_settings(self.local_settings.training_bots, &self.local_settings);
        self.world = w;
        self.meta = m;
        self.reseed_presentation();
        // 开局不带默认技能：玩家从零在配置界面选。
        self.app = AppState::MainMenu;
        // 退出菜单一并收起。
        self.escape_menu = false;
        self.escape_menu_selection = 0;
        self.escape_menu_confirm = None;
        // 放弃联网连接（UDP socket / 握手 / 帧同步关闭）。
        self.net_link = None;
        self.lan_my_index = PLAYER_ID as u8;
        self.net_host = None;
        self.net_host_ls = None;
        self.net_cfg = NetCfgSync::Idle;
        // 放弃 Steam 会话（P2P 连接 / lockstep / 房间状态），回主菜单后重建。
        #[cfg(feature = "steam")]
        {
            // 先清 Rich Presence：会话还活着（lockstep 仍持有 transport）时才写得到，
            // 一旦下面把 lockstep 丢掉，Steam Client 就没了，好友会一直看到「加入游戏」。
            self.steam_clear_presence();
            // Keep the departing lobby ID for both LeaveLobby and rejoin history.
            let departing_lobby = self.steam_lobby_id.take();
            // 退出对局时也离开 Steam 大厅，避免后端仍占席位（幽灵成员，要等平台超时才消失）。
            // 房间阶段的 Q 走 steam_leave_room 已 leave；此处覆盖「Esc/Q 直接退对局」的路径。
            // 重复 leave 为 no-op（Steam 对未在房内的 leave 调用安全）。
            if let Some(lid) = departing_lobby {
                let lobby = net_steam::steamworks::LobbyId::from_raw(lid);
                if let Some(host) = self.steam_host_ls.as_ref() {
                    host.transport_ref().matchmaking().leave_lobby(lobby);
                } else if let Some(cli) = self.steam_cli_ls.as_ref() {
                    cli.transport_ref().matchmaking().leave_lobby(lobby);
                }
            }
            // E2：把 transport **收回**到 `steam_sess`（复用同一个 `steamworks::Client`），
            // 不再“丢弃 lockstep → Client 最后一个引用消失 → SteamAPI_Shutdown；回菜单再 SteamAPI_Init”。
            // 理由：关机/重开会在 SDK 内部报断言（真机：`interfacemap.cpp … PostConnectionStateMsg … failed`）
            // 并导致回调句柄/头像/排行榜句柄状态重建；复用则一切延续（队列/回调已在 transport 里）。
            // 失败回退：若取不到 lockstep（异常路径），仍走旧行为（丢弃 → 回菜单后可再 init）。
            let reclaimed = if let Some(h) = self.steam_host_ls.take() {
                Some(h.into_transport())
            } else {
                self.steam_cli_ls.take().map(|c| c.into_transport())
            };
            if let Some(t) = reclaimed {
                if self.steam_sess.is_none() {
                    self.steam_sess = Some(net_steam::session::SteamSession::adopt(t));
                    // 会话仍在：回菜单后**不要**再 init（`steam_ensure_session` 看到 Some 就会跳过）。
                    self.steam_session_tried = true;
                    eprintln!("[steam-sess] adopt transport back into session (no SteamAPI shutdown/init)");
                }
            }
            self.steam_host_ls = None;
            self.steam_cli_ls = None;
            self.steam_in_lobby = false;
            self.steam_active = false;
            self.steam_local_ready = false;
            self.clear_room_ready_view();
            self.steam_roster = Vec::new();
            self.steam_room_lock = Default::default();
            self.steam_lobby_menu = false;
            self.steam_lobby_create = false;
            self.steam_lobby_list = false;
            self.steam_lobby_pending = None;
            self.steam_lobby_pending_since = None;
            self.steam_room_clock = Default::default();
            self.steam_rejoin_probe = Default::default();
            self.steam_search = steam::RoomSearch::Idle;
            self.steam_list_lobbies = Vec::new();
            self.steam_list_all.clear();
            self.steam_join_lobby_id = None;
            self.steam_cli_stale_ticks = 0;
            self.steam_last_host_pkt_at = 0.0;
            self.steam_last_online_bcast_at = 0.0;
            self.steam_participants = Vec::new();
            self.steam_online = Vec::new();
            self.steam_migrating = false;
            self.steam_migrate_ticks = 0;
            self.steam_new_host_id = 0;
            self.steam_migration_origin = None;
            self.steam_host_broadcasting_takeover = false;
            // 邀请面板/好友列表状态复位（presence 已在本块开头清掉）。
            self.steam_friend_list = false;
            self.steam_friends = Vec::new();
            self.steam_friend_selection = 0;
            self.steam_friend_hint = String::new();
            // ping/头像缓存（换房间就不该复用上一房的成员数据）。
            self.steam_pings = Vec::new();
            self.steam_avatars = Vec::new();
            self.steam_net_ticks = 0;
            self.steam_pause_logged = false;
            self.steam_cfg_wait_since = 0.0;
            self.steam_played_with = Vec::new();
            // 本场战绩上报标记/提示条复位（下一场重新上报）。
            self.steam_stats_attempt = Default::default();
            self.steam_stats_snapshot = None;
            self.steam_toast = (String::new(), 0.0);
            // R7：清除暂停 UI 状态。
            self.pause_confirm = false;
            self.pause_pending = None;
            self.pause_toast = (String::new(), 0.0);
            // R5c：归队会话按离开性质处理（保留 = 可回主菜单重新加入）。
            self.steam_rejoin_target = None;
            self.steam_rejoin_handshaking = false;
            self.steam_rejoin_ticks = 0;
            #[cfg(feature = "steam")]
            {
                self.steam_rejoin_started_at = 0.0;
            }
            // H1/H2：历史记录——离场/回菜单**保留**（不删）；只有“对局正常结束”（`keep_rejoin=false`）才把当前局标 ended。
            if !keep_rejoin {
                if let Some(lid) = departing_lobby {
                    rejoin::mark_ended(&rejoin::default_path(), lid);
                }
            }
            self.refresh_rejoin_prompt();
            // 进房时 `steam_sess` 会被消费掉（传输归 lockstep），回到主菜单后可再初始化一次
            // （否则好友邀请与房间列表在主菜单上会永久失效）。
            self.steam_session_tried = false;
        }
        // 清空运行状态。
        self.pre_game_config = false; // 主菜单不进入开局配置；选了模式后再进。
        self.conn_dropped = false;
        self.desync_detected = false;
        self.reconnect_attempting = false;
        self.host_frame_count = 0;
        self.pre_game_timer = PRE_GAME_TIMEOUT_SECS;
        self.learn_tree_key = game_core::skill::CastKey::ALL.first().copied();
        self.bot_targets = Vec::new();
        self.bot_rngs = Vec::new();
        self.bot_retarget = Vec::new();
        self.bot_cast_wait.clear();
        // A new match can reuse both the same slot and shop round one.
        self.learn_hitboxes.clear();
        self.shop_trade_frame = None;
        self.clear_match_transient_input();
        self.accumulator = 0.0;
    }

    /// 「邀请好友」面板的输入（房间界面按 I 展开，非模态——房间网络逻辑每帧照常跑）：
    /// ↑/↓ 选择、**回车 邀请选中好友**、A 打开 Steam 邀请窗口（可勾多位）、R 刷新、I/Q 收起面板。
    #[cfg(feature = "steam")]
    fn steam_friend_list_update(&mut self, ctx: &Context) {
        use ggez::input::keyboard::Key;
        use winit::keyboard::NamedKey;
        let just = |k: char| ctx.keyboard.is_logical_key_just_pressed(&Key::Character(k.to_string().into()));
        let just_named = |n: NamedKey| ctx.keyboard.is_logical_key_just_pressed(&Key::Named(n));
        // 收起面板（I 或 Q；Q 第一次只收起面板，再按才退出房间）。
        if just('i') || just('I') || just('q') || just('Q') {
            self.steam_friend_list = false;
            return;
        }
        if just('r') || just('R') {
            self.steam_refresh_friends();
            self.steam_friend_hint = "已刷新好友列表".to_string();
            return;
        }
        if just('a') || just('A') {
            match self.steam_lobby_id {
                Some(lid) => {
                    if let Some(t) = self.steam_transport() {
                        net_steam::session::open_invite_dialog(t, lid);
                        self.steam_friend_hint = "已打开 Steam 邀请窗口（可勾选多位好友）".to_string();
                    }
                }
                None => self.steam_friend_hint = "尚未在房间里，无法邀请".to_string(),
            }
            return;
        }
        let n = self.steam_friends.len();
        if n == 0 {
            return;
        }
        if just_named(NamedKey::ArrowDown) {
            self.steam_friend_selection = (self.steam_friend_selection + 1) % n;
        } else if just_named(NamedKey::ArrowUp) {
            self.steam_friend_selection = (self.steam_friend_selection + n - 1) % n;
        }
        if just_named(NamedKey::Enter) || just('\r') {
            let sel = self.steam_friends[self.steam_friend_selection].clone();
            if sel.in_lobby {
                self.steam_friend_hint = i18n::tf("{name} 已经在房间里了", &[("name", sel.name.clone())]);
                return;
            }
            match self.steam_lobby_id {
                Some(lid) => {
                    if let Some(t) = self.steam_transport() {
                        net_steam::session::invite_friend(t, lid, sel.id);
                        self.steam_friend_hint = i18n::tf(
                            "已邀请 {name}{note}",
                            &[
                                ("name", sel.name.clone()),
                                ("note", if sel.online { String::new() } else { i18n::t("（离线，邀请会等到其上线）").to_string() }),
                            ],
                        );
                    }
                }
                None => self.steam_friend_hint = "尚未在房间里，无法邀请".to_string(),
            }
        }
    }

    #[cfg(feature = "steam")]
    fn load_rejoin_prompt(
        window: local_settings::RejoinWindow,
    ) -> (Option<rejoin::RejoinSession>, Option<String>) {
        let (session, incompatible) = rejoin::select_for_menu(
            rejoin::load_all(&rejoin::default_path()),
            unix_now(),
            window.secs(),
            net_steam::session::MATCH_VALUE,
        );
        let note = incompatible.map(|version| i18n::tf(
            "上一局版本不同（v{old}≠v{now}），无法连回",
            &[("old", version.to_string()), ("now", game_core::PROTOCOL_VERSION.to_string())],
        ));
        (session, note)
    }

    #[cfg(feature = "steam")]
    fn refresh_rejoin_prompt(&mut self) {
        #[cfg(feature = "unified-ffa")]
        if let Some(ticket) = &self.unified_away {
            if ticket.history.is_fresh(unix_now(), self.local_settings.rejoin_window.secs()) {
                self.steam_rejoin_prompt = Some(ticket.history.clone());
                self.steam_rejoin_note = None;
                return;
            }
            self.unified_away = None;
        }
        (self.steam_rejoin_prompt, self.steam_rejoin_note) =
            Self::load_rejoin_prompt(self.local_settings.rejoin_window);
    }

    /// H4：归队探活——**直接向 Steam 重取该大厅数据**（`RequestLobbyData` → `LobbyDataUpdate`），
    /// 以 `success` + `matchkey` 元数据判断“局还在不在”。**不依赖大厅列表搜索**
    /// （满员/不可加入的房间不出现在列表里，会漏判）。
    /// `success=false` 或 matchkey 不符 → 标 ended 并撤下提示；等待超时/网络失败 → 保守保留。节流 ~10s。
    /// 归队/入房诊断：读大厅名额、房主、本端是否仍在名单里。
    /// `lobby_member_count`/`lobby_members` 只在**本端属于该厅**时才有内容（否则 0/空）——
    /// 所以 `i_am_member=true` 就是“幽灵成员”（退房未被 Steam 后端释放）的直接证据。
    #[cfg(feature = "steam")]
    fn steam_lobby_membership_note(&self, lobby_id: u64) -> String {
        let Some(t) = self.steam_transport() else {
            return "（无 Steam 传输）".to_string();
        };
        let mm = t.matchmaking();
        let lobby = net_steam::steamworks::LobbyId::from_raw(lobby_id);
        let me = t.steam_id();
        let n = mm.lobby_member_count(lobby);
        let limit = mm.lobby_member_limit(lobby).unwrap_or(0);
        let owner = mm.lobby_owner(lobby).raw();
        let i_am_member = mm.lobby_members(lobby).iter().any(|s| s.raw() == me);
        format!("members={n} limit={limit} owner={owner} i_am_member={i_am_member}")
    }

    #[cfg(feature = "steam")]
    fn steam_rejoin_probe_tick(&mut self, now: std::time::Duration) {
        use steam::room_time::Probe;
        let target = self.steam_rejoin_prompt.as_ref().map(|rj| rj.lobby_id);
        let updates = self.steam_sess.as_ref()
            .map(|s| s.take_lobby_data_updates()).unwrap_or_default();
        let (lid, ok) = match self.steam_rejoin_probe.poll(now, target, &updates) {
            Probe::Idle => return,
            Probe::Query(id) => {
                if self.steam_transport().is_some_and(|t| t.servers_online() && t.request_lobby_data(id)) {
                    eprintln!("[steam-rejoin] H4 探活：RequestLobbyData(lobby={id}) ...");
                } else {
                    self.steam_rejoin_probe.cooldown(now);
                }
                return;
            }
            Probe::TimedOut => {
                eprintln!("[steam-rejoin] H4 探活：等待应答超时 → 保守保留提示（不判已结束）");
                return;
            }
            Probe::Reply(lid, ok) => (lid, ok),
        };
        let alive = ok
            && self
                .steam_transport()
                .and_then(|t| {
                    t.matchmaking().lobby_data(
                        net_steam::steamworks::LobbyId::from_raw(lid),
                        net_steam::session::MATCH_KEY,
                    )
                })
                .as_deref()
                == Some(net_steam::session::MATCH_VALUE);
        if alive {
            let note = self.steam_lobby_membership_note(lid);
            eprintln!("[steam-rejoin] H4 探活：大厅 {lid} 仍在（success + matchkey 匹配） {note}");
        } else {
            eprintln!(
                "[steam-rejoin] H4 探活：大厅 {lid} 已不存在/不匹配（success={ok}）→ 标已结束"
            );
            rejoin::mark_ended(&rejoin::default_path(), lid);
            #[cfg(feature = "unified-ffa")]
            self.forget_unified_return(lid);
            self.refresh_rejoin_prompt();
        }
    }

    /// 从 matchmaking 读 `lobby_members` → `LobbyPlayerTable`（host=槽0，其余按 SteamID 升序）保持槽位与 lockstep 一致。
    #[cfg(feature = "steam")]
    fn steam_refresh_roster(&mut self) {
        let Some(lid) = self.steam_lobby_id else { return; };
        // host **或 client** 都要刷新：client 以前只在进房那一刻取一次名单快照，
        // 之后有人加入/离开都看不到（实测“host/client2 见 3 人、先到的 client1 只见 2 人”）。
        // client 取**房主**的 SteamID 用于定槽位（host=槽 0）。
        let (t, host_id) = if let Some(ls) = self.steam_host_ls.as_ref() {
            (ls.transport_ref(), ls.transport_ref().steam_id())
        } else if let Some(cli) = self.steam_cli_ls.as_ref() {
            let hid = match cli.host_peer() {
                net::transport::Peer::Steam { id, .. } => id,
                _ => 0,
            };
            (cli.transport_ref(), hid)
        } else {
            return;
        };
        let mm = t.matchmaking();
        let lobby = net_steam::steamworks::LobbyId::from_raw(lid);
        self.steam_room_lock.inherit(mm.lobby_data(lobby, steam::WAITING_LOCK_KEY).as_deref());
        let members = net_steam::session::lobby_member_ids(t, lid);
        let Some(table) = steam::room_edit::waiting_table(host_id, self.steam_my_id, members) else { return };
        self.steam_install_room_roster(&table);
    }

    #[cfg(feature = "steam")]
    fn steam_install_room_roster(&mut self, table: &net_steam::lobby::LobbyPlayerTable) {
        let Some(t) = self.steam_transport() else { return };
        let fr = t.friends();
        let mut roster = Vec::with_capacity(table.total_players());
        for (slot, id) in table.identities_in_order() {
            let name = fr.get_friend(net_steam::steamworks::SteamId::from_raw(id.0)).name();
            roster.push((slot, name, id.0));
        }
        // 仅当成员集合变化时更新（避免每帧重建 + 日志）；并检测“有玩家离开”给 host 提示。
        let changed = roster.len() != self.steam_roster.len()
            || roster.iter().zip(self.steam_roster.iter()).any(|(a, b)| a != b);
        let new_len = roster.len();
        let prev_len = self.steam_last_roster_len;
        self.steam_last_roster_len = new_len;
        if changed {
            if prev_len > new_len && prev_len > 1 {
                eprintln!("[steam-roster] a player left the room (members {prev_len} -> {new_len}), waiting");
            } else {
                eprintln!("[steam-roster] roster updated: {new_len} member(s)");
            }
            self.steam_roster = roster;
            // ⚠ 槽位会随成员加入而**变**（表 = host 槽0 + 其余按 SteamID 升序）——后加入者 SteamID 更小时，
            // 已在房玩家的槽位被挤后。各端必须在 roster 变化时**重算本端世界索引**，否则两名 client 会撞同一
            // index（都当自己是 slot1）→ host 只收到一个的 RoomState → 卡在准备界面。
            let my_slot = self
                .steam_roster
                .iter()
                .find(|(_, _, id)| *id == self.steam_my_id)
                .map(|(s, _, _)| *s);
            if let Some(slot) = my_slot {
                if slot != self.steam_my_index {
                    eprintln!("[steam-roster] my slot {} -> {}", self.steam_my_index, slot);
                    self.steam_my_index = slot;
                    // 上行 `RoomState` 用的是 **lockstep 的**`my_index`，必须一并更新（否则仍发旧 index）。
                    if let Some(cli) = self.steam_cli_ls.as_mut() {
                        cli.set_my_index(slot);
                    }
                }
            }
        }
        if self.steam_in_lobby {
            refresh_provisional_slots(&self.steam_roster, &mut self.steam_participants, &mut self.steam_online);
        }
        // host：同步刷新 lockstep 的 client 身份表（late-join 端此前会缺 id → participant_ids 产出 0）。
        if self.steam_host_ls.is_some() {
            let ids: Vec<Option<u64>> = self.steam_roster.iter().skip(1).map(|(_, _, id)| Some(*id)).collect();
            if let Some(h) = self.steam_host_ls.as_mut() {
                h.set_client_identities(&ids);
            }
        }
    }

    /// 退出房间：`leave_lobby`（让 Steam 后端不再占席）+ 清理会话回到主菜单。
    #[cfg(feature = "steam")]
    fn steam_leave_room(&mut self) {
        if let Some(lid) = self.steam_lobby_id {
            let lobby = net_steam::steamworks::LobbyId::from_raw(lid);
            if let Some(host) = self.steam_host_ls.as_ref() {
                host.transport_ref().matchmaking().leave_lobby(lobby);
            } else if let Some(cli) = self.steam_cli_ls.as_ref() {
                cli.transport_ref().matchmaking().leave_lobby(lobby);
            }
        }
        eprintln!("[steam] leave room -> main menu");
        self.steam_lobby_id = None;
        self.lobby_chat = Default::default();
        self.steam_room_lock = Default::default();
        // H1：退房**不再清除**归队历史（保留历史，可随时再连回）；仅“对局正常结束”标 ended。
        self.reset_to_main_menu(true);
    }

    /// S3：本端与 Steam 服务器是否在线（用于“自己掉线”判定）；无 transport 时按在线处理（保守）。
    #[cfg(feature = "steam")]
    fn steam_servers_online(&self) -> bool {
        self.steam_host_ls
            .as_ref()
            .map(|h| h.transport_ref().servers_online())
            .or_else(|| self.steam_cli_ls.as_ref().map(|c| c.transport_ref().servers_online()))
            .unwrap_or(true)
    }

    /// S6：按**权威参与顺序**（`steam_participants`）重建头像/名单（`steam_roster`）。
    /// 用于归队/接管/配置同步后：`LobbyPlayerTable` 槽位与世界索引可能不一致，而头像按 `slot == player.id` 取 →
    /// 必须用参与顺序对齐，否则角色头像会丢失（真机：Y 归队后无头像）。
    #[cfg(feature = "steam")]
    fn steam_rebuild_roster(&mut self, t: &net_steam::SteamTransport) {
        if self.steam_participants.is_empty() {
            return;
        }
        let fr = t.friends();
        let mut roster = Vec::with_capacity(self.steam_participants.len());
        for (i, id) in self.steam_participants.iter().enumerate() {
            let name = fr
                .get_friend(net_steam::steamworks::SteamId::from_raw(*id))
                .name();
            roster.push((i as u8, name, *id));
        }
        if self.net_diag {
            eprintln!(
                "[netdiag] S6 rebuild roster from participants: {:?}",
                roster.iter().map(|(s, _, id)| (*s, *id)).collect::<Vec<_>>()
            );
        }
        self.steam_roster = roster;
    }

    /// S5：重连后刷新大厅状态（`RequestLobbyData`）——重连回调置位时刷**一次**。
    /// 补上离线期间错过的成员/owner 推送（否则本端可能停滞在陈旧的 owner，如“旧 host 自以为仍是 owner”）。
    #[cfg(feature = "steam")]
    fn steam_lobby_refresh_tick(&mut self) {
        let Some(lid) = self.steam_lobby_id else { return };
        let req = self
            .steam_host_ls
            .as_ref()
            .map(|h| h.transport_ref())
            .or_else(|| self.steam_cli_ls.as_ref().map(|c| c.transport_ref()))
            .map(|t| t.take_lobby_refresh_request())
            .unwrap_or(false);
        if !req {
            return;
        }
        eprintln!("[steam] Steam 重连 → 刷新大厅状态 RequestLobbyData(lobby={lid})");
        if let Some(t) = self
            .steam_host_ls
            .as_ref()
            .map(|h| h.transport_ref())
            .or_else(|| self.steam_cli_ls.as_ref().map(|c| c.transport_ref()))
        {
            let _ = t.request_lobby_data(lid);
        }
    }

    /// S4：学习期是否应冻结操作和倒计时（包括 R7e 手动暂停）。
    /// true = 迁移中 / 归队握手中 / 本端与 Steam 断开（这些情况下不能把学习倒计时跑完，
    /// 否则会在还没等到 Steam 移交 owner 时就数到 0、滑进 `ClientWait` 卡死）。
    #[cfg(feature = "steam")]
    fn steam_learning_paused(&self) -> bool {
        self.steam_migrating
            || self.steam_rejoin_handshaking
            || !self.steam_servers_online()
            || self.steam_paused_now() // R7e：手动/仲裁暂停也冻结学习倒计时
    }

    /// During a room stall only Steam can select a replacement. If the same owner
    /// is still in the room, keep dispatching without consuming the resume packet.
    #[cfg(feature = "steam")]
    fn steam_lobby_check_owner(&mut self, waited: f64) -> bool {
        if !self.steam_servers_online() {
            return false;
        }
        let Some(lid) = self.steam_lobby_id else { return false };
        let Some(t) = self.steam_cli_ls.as_ref().map(|c| c.transport_ref()) else {
            return false;
        };
        let owner = net_steam::session::lobby_owner(t, lid);
        if owner == 0 {
            return false;
        }
        // owner 必须已经是个“仍在成员表里的在线成员”（否则仍是旧 host / 无效）。
        let members = net_steam::session::lobby_member_ids(t, lid);
        let Some(table) = steam::room_edit::waiting_table(owner, self.steam_my_id, members) else {
            return false;
        };
        let my_host_id = match self.steam_cli_ls.as_ref().map(|c| c.host_peer()) {
            Some(net::transport::Peer::Steam { id, .. }) => id,
            _ => 0,
        };
        // A late frame from the previous host must go through opening validation
        // before retarget_host / into_transport can discard its evidence.
        let mut buf = [0u8; 256 * 1024];
        let Some(cli) = self.steam_cli_ls.as_mut() else { return false };
        let Ok(resumed) = cli.poll_room_activity(&mut buf) else { return false };
        if owner == my_host_id {
            if resumed {
                eprintln!("[steam-client] lobby heartbeat resumed from owner={owner} after {waited:.3}s");
            }
            return resumed;
        }
        #[cfg(feature = "unified-ffa")]
        if cli.pending_len() > 0 {
            return true;
        }
        // 保留自己的准备选择和 Steam 等待室锁，撤销旧房主的开局倒计时。
        #[cfg(feature = "unified-ffa")]
        if self.steam_was_all_ready || self.steam_manual_ms > 0 {
            self.unified_gate.cancelled = true;
        }
        self.clear_room_ready_view();
        if owner == self.steam_my_id {
            return self.steam_lobby_become_host(waited, &table);
        }
        // 移交给别的成员 → 重定向到新 owner。
        if let Some(cli) = self.steam_cli_ls.as_mut() {
            cli.retarget_host(net::transport::Peer::Steam { id: owner, conn: None });
        }
        self.steam_install_room_roster(&table);
        eprintln!("[steam-client] A: Steam 已移交 owner={owner} → 重定向到新 host（等待 {waited:.1}s；旧host={my_host_id}）");
        true
    }

    /// A：在大厅阶段从 client 切换为 host（Steam 把 owner 移交给了我）。
    #[cfg(feature = "steam")]
    fn steam_lobby_become_host(&mut self, waited: f64, table: &net_steam::lobby::LobbyPlayerTable) -> bool {
        let Some(id) = self.steam_lobby_id else { return false };
        // 切换后只读本机配置，必须在此之前收下迟到的规则。
        self.steam_sync_room_rules();
        let Some(cli) = self.steam_cli_ls.take() else { return false };
        self.steam_inherit_waiting_room(cli.into_transport(), id, table);
        eprintln!("[steam-client] A: Steam 已把 owner 移交给我 → 接管大厅 host（等待 {waited:.1}s）");
        true
    }

    /// 入房时已是 owner 和进入等待室后接管走同一路径。不能按新建房间发布本机偏好。
    #[cfg(feature = "steam")]
    fn steam_inherit_waiting_room(
        &mut self,
        transport: net_steam::SteamTransport,
        id: u64,
        table: &net_steam::lobby::LobbyPlayerTable,
    ) -> usize {
        steam::room_edit::read_room_meta(&mut self.room_meta, &transport, id);
        let lobby = net_steam::steamworks::LobbyId::from_raw(id);
        let value = transport.matchmaking().lobby_data(lobby, steam::WAITING_LOCK_KEY);
        self.steam_room_lock.inherit(value.as_deref());
        eprintln!("[steam-room] inherited waiting lock={} lobby={id}", self.steam_room_lock.locked);
        // 容量和首份槽位绑定必须使用确认新房主时的同一份名单。显示缓存可能仍含旧房主。
        let n = steam::room_edit::room_capacity(self.room_meta.player_limit, table.total_players());
        self.steam_host_ls = Some(net::lockstep::HostLockstep::new(transport, n, true));
        self.steam_cli_ls = None;
        self.app = AppState::SteamHost { players: n as u8 };
        self.steam_my_index = 0;
        self.steam_install_room_roster(table);
        eprintln!("[steam-room] handoff members={} capacity={n}", table.total_players());
        n
    }

    /// 房主用自己的配置，客户端用当前大厅元数据。迟到的首份规则同样会撤销临时准备。
    #[cfg(feature = "steam")]
    fn steam_sync_room_rules(&mut self) -> bool {
        let now = if self.steam_host_ls.is_some() {
            Some(self.match_cfg.to_meta_string())
        } else {
            // client：直接查大厅元数据的「设置串」键（与 host 共用同一键）。
            self.steam_cli_ls.as_ref().and_then(|cli| {
                let lid = self.steam_lobby_id?;
                cli.transport_ref().matchmaking().lobby_data(
                    net_steam::steamworks::LobbyId::from_raw(lid),
                    net_steam::session::ROOM_SETTINGS_KEY,
                )
            })
        };
        let was_ready = self.steam_local_ready;
        let Some(cfg) = self.room_rules.refresh(now, &mut self.steam_local_ready) else { return false };
        if cfg != self.match_cfg {
            self.match_cfg = cfg;
            self.sync_room_rule_fields();
            self.world.configure_regen(self.match_cfg.base_regen);
            self.world
                .configure_shrink(self.match_cfg.shrink_delay_secs, self.match_cfg.shrink_total_secs);
            self.world.configure_mults(self.match_cfg.damage_mult, self.match_cfg.knockback_mult, self.match_cfg.lava_damage_mult);
            self.world.configure_terrain(self.match_cfg.pillar_mode, self.match_cfg.ice_mode);
            // **客户端也要更新 meta.config**：否则房间面板/对局信息读的是旧快照，
            // 表现为"客户端看不到房主的设置"（房主那边 publish 时会整份替换）。
            self.meta.config = self.match_cfg.clone();
            eprintln!(
                "[cfg] 已应用 host 设置：{} 轮 · 初始金 {} · 每轮金 {} · 模式 {}",
                self.match_cfg.total_rounds,
                self.match_cfg.starting_gold,
                self.match_cfg.gold_per_round,
                game_core::meta::MatchState::mode_name(self.match_cfg.game_mode)
            );
        }
        if was_ready {
            eprintln!("[cfg] 房间设置已变更 → 取消本端准备");
        }
        true
    }

    /// Steam 房间/就绪阶段（每帧）：client 每帧上行「就绪+在场」合包；host poll 收各端、全员就绪倒数计时进配置。
    #[cfg(feature = "steam")]
    fn steam_lobby_update(&mut self, ctx: &Context, dt: f64) -> GameResult {
        use ggez::input::mouse::MouseButton;
        let room_now = ctx.time.time_since_start();
        // Never turn a single slow frame into four missed membership observations.
        let online = self.steam_servers_online();
        if self.steam_room_clock.removed(room_now, || {
            let Some(lid) = self.steam_lobby_id.filter(|_| online) else { return false };
            self.steam_host_ls.as_ref().map(|h| h.transport_ref())
                .or_else(|| self.steam_cli_ls.as_ref().map(|c| c.transport_ref()))
                .is_some_and(|t| !net_steam::session::lobby_member_ids(t, lid).contains(&self.steam_my_id))
        }) {
            eprintln!("[steam-lobby] 已被移出大厅（成员表无自己）→ 回主菜单（保留会话）");
            self.reset_to_main_menu(true);
            self.menu_hint = i18n::t("你已被移出房间，已返回主菜单").to_string();
            self.accumulator = 0.0;
            return Ok(());
        }
        // 「邀请好友」面板展开时由面板优先吃键（I/Q 收起、↑↓ 选择、回车 邀请、A 开 Steam 邀请窗口、R 刷新）。
        // 面板是**非模态**的：下面房间的网络逻辑（上行/广播/倒计时）照常每帧跑，
        // 否则 host 打开面板挑人时 client 会因收不到 host 心跳而判定「host 已离开」自动退房。
        let chat_used = self.room_chat_update(ctx);
        let panel_open = self.steam_friend_list;
        // I：展开/收起「邀请好友」面板（展开时拉一次好友列表）。
        let i_pressed = self.char_just(ctx, "i");
        if !chat_used && i_pressed && !panel_open && !self.room_cfg_edit {
            self.steam_friend_list = true;
            self.steam_friend_hint = String::new();
            self.steam_refresh_friends();
            eprintln!("[steam-invite] friend list opened ({} friends)", self.steam_friends.len());
            self.accumulator = 0.0;
            return Ok(());
        }
        if panel_open {
            self.steam_friend_list_update(ctx);
        }
        // 房间阶段只用 [U] 就绪/取消就绪；不再用 o/空格（避免 o 多重语义、避免与“配置确认”混淆）。
        let ready_pressed = self.char_just(ctx, "u");
        // Q：退出房间（leave_lobby + 回主菜单）。面板展开时 Q 只收起面板（由面板处理），避免误退出。
        let q_pressed = self.char_just(ctx, "q");
        if !chat_used && q_pressed && !panel_open && !self.room_cfg_edit {
            // LeaveLobby may reach the host after frame zero. Revoke our own
            // seat's ready vote on the existing P2P path while it is still bound.
            // A committed opening keeps its slots and handles Leave as usual.
            if let Some(cli) = self.steam_cli_ls.as_mut() {
                if let Err(e) = cli.send_leave(self.steam_my_id) {
                    eprintln!("[steam-client] waiting-room leave send failed: {e:?}");
                }
            }
            self.steam_leave_room();
            self.accumulator = 0.0;
            return Ok(());
        }
        // `E` **已退休**：房间名/备注并入设置编辑器的 `[A]房间` 分组（按 `O` 打开）。
        // 这里不再读取 `E`，该键在本界面为空闲。
        // 满员看本地倒计时，不满员客户端使用房主广播的 manual_ms。
        // 锁定只拦本地操作，房主因人员变动撤销开局仍然生效。
        let locked = self.room_countdown_locked();
        // 锁房：`L`（就绪界面没有文本框，不会与输入冲突；原在房间信息界面，因抢键而搬来）。
        if self.steam_host_ls.is_some()
            && !self.room_cfg_edit
            && !panel_open
            && !chat_used
            && self.char_just(ctx, "l")
        {
            if let Some(lid) = self.steam_lobby_id {
                if let Some(ls) = self.steam_host_ls.as_ref() {
                    let mm = ls.transport_ref().matchmaking();
                    let lobby = net_steam::steamworks::LobbyId::from_raw(lid);
                    if let Some(value) = self.steam_room_lock.toggle(|allow| mm.set_lobby_joinable(lobby, allow)) {
                        if !mm.set_lobby_data(lobby, steam::WAITING_LOCK_KEY, value) {
                            eprintln!("[steam-room] failed to publish waiting lock lobby={lid}");
                        }
                        eprintln!("[steam-room] 房间锁 -> {}", if self.steam_room_lock.locked { "已锁定" } else { "可加入" });
                    } else {
                        self.steam_toast = (i18n::t("无法更改等待室锁定状态").to_string(), room_now.as_secs_f64() + 4.0);
                        eprintln!("[steam-room] failed to change lock lobby={lid}");
                    }
                }
            }
        }

        // O 或顶部徽章打开面板。查看时不撤销准备，锁定期间房主也只可查看。
        let badge_clicked = !self.room_cfg_edit
            && ctx.mouse.button_just_pressed(MouseButton::Left)
            && {
                let (sw, sh) = ui::view_size(ctx);
                let badge_rect = graphics::Rect::new(sw / 2.0 - 260.0, sh * 0.075 - 10.0, 520.0, 32.0);
                badge_rect.contains(ui::mouse_design(ctx))
            };
        let o_pressed = badge_clicked || self.char_just(ctx, "o");
        // 房主可改、客户端可看（只读）——只要能确定在当前房间里就允许打开。
        // 好友面板展开时不响应（面板优先吃键；见 ROOM_UI_REVIEW.md P7）。
        if !chat_used && o_pressed && !panel_open && (self.steam_host_ls.is_some() || self.steam_cli_ls.is_some()) {
            if self.room_cfg_edit {
                self.save_room_cfg();
            } else {
                let editable = self.editable_lobby();
                self.room_edits.open(editable, &self.match_cfg, &self.room_meta);
                self.room_cfg_edit = true;
                self.room_cfg_hint.clear();
                self.room_cfg_create_mode = false;
                if editable.is_some() && self.steam_local_ready {
                    self.steam_local_ready = false;
                    eprintln!("[cfg] 房主打开设置 → 自动取消本端准备");
                }
            }
        }
        if self.room_cfg_edit && !o_pressed {
            self.room_cfg_editor_input(ctx);
            // 注意：**不能**在此提前 return —— 下面的网络上行/心跳每帧都要跑，
            // 否则房主打开编辑器时其余端会因收不到心跳而判定「房主已离开」。
        }

        // client：每帧从大厅元数据回读房名/备注/人数上限，供只读设置编辑器（`O`）显示房主设置。
        self.steam_sync_room_meta();

        // 同一帧的 U / 点击 / 回车针对上一屏，不能把“取消准备”翻转为同意刚收到的新规则。
        let rules_changed = self.steam_sync_room_rules();
        let can_confirm = !rules_changed && !chat_used && !panel_open && !self.room_cfg_edit;

        // 鼠标点击主操作按钮：等效键盘 U（就绪/取消）或房主回车（开始倒计时）。
        let mut manual_click = false;
        let mut ready_click = false;
        if can_confirm {
            let (sw, sh) = ui::view_size(ctx);
            let cx = sw / 2.0;
            let (_, rnote) = self.steam_current_room_info();
            let flow_y = if rnote.is_empty() { sh * 0.18 + 66.0 } else { sh * 0.18 + 92.0 };
            let by = flow_y + 48.0;
            let btn_rect = graphics::Rect::new(cx - 280.0, by - 24.0, 560.0, 48.0);
            let host_start_action = self.steam_host_ls.is_some() && self.steam_manual_start_pending && !self.steam_manual_countdown;
            if ctx.mouse.button_just_pressed(MouseButton::Left) && btn_rect.contains(ui::mouse_design(ctx)) {
                manual_click = host_start_action;
                ready_click = !host_start_action;
            }
        }
        // 同一帧只切换一次，鼠标取消也要在这一帧继续发送准备状态。
        if can_confirm && (ready_pressed || ready_click) && !locked {
            self.steam_local_ready = !self.steam_local_ready;
            if !self.steam_local_ready {
                self.steam_was_all_ready = false;
                self.steam_countdown = 0.0;
            }
            let source = if ready_click { " (mouse click)" } else { "" };
            eprintln!("[steam-lobby] local ready = {}{source}", self.steam_local_ready);
        } else if !chat_used && ready_pressed && locked {
            eprintln!("[steam-lobby] ignoring ready-cancel during locked countdown");
        }
        let mut entered_config = false;
        if let Some(cli) = self.steam_cli_ls.as_mut() {
            #[cfg(feature = "unified-ffa")]
            let was_counting = self.steam_was_all_ready || self.steam_manual_ms > 0;
            // client：房间阶段用「就绪+在场+配好」合包持续上行（`RoomState`），走已证实可靠的输入在场通道。
            // 房间阶段 build_done 恒为 false（进配置后才置 true）。
            #[cfg(feature = "unified-ffa")]
            let room_res = cli.send_room_ready(self.steam_local_ready, self.room_rules.applied());
            #[cfg(not(feature = "unified-ffa"))]
            let room_res = cli.send_room_state(self.steam_local_ready, false,
                &game_core::netcode::encode_player_input(&PlayerInput::default()));
            if let Err(e) = room_res {
                if self.steam_last_sent_ready.is_none() {
                    eprintln!("[steam-client] send_room_state failed: {e:?}");
                    self.steam_last_sent_ready = Some(self.steam_local_ready);
                }
            } else if self.steam_last_sent_ready != Some(self.steam_local_ready) {
                eprintln!("[steam-client] sent room_state ready={} to host", self.steam_local_ready);
                self.steam_last_sent_ready = Some(self.steam_local_ready);
            }
            // host 离开检测：每帧先累计“沉默”帧数；收不到 host 广播（RosterReady 心跳）累计，收到即清零。
            // 单次排空读 host 房间入包：StartConfig（进配置）与 RosterReady（界面）一次分类，绝不互吞。
            let mut rcv = [0u8; 256 * 1024];
            let mut interrupted = false;
            if let Ok((got_cfg, roster)) = cli.recv_room_inbox(&mut rcv) {
                if got_cfg {
                    eprintln!("[steam-client] host says all ready -> config menu");
                    entered_config = true;
                }
                if let Some((entries, manual_ms)) = roster {
                    interrupted = cli.take_roster_interruption();
                    self.steam_room_clock.heard(room_now);
                    self.steam_roster_ready = entries.clone();
                    // 持久记录 host 广播的手动倒计时剩余毫秒（仅收到新快照时更新，避免没收到包的帧回退闪烁）。
                    self.steam_manual_ms = manual_ms;
                    let roster_cnt = self.world.players.len();
                    // 持久记录：仅在收到新快照时更新；若本帧恰好没收到广播，沿用上次快照，
                    // 避免“按 U 就绪 / 倒计时”在没收到广播的帧回退 false 而闪烁。
                    self.steam_roster_all_ready =
                        entries.len() >= roster_cnt && entries.iter().all(|(_, r)| *r);
                }
            }
            #[cfg(feature = "unified-ffa")]
            if !entered_config && cli.pending_len() > 0 {
                return self.poll_unified_opening(ctx, &mut rcv);
            }
            if !entered_config && self.steam_room_clock.awaiting_opening()
                && self.steam_room_clock.opening_timed_out(room_now)
            {
                eprintln!("[steam-admission] published match without opening lobby={:?}", self.steam_lobby_id);
                self.steam_leave_room();
                self.menu_hint = i18n::t("等待房主开局超时").to_string();
                return Ok(());
            }
            let unified = cfg!(feature = "unified-ffa")
                && self.match_cfg.game_mode == 1 && self.match_cfg.team_count == 1;
            (self.steam_roster_all_ready, self.steam_manual_ms) = steam::room_edit::client_countdown_sources(
                unified, self.steam_local_ready, self.steam_roster_all_ready, self.steam_manual_ms,
            );
            let previous = (self.steam_was_all_ready && !(unified && interrupted)).then_some(self.steam_countdown);
            let remaining = steam::room_edit::client_full_countdown(
                previous, self.steam_roster_all_ready, unified, dt,
            );
            if previous.is_none() && remaining.is_some() {
                eprintln!("[steam-client] all ready -> countdown {STEAM_READY_COUNTDOWN_SECS}");
            }
            self.steam_was_all_ready = remaining.is_some();
            self.steam_all_ready = remaining.is_some();
            self.steam_countdown = remaining.unwrap_or_default();
            #[cfg(feature = "unified-ffa")]
            if unified {
                if remaining.is_some() || self.steam_manual_ms > 0 {
                    self.unified_gate.cancelled = false;
                } else if was_counting {
                    self.unified_gate.cancelled = true;
                }
            }
            if !cfg!(feature = "unified-ffa") && remaining == Some(0.0) {
                eprintln!("[steam-client] ready countdown zero -> config menu (StartConfig fallback)");
                entered_config = true;
            }
        } else if let Some(host) = self.steam_host_ls.as_mut() {
            steam::refresh_takeover_authority(host, self.steam_lobby_id);
            // host：每帧 poll 收客户端（持续在场 + PlayerReady）；要求所有 client 在场 && 全体就绪。
            let mut rcv = [0u8; 256 * 1024];
            #[cfg(feature = "unified-ffa")]
            host.poll_ready_room(&mut rcv, self.room_rules.applied().unwrap_or_default());
            #[cfg(not(feature = "unified-ffa"))]
            host.poll(&mut rcv);
            use winit::keyboard::{Key, NamedKey};
            let confirm = can_confirm
                && (manual_click
                    || ctx.keyboard.is_logical_key_just_pressed(&Key::Named(NamedKey::Enter))
                    || ctx.keyboard.is_logical_key_just_pressed(&Key::Character("\r".into())));
            #[cfg(feature = "unified-ffa")]
            {
                if self.match_cfg.game_mode == 1 && self.match_cfg.team_count == 1 {
                    return self.tick_unified_opening(ctx, dt, self.steam_manual_start_pending && confirm);
                }
                self.unified_gate = Default::default();
            }
            let all_present = host.saw_all_clients(); // 所有 expected client 都已上行过输入（满员在场）
            let all_clients_ready = host.all_clients_ready();
            let present = host.present_clients_count();
            let expected = host.expected_clients();
            let full = present >= expected; // 是否满员
            // 满员 && 全员（含 host）就绪 → 自动倒计时启动（现有）。
            let full_ready = self.steam_local_ready && all_present && all_clients_ready;
            // 不满员但“当前在场的都就绪” → 不自动倒计时，由 host 手动确认开始（人不满开打由 host 拍板）。
            let underfull_ready = !full && self.steam_local_ready && present > 0 && host.ready_clients_count() == present;
            self.steam_manual_start_pending = underfull_ready && !self.steam_manual_countdown;
            // 每帧广播就绪状态快照，让各端都能看到所有成员的就绪状态（多人一致界面）。
            let manual_ms = if self.steam_manual_countdown {
                (self.steam_countdown * 1000.0).ceil() as u16
            } else {
                0
            };
            host.broadcast_roster_ready(self.steam_local_ready, manual_ms);
            // —— 不满员路径：host 按回车**启动倒计时**（不再立即开始）。
            // 给其他人一个可见的缓冲，期间任何人按 U 取消就绪都会撤销这次倒计时；
            // 归零后与满员路径共用同一段「set_participants + broadcast_start_config」。
            // 面板展开时回车归面板（邀请好友），这里让位，避免“想邀请却开局”。
            if self.steam_manual_start_pending && confirm {
                self.steam_manual_countdown = true;
                self.steam_was_all_ready = true;
                self.steam_countdown = STEAM_READY_COUNTDOWN_SECS;
                eprintln!("[steam-host] host confirms underfull start ({present}/{expected} clients) -> {STEAM_READY_COUNTDOWN_SECS}s countdown");
            }
            // 手动倒计时期间有人取消就绪 / 有人离场 → 撤销（最后 LOCK 秒内锁定，忽略取消）。
            if self.steam_manual_countdown && !underfull_ready && !locked {
                eprintln!("[steam-host] underfull countdown cancelled (someone un-readied or left)");
                self.steam_manual_countdown = false;
            }
            // —— 倒计时状态机（满员自动 + 不满员手动确认 共用）：可取消，最后 LOCK 秒锁定；归零启动。
            let countdown_active = full_ready || self.steam_manual_countdown;
            if !countdown_active && !locked {
                self.steam_was_all_ready = false;
                self.steam_countdown = 0.0;
                self.steam_manual_countdown = false;
            } else if countdown_active && !self.steam_was_all_ready {
                self.steam_was_all_ready = true;
                self.steam_countdown = STEAM_READY_COUNTDOWN_SECS;
            }
            self.steam_all_ready = countdown_active || locked;
            if self.steam_was_all_ready {
                self.steam_countdown = (self.steam_countdown - dt.min(0.25) as f32).max(0.0);
                if self.steam_countdown <= 0.0 {
                    // 缓冲归零 → 统一广播 StartConfig 进配置（参与集=当前在场者，不满员时只带已到场的人）。
                    let mask = host.present_mask();
                    host.set_participants(&mask);
                    if let Some(lobby) = self.steam_lobby_id {
                        steam::publish_lobby_match_roster(host.transport_ref(), lobby, &host.participant_ids(self.steam_my_id));
                    }
                    let n = mask.iter().filter(|&&b| b).count();
                    let how = if self.steam_manual_countdown { "manual(underfull)" } else { "full ready" };
                    eprintln!("[steam-host] {how} countdown zero -> start with {n} participant client(s), mask={mask:?}");
                    host.broadcast_start_config();
                    entered_config = true;
                    self.steam_manual_countdown = false;
                }
            }
            if !countdown_active && !locked {
                // 节流诊断：每 ~120 帧打一次，说明“等了谁”（在场/就绪各几何），便于真机定位 Steam 联机卡点。
                if self.steam_room_clock.log_due(room_now) {
                    let pres = host.present_clients_count();
                    let rdy = host.ready_clients_count();
                    let alive = host.connected_clients_count();
                    let pkts = host.ready_packets_seen();
                    let exp = host.expected_clients();
                    eprintln!(
                        "[steam-host] waiting: local_ready={} present_clients={pres}/{exp} ready_clients={rdy}/{exp} alive_conns={alive} ready_pkts={pkts} underfull_ready={underfull_ready} full_ready={full_ready} manual_countdown={}",
                        self.steam_local_ready, self.steam_manual_countdown
                    );
                }
            }
        }
        if !entered_config && self.steam_cli_ls.is_some()
            && self.steam_room_clock.begin_wait_if_silent(room_now)
        {
            eprintln!("[steam-client] waiting for room owner after {:.3}s without heartbeat",
                self.steam_room_clock.silent_for(room_now).as_secs_f64());
            self.accumulator = 0.0;
            return Ok(());
        }
        // host 与 client 都节流刷新成员名单（读到 lobby 实际成员，后者加入/离开都能看到）。
        if self.steam_room_clock.roster_due(room_now) {
            self.steam_refresh_roster();
        }
        if entered_config {
            self.discard_room_cfg();
            self.lobby_chat = Default::default();
            // 早加入者的 world/profiles 是**进房时**按当时大厅人数建的（可能少于现在）；而槽位/索引按**当前**
            // 大厅算 ⇒ `self_index()` 可能超出 profiles 范围 → 学习界面查不到本机档案而“空白”。
            // 进首局配置时按当前成员数重建（配置同步时还会按真实参与集再建一次），保证索引覆盖。
            let n = self.steam_roster.len().max(2);
            if n > self.world.players.len() {
                self.stage_world_for_participants(n, STEAM_SEED);
            }
            self.steam_in_lobby = false;
            if self.steam_cli_ls.is_some() {
                // 大厅用 RosterReady 独立判活，进入商店后才开始按网络消息的单调时间判活。
                self.steam_note_host_alive(ctx.time.time_since_start().as_secs_f64());
            }
            self.meta.begin_first_round_config(); // 首局进配置学习（倒计时归零开战）
            self.pre_game_config = true; // 供 Fighting 分支 stage_first 判断（首局重建 world）
            // 注：旧的「配好 build_done」机制已废弃（本流程用 all_cfgs 配置同步 + 倒计时驱动），故无字段需清。
            self.net_cfg = NetCfgSync::Idle;
        }
        // 节流刷新 ping 与头像（房间界面显示延迟/头像）。
        self.steam_refresh_network_info(ctx);
        // 排行榜句柄：待在房间时就查好（异步回调），整场结束要用。
        self.steam_ensure_leaderboard();
        // Rich Presence：房间里 → “房间「名」n/m 等待中” + connect 串（好友可一键加入）。
        self.steam_refresh_presence(ctx.time.time_since_start().as_secs_f64());
        self.accumulator = 0.0;
        Ok(())
    }

    /// 大厅子菜单（创建/加入/返回）执行选中项。0=创建 1=加入 2=返回。
    #[cfg(feature = "steam")]
    fn steam_lobby_act(&mut self, sel: usize) {
        match sel {
            0 => {
                eprintln!("[menu] Steam -> create-lobby setup");
                // 每次打开都从本机规则开始，不读上个房间或已取消的草稿。
                self.match_cfg = self.local_settings.new_room_rules(&self.startup_rules);
                // 进入建房设置：默认房间名用「昵称的房间」（若昵称已知）。所有可改项都在
                // 统一设置编辑器里改（`match_cfg` + `room_meta`），这里只初始化默认值。
                let disp = self.steam_my_display_name.clone();
                self.room_meta.name = if disp.is_empty() {
                    i18n::t("我的房间").to_string()
                } else {
                    i18n::tf("{name}的房间", &[("name", disp)])
                };
                self.room_meta.note = String::new();
                self.room_meta.player_limit = STEAM_DEFAULT_PLAYERS as u32;
                // **统一设置界面**（第 2/3 步）：`H` 不再进"旧建房界面"，而是打开设置编辑器的
                // **创建模式** —— 与房内 `O` 是同一个界面，只是模式不同。
                self.steam_lobby_create = true; // 仍标记"处于建房流程"（绘制/输入走创建模式）
                self.room_cfg_create_mode = true;
                self.room_cfg_edit = true;
                self.room_edits.discard();
                self.room_cfg_hint.clear();
                self.room_cfg_group = settings_ui::Group::Room;
                self.room_cfg_row = 0;
            }
            1 => {
                eprintln!("[menu] Steam -> join lobby list");
                self.steam_lobby_list = true;
                self.steam_search = steam::RoomSearch::Idle;
                self.steam_list_lobbies = Vec::new();
                self.steam_list_selection = 0;
            }
            2 => {
                self.steam_lobby_menu = false;
            }
            _ => {}
        }
    }

    /// 设置编辑器按键处理（建房界面与房间内**共用**）。
    ///
    /// 键位：
    /// - `Z/X/C/V` 切分组；`↑↓` 选行；`←→` 调值（档位跳变 / 微调）
    /// - **回车**：数值行 → 进入自定义输入；枚举/开关行 → 切换；非输入态再次回车 = 保存并关闭
    /// - 输入态：数字/`.`/`-` 键入、Backspace 删除、**回车提交**、`Esc` 取消
    /// - `Esc`（非输入态）= 放弃并关闭
    ///
    /// 返回 `true` = 编辑器仍打开（调用方应据此吃掉本帧其它按键）。
    #[cfg(feature = "steam")]
    fn room_cfg_editor_input(&mut self, ctx: &Context) -> bool {
        use ggez::input::keyboard::Key;
        use ggez::input::mouse::MouseButton;
        use winit::keyboard::NamedKey;
        let just_named = |n: NamedKey| ctx.keyboard.is_logical_key_just_pressed(&Key::Named(n));
        let just = |c: &str| {
            ctx.keyboard
                .is_logical_key_just_pressed(&Key::Character(c.to_lowercase().into()))
                || ctx
                    .keyboard
                    .is_logical_key_just_pressed(&Key::Character(c.to_uppercase().into()))
        };
        // **"编辑当前行"键**：`T`（Type）或 **`Shift+回车`** —— 两种习惯都支持。
        // 之所以不让裸回车兼任：回车是"确认/建房"，共用会导致建房时无法提交（曾如此）。
        let edit_key = just("t")
            || (ctx.keyboard.active_modifiers.shift_key() && just_named(NamedKey::Enter));
        // 建房沿用本地设置。房内只有打开时和当前均为同一房间的房主才能编辑草稿。
        let hosted = self.editable_lobby();
        let view_hint = self.room_view_hint();
        let draft = self.room_edits.edit(hosted);
        let read_only = !self.room_cfg_create_mode && draft.is_none();
        if read_only {
            self.room_cfg_input = None;
        }
        let (cfg, room_meta) = draft.unwrap_or((&mut self.match_cfg, &mut self.room_meta));
        // ── 鼠标：派发上一帧绘制时登记的命中盒（分组页签 / 行 / 保存 / 不保存 / 建房）──
        // `mouse_activate` = “点行”的行级语义（切换/输入），**不**等同建房回车（避免在创建模式点行就建房）。
        let mut mouse_activate = false;
        let mut mouse_save = false;
        let mut mouse_discard = false;
        let mut mouse_build = false;
        let mut mouse_cancel = false;
        if self.room_cfg_input.is_none() && ctx.mouse.button_just_pressed(MouseButton::Left) {
            let m = ui::mouse_design(ctx);
            for act in self.room_cfg_hitboxes.hits_at(m) {
                match act {
                    RoomCfgAction::Group(g) => {
                        self.room_cfg_group = g;
                        self.room_cfg_row = 0;
                        self.room_cfg_hint.clear();
                    }
                    RoomCfgAction::Row(i) => {
                        self.room_cfg_row = i;
                        mouse_activate = true;
                    }
                    RoomCfgAction::Save => mouse_save = true,
                    RoomCfgAction::Discard => mouse_discard = true,
                    RoomCfgAction::Build => mouse_build = true,
                    RoomCfgAction::Cancel => mouse_cancel = true,
                }
            }
        }
        // ── 自定义输入态：只处理文本键 ──
        if let Some(mut buf) = self.room_cfg_input.take() {
            let rows = settings_ui::SettingId::rows(self.room_cfg_group);
            let id = rows[self.room_cfg_row.min(rows.len().saturating_sub(1))];
            if just_named(NamedKey::Enter) {
                if id.target() == settings_ui::SettingTarget::Meta {
                    settings_ui::meta_set(room_meta, id, &buf);
                    eprintln!("[cfg] {} = {}（大厅元数据）", id.label(), settings_ui::meta_value(room_meta, id));
                } else if settings_ui::commit_input(cfg, id, &buf) {
                    eprintln!(
                        "[cfg] {} = {}（自定义输入，共自定义 {} 项）",
                        id.label(),
                        settings_ui::value_text(cfg, id),
                        cfg.non_default_setting_count()
                    );
                } else {
                    eprintln!("[cfg] 输入「{buf}」非法，保留原值");
                }
            } else if just_named(NamedKey::Escape) {
                eprintln!("[cfg] 已取消输入");
            } else {
                if just_named(NamedKey::Backspace) {
                    buf.pop();
                }
                // 文本行（房名/备注，大厅元数据）：接受**完整可打印字符**（字母/空格/标点/中文）。
                // 数值行：仅数字/小数点/负号。此前一律只收数字 → 房名连字母都打不进去（真 bug）。
                //
                // 中文/任意 IME 文本由 `on_text_input` 在事件层写入 `room_cfg_input`（已在本 buf 里），
                // 故本帧已收到 IME 提交时不再走下面的 ASCII 白名单，避免同一按键重复插入（C8）。
                let is_text_row = id.target() == settings_ui::SettingTarget::Meta;
                if !self.ime_composing
                    && !ime_commit_suppresses_ascii(self.frame, self.last_ime_commit_frame)
                {
                    append_room_keys(&mut buf, &ctx.keyboard, is_text_row);
                }
                self.room_cfg_input = Some(buf); // 仍在输入态
                return true;
            }
            // 提交/取消后回到普通态
            self.room_cfg_input = None;
            return true;
        }
        // ── 创建模式下：**回车 = 建房**（文本行例外：回车先用于输入房名/备注）──
        // 注意必须在"行级回车处理"之前判断，否则回车总被行处理吃掉（此前就是这个 bug：
        // 建房时回车变成了"自定义输入"，只能连按 Esc 再回车才能建房）。
        // Shift+回车不算“建房”（它是编辑当前行的组合键，见下）；仅**裸回车**建房。
        if self.room_cfg_create_mode
            && ((just_named(NamedKey::Enter) && !ctx.keyboard.active_modifiers.shift_key()) || mouse_build)
        {
            // **创建模式下回车恒等于"建房"**（不分行类型）。
            // 曾经对"文本行"放行、期望它去进输入，结果默认停在房间名那一行时回车毫无反应
            //（用户实测：连按回车也进不去房间）。现在输入统一走 `T` / `Shift+回车`，
            // 回车只承担"确认/建房"，语义单一。
            self.create_confirm_pending = true;
            self.room_cfg_edit = false;
            return false;
        }
        // 创建模式下 Esc/O = 取消建房流程（回大厅主界面）
        if self.room_cfg_create_mode && (just_named(NamedKey::Escape) || just("o") || mouse_cancel) {
            self.room_cfg_edit = false;
            self.room_cfg_hint.clear();
            self.room_cfg_create_mode = false;
            self.steam_lobby_create = false;
            return false;
        }

        // 页签及上下选行在 key_down_event 中按事件顺序处理，此处不能再移动一次。
        let n_rows = settings_ui::SettingId::rows(self.room_cfg_group).len();
        if n_rows > 0 {
            let id = settings_ui::SettingId::rows(self.room_cfg_group)[self.room_cfg_row.min(n_rows - 1)];
            // 人数上限：**创建模式下可改**（正是选人数的时候）；房间内只读。
            // （创建模式下“回车=建房”已在函数开头处理，故这里只管 ←→ 与关闭。）
            if id == settings_ui::SettingId::PlayerLimit && self.room_cfg_create_mode {
                let mut dir = 0;
                if just_named(NamedKey::ArrowLeft) {
                    dir = -1;
                }
                if just_named(NamedKey::ArrowRight) {
                    dir = 1;
                }
                if dir != 0 {
                    let v = room_meta.player_limit as i32 + dir;
                    room_meta.player_limit = v.clamp(2, STEAM_MAX_PLAYERS as i32) as u32;
                    self.room_cfg_hint.clear();
                    eprintln!("[cfg] 人数上限 -> {}（2~{}）", room_meta.player_limit, STEAM_MAX_PLAYERS);
                }
            } else if read_only || id.is_readonly() || id.is_locked() {
                // 只读：客户端的全部行 + host 的「人数上限」；锁定：功能未开放（如地图形状仅圆形）。
                // 回车/T = 屏幕提示；O/Esc = 关闭（房主关闭时发布）。
                if just_named(NamedKey::Enter) || edit_key || mouse_activate {
                    self.room_cfg_hint = if id.is_locked() {
                        i18n::tf("{label}：暂锁定（{value}）", &[("label", id.label().to_string()), ("value", settings_ui::value_text(cfg, id))])
                    } else if id.is_readonly() {
                        i18n::t("人数上限（只读）").to_string()
                    } else {
                        i18n::t(view_hint).to_string()
                    };
                    eprintln!("[cfg] {}", self.room_cfg_hint);
                }
            } else {
                let enter = just_named(NamedKey::Enter);
                let meta = id.target() == settings_ui::SettingTarget::Meta;
                let numeric = id.num_range().is_some() || id.int_range().is_some();
                // ←→：调值（枚举循环 / 数值档位）。
                let mut dir = 0;
                if just_named(NamedKey::ArrowLeft) {
                    dir = -1;
                }
                if just_named(NamedKey::ArrowRight) {
                    dir = 1;
                }
                if dir != 0 {
                    settings_ui::nudge(cfg, id, dir);
                    self.room_cfg_hint.clear();
                    eprintln!(
                        "[cfg] {} = {}（自定义 {} 项）",
                        id.label(),
                        settings_ui::value_text(cfg, id),
                        cfg.non_default_setting_count()
                    );
                }
                // 回车/T：**操作当前行（方案 B）**，不关闭编辑器：
                // 文本行/数值行 → 进入输入；枚举/开关 → 切换值。
                if meta && (enter || edit_key || mouse_activate) {
                    self.room_cfg_hint.clear();
                    self.room_cfg_input = Some(settings_ui::meta_value(room_meta, id));
                    eprintln!("[cfg] 输入 {}（回车提交 / Esc 取消）", id.label());
                    return true;
                }
                if numeric && (enter || edit_key || mouse_activate) {
                    let v = settings_ui::value(cfg, id);
                    let init = if (v.fract()).abs() < 1e-9 {
                        format!("{}", v.round() as i64)
                    } else {
                        format!("{v}")
                    };
                    self.room_cfg_hint.clear();
                    self.room_cfg_input = Some(init);
                    eprintln!("[cfg] 输入 {}（回车提交 / Esc 取消）", id.label());
                    return true;
                }
                if enter || mouse_activate {
                    // 枚举/开关：回车/鼠标 = 切换（与 ←→ 等价，方向固定 +1）。
                    settings_ui::nudge(cfg, id, 1);
                    self.room_cfg_hint.clear();
                    eprintln!(
                        "[cfg] {} = {}（自定义 {} 项）",
                        id.label(),
                        settings_ui::value_text(cfg, id),
                        cfg.non_default_setting_count()
                    );
                    return true;
                }
            }
        }
        // 房主按 O 或保存才发布，Esc 或不保存只丢弃草稿。
        // 注意：**回车不再关闭** —— 它只“操作当前行”（方案 B），避免“有时关闭、有时切换”的二义。
        if just("o") || mouse_save {
            self.save_room_cfg();
            return false;
        }
        if just_named(NamedKey::Escape) || mouse_discard {
            self.discard_room_cfg();
            return false;
        }
        true
    }

    #[cfg(feature = "steam")]
    fn clear_room_ready_view(&mut self) {
        self.steam_last_sent_ready = None;
        self.steam_was_all_ready = false;
        self.steam_countdown = 0.0;
        self.steam_manual_start_pending = false;
        self.steam_manual_countdown = false;
        self.steam_manual_ms = 0;
        self.steam_roster_ready.clear();
        self.steam_roster_all_ready = false;
        self.steam_all_ready = false;
    }

    #[cfg(feature = "steam")]
    fn room_countdown_locked(&self) -> bool {
        let manual_ms = if self.steam_cli_ls.is_some() { self.steam_manual_ms } else { 0 };
        steam::room_edit::countdown_locked(self.steam_was_all_ready, self.steam_countdown, manual_ms)
    }

    #[cfg(feature = "steam")]
    fn editable_lobby(&self) -> Option<u64> {
        steam::room_edit::editable_lobby(self.steam_lobby_id, self.steam_host_ls.is_some(), self.room_countdown_locked())
    }

    #[cfg(feature = "steam")]
    fn room_view_hint(&self) -> &'static str {
        if self.room_countdown_locked() {
            "即将开局，房间设置已锁定"
        } else if self.steam_host_ls.is_some() {
            "关闭后重新打开即可编辑房间设置"
        } else {
            "只读：只有房主可以修改房间设置"
        }
    }

    #[cfg(feature = "steam")]
    fn save_room_cfg(&mut self) {
        let hosted = self.editable_lobby();
        let previous = self.match_cfg.clone();
        if self.room_edits.save(hosted, &mut self.match_cfg, &mut self.room_meta) {
            self.publish_room_cfg();
            if self.match_cfg != previous {
                self.remember_host_rules();
            }
        }
        self.discard_room_cfg();
    }

    #[cfg(feature = "steam")]
    fn remember_host_rules(&mut self) {
        if self.room_rules.remember(&mut self.local_settings, &self.match_cfg) {
            local_settings::save(&self.local_settings_path, &self.local_settings);
        }
    }

    /// 关闭面板不能回写查看期间已经过期的房间规则。
    #[cfg(feature = "steam")]
    fn discard_room_cfg(&mut self) {
        self.room_edits.discard();
        self.room_cfg_input = None;
        self.room_cfg_create_mode = false;
        self.room_cfg_edit = false;
        self.room_cfg_hint.clear();
    }

    /// 进房、房主保存、客户端收到新规则时同步同一组旧界面字段。
    #[cfg(feature = "steam")]
    fn sync_room_rule_fields(&mut self) {
        self.match_mode = self.match_cfg.game_mode;
        self.match_regen = self.match_cfg.base_regen;
        self.match_rounds = self.match_cfg.total_rounds;
        self.match_learn_secs = self.match_cfg.between_rounds_time_secs as u32;
        self.match_starting_gold = self.match_cfg.starting_gold;
        self.match_gold_per_round = self.match_cfg.gold_per_round;
    }

    /// 把当前房间设置**重新发布**到大厅元数据（`host` 改设置后调用）。
    /// 各端检测到设置串变化即清空自己的「准备」（见 `steam_lobby_update`），
    /// 因此这里只负责写入；不加锁、不弹窗。
    #[cfg(feature = "steam")]
    fn publish_room_cfg(&mut self) {
        let cfg = self.match_cfg.to_meta_string();
        // **必须走大厅传输**：进房后 `steam_sess` 已被移交给 `steam_host_ls`
        //（会话被消费掉），此前用 `steam_sess` 会静默 return → 改了设置既不发布也不通知各端。
        let Some(lid) = self.steam_lobby_id else {
            eprintln!("[cfg] 尚未建厅 → 设置先存本地，建厅时自动发布");
            return;
        };
        self.sync_room_rule_fields();
        let Some(ls) = self.steam_host_ls.as_ref() else {
            return; // 非房主（客户端）不应发布设置
        };
        let lobby = net_steam::steamworks::LobbyId::from_raw(lid);
        let mm = ls.transport_ref().matchmaking();
        // 世界层同样立即生效（回血/收缩）。
        self.world.configure_regen(self.match_cfg.base_regen);
        self.world
            .configure_shrink(self.match_cfg.shrink_delay_secs, self.match_cfg.shrink_total_secs);
        self.world.configure_mults(self.match_cfg.damage_mult, self.match_cfg.knockback_mult, self.match_cfg.lava_damage_mult);
        self.world.configure_terrain(self.match_cfg.pillar_mode, self.match_cfg.ice_mode);
        // **关键**：`meta.config` 是开局时的快照，不更新它 → 进行中的对局与 HUD
        // 仍旧显示/使用旧值（"改了好像没生效"就是这里）。整份替换即可。
        self.meta.config = self.match_cfg.clone();
        eprintln!(
            "[cfg] 已应用到当前对局：轮数 {} / 初始金 {} / 每轮金 {} / 模式 {}",
            self.match_cfg.total_rounds,
            self.match_cfg.starting_gold,
            self.match_cfg.gold_per_round,
            game_core::meta::MatchState::mode_name(self.match_cfg.game_mode)
        );
        // 模式另有独立元数据键（房间列表按模式筛选要读它）；设置串是权威来源。
        mm.set_lobby_data(lobby, net_steam::session::ROOM_MODE_KEY, &self.match_cfg.game_mode.to_string());
        mm.set_lobby_data(lobby, net_steam::session::ROOM_SETTINGS_KEY, &cfg);
        // **房名/备注属大厅元数据，不在设置串里**：必须单独写同名键。
        // 否则“在房间里改房名/备注”只改了本端 `room_meta`，客户端/房间列表读到的仍是建房那一刻的旧值（真 bug）。
        // 与 `SteamSession::host_set_room_info` 保持同样修正：空白房名回退为“未命名房间”。
        let rname = self.room_meta.name.trim();
        let rname = if rname.is_empty() { i18n::t("未命名房间") } else { rname };
        mm.set_lobby_data(lobby, net_steam::session::ROOM_NAME_KEY, rname);
        mm.set_lobby_data(lobby, net_steam::session::ROOM_NOTE_KEY, self.room_meta.note.trim());
        eprintln!(
            "[cfg] 已发布房间设置（自定义 {} 项，{} 字节）→ 各端应取消准备",
            self.match_cfg.non_default_setting_count(),
            cfg.len()
        );
    }

    /// 创建模式输入：**统一设置编辑器独占输入**。
    ///
    /// 编辑器里的回车 = 建房（延迟到此处执行，避开 `ctx` 借用冲突）；Esc/O = 取消建房
    /// （由 `room_cfg_editor_input` 处理）。旧的两列键盘表单已删除，见 `DEAD_CODE_CLEANUP.md` 段 3。
    #[cfg(feature = "steam")]
    fn steam_lobby_create_update(&mut self, ctx: &mut Context) {
        self.room_cfg_editor_input(ctx);
        if std::mem::take(&mut self.create_confirm_pending) {
            self.steam_create_confirm(ctx);
        }
    }

    /// **创建房间**（回车 / `[创建房间]` 按钮共用）。
    ///
    /// 原先这段逻辑内联在 `steam_lobby_create_update` 里，导致鼠标按钮无法复用；
    /// 抽出后键盘与鼠标走同一条路径（也便于单测/复用）。
    #[cfg(feature = "steam")]
    fn steam_create_confirm(&mut self, ctx: &mut Context) {
        {
            // 统一模型：建房只认 `room_meta`（房名/备注/人数）与 `match_cfg`（其余全部设置）——
            // 它们由统一编辑器与 `publish_room_cfg` 维护，是唯一真值源。
            let players = self
                .room_meta
                .player_limit
                .clamp(2, STEAM_MAX_PLAYERS as u32) as u8;
            // 把 `match_cfg` 同步到本端建房期标量（`finish_enter_steam_mode` 读这些）。
            self.match_mode = self.match_cfg.game_mode;
            self.match_regen = self.match_cfg.base_regen;
            self.match_rounds = self.match_cfg.total_rounds.clamp(1, STEAM_MAX_ROUNDS);
            self.match_learn_secs = self.match_cfg.between_rounds_time_secs.round() as u32;
            self.match_starting_gold = self.match_cfg.starting_gold.clamp(0, STEAM_MAX_GOLD);
            self.match_gold_per_round = self.match_cfg.gold_per_round.clamp(0, STEAM_MAX_GOLD);
            let name = self.room_meta.name.clone();
            let note = self.room_meta.note.clone();
            eprintln!(
                "[steam] create lobby: players={players} rounds={} learn={}s starting_gold={} gold_per_round={} name='{name}' note='{note}'",
                self.match_rounds,
                self.match_learn_secs,
                self.match_starting_gold,
                self.match_gold_per_round
            );
            self.steam_lobby_create = false;
            self.steam_lobby_menu = true;
            // **建房成功：清掉“创建模式”标志**（否则进房后按 O 打开编辑器仍走创建语义：
            // 回车被当成“建房”而直接关闭编辑器、且底部显示“回车 创建房间”——真 bug）。
            self.room_cfg_create_mode = false;
            self.room_cfg_edit = false;
            self.room_cfg_hint.clear();
            self.steam_search = steam::RoomSearch::Idle;
            self.steam_list_lobbies = Vec::new();
            self.steam_list_selection = 0;
            self.enter_steam_mode(ctx, true, players, Some(&name), Some(&note));
        }
    }

    /// 房间列表界面输入：首次进入拉一次公开大厅列表，供浏览选房加入。
    /// 按当前模式筛选重算可见房间列表（0=全部）；原始列表保存在 `steam_list_all`。
    #[cfg(feature = "steam")]
    fn steam_apply_list_filter(&mut self) {
        let f = self.steam_list_mode_filter;
        self.steam_list_lobbies = if f == 0 {
            self.steam_list_all.clone()
        } else {
            self.steam_list_all.iter().filter(|l| l.mode == f).cloned().collect()
        };
        if self.steam_list_selection >= self.steam_list_lobbies.len() {
            self.steam_list_selection = self.steam_list_lobbies.len().saturating_sub(1);
        }
        self.steam_list_scroll = 0;
    }

    /// 列表拉取是帧驱动异步（S12）：`start_list_lobbies` 注册回调后立即返回，每帧 `tick_lobby_list` 推进后落地。
    /// - ↑/↓ 选择；**鼠标点行=仅选中**；回车 / 底部「加入」按钮=加入选中大厅；R=刷新；F=筛选；Q=返回。
    #[cfg(feature = "steam")]
    fn steam_lobby_list_update(&mut self, ctx: &mut Context) {
        use ggez::input::keyboard::Key;
        use ggez::input::mouse::MouseButton;
        use winit::keyboard::NamedKey;
        let just = |k: char| ctx.keyboard.is_logical_key_just_pressed(&Key::Character(k.to_string().into()));
        let just_named = |n: NamedKey| ctx.keyboard.is_logical_key_just_pressed(&Key::Named(n));
        // 鼠标命中（上一帧绘制时登记；与键盘动作同路径）。
        let (mut m_refresh, mut m_filter, mut m_back, mut m_join) = (false, false, false, false);
        let mut m_select: Option<usize> = None;
        if ctx.mouse.button_just_pressed(MouseButton::Left) {
            let m = ui::mouse_design(ctx);
            for act in self.lobby_hitboxes.hits_at(m) {
                match act {
                    // 点行=**仅选中**（加入改由下方「加入」按钮 / 回车触发）。
                    LobbyListAction::Row(i) => m_select = Some(i),
                    LobbyListAction::Join => m_join = true,
                    LobbyListAction::Refresh => m_refresh = true,
                    LobbyListAction::Filter => m_filter = true,
                    LobbyListAction::Back => m_back = true,
                    LobbyListAction::MenuCreate | LobbyListAction::MenuJoin | LobbyListAction::MenuBack => {}
                }
            }
        }
        use net_steam::session::LobbyListProgress;
        use steam::RoomSearch;
        let now = ctx.time.time_since_start().as_secs_f64();
        let refresh = just('r') || just('R') || m_refresh;
        if self.steam_search.should_start(refresh, now - self.steam_list_last_refresh) {
            self.steam_list_last_refresh = now;
            self.steam_lobby_error = None;
            self.steam_list_all.clear();
            self.steam_apply_list_filter();
            // Retry a failed Steam init only on an explicit user request.
            if refresh && self.steam_sess.is_none() {
                self.steam_session_tried = false;
                self.steam_ensure_session();
            }
            let started = self.steam_sess.as_mut()
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotConnected))
                .and_then(|sess| sess.start_list_lobbies(STEAM_LOBBY_LIST_BEATS));
            self.steam_search = match started {
                Ok(()) => RoomSearch::Searching,
                Err(e) => {
                    eprintln!("[steam-list] start list failed: {e:?}");
                    RoomSearch::failure(&e)
                }
            };
        }

        if self.steam_search == RoomSearch::Searching {
            match self.steam_sess.as_mut().map(|sess| sess.tick_lobby_list()) {
                Some(LobbyListProgress::Done(Ok(mut list))) => {
                    self.steam_search = RoomSearch::Complete;
                    list.retain(|lobby| lobby.version == Some(game_core::PROTOCOL_VERSION)
                        && self.steam_join_admission(lobby.id).is_ok());
                    list.sort_by_key(|l| (l.members >= l.limit, l.members));
                    self.steam_list_all = list;
                    self.steam_apply_list_filter();
                    eprintln!("[steam-list] {} lobbies found", self.steam_list_lobbies.len());
                    if self.net_diag {
                        eprintln!("[steam-list] elapsed_ms={:.1}", (now - self.steam_list_last_refresh) * 1000.0);
                        let ids: Vec<_> = self.steam_list_lobbies.iter().map(|lobby| lobby.id).collect();
                        eprintln!("[steam-list] visible_ids={ids:?}");
                    }
                }
                Some(LobbyListProgress::Done(Err(e))) => {
                    eprintln!("[steam-list] list failed: {e:?}");
                    self.steam_search = RoomSearch::failure(&e);
                }
                Some(LobbyListProgress::Pending) => {}
                Some(LobbyListProgress::Idle) | None => {
                    self.steam_search = RoomSearch::Failed("Steam 不可用");
                }
            }
        }
        if m_back || just('q') || just('Q') {
            self.steam_lobby_list = false;
            return;
        }
        // F：循环切换模式筛选（0=全部 → 1..5 → 0），用于只看想要的玩法。
        if m_filter || just('f') || just('F') {
            self.steam_list_mode_filter = if self.steam_list_mode_filter >= 5 { 0 } else { self.steam_list_mode_filter + 1 };
            self.steam_apply_list_filter();
            self.steam_list_selection = 0;
            eprintln!("[steam-list] 模式筛选 -> {}", if self.steam_list_mode_filter == 0 { "全部".to_string() } else { game_core::meta::MatchState::mode_name(self.steam_list_mode_filter).to_string() });
        }
        if self.steam_list_lobbies.is_empty() {
            return; // 没有可加入房间（或加载中），等待/提示。
        }
        let n = self.steam_list_lobbies.len();
        if just_named(NamedKey::ArrowDown) {
            self.steam_list_selection = (self.steam_list_selection + 1) % n;
        } else if just_named(NamedKey::ArrowUp) {
            self.steam_list_selection = (self.steam_list_selection + n - 1) % n;
        }
        if let Some(i) = m_select {
            if i < n {
                self.steam_list_selection = i;
            }
        }
        // 保持选中项在可见窗口内（与绘制 `VISIBLE` 一致）。
        const VISIBLE: usize = 9;
        if self.steam_list_selection < self.steam_list_scroll {
            self.steam_list_scroll = self.steam_list_selection;
        }
        if self.steam_list_selection >= self.steam_list_scroll + VISIBLE {
            self.steam_list_scroll = self.steam_list_selection + 1 - VISIBLE;
        }
        if just_named(NamedKey::Enter) || just('\r') || m_join {
            self.try_join_selected_lobby(ctx);
        }
    }

    /// 加入当前选中的房间（回车 / 底部「加入」按钮共用）：满员/版本不符则拒绝并给提示。
    #[cfg(feature = "steam")]
    fn try_join_selected_lobby(&mut self, ctx: &mut Context) {
        let sel = self.steam_list_selection;
        if sel >= self.steam_list_lobbies.len() {
            return;
        }
        let l = &self.steam_list_lobbies[sel];
        if l.members >= l.limit {
            eprintln!("[steam-list] 选中的房间已满");
            self.steam_lobby_error = Some("选中的房间已满，请换一个".to_string());
        } else if l.version != Some(game_core::PROTOCOL_VERSION) {
            // 版本不符：拒绝加入（房主版本 None 视为旧构建/不兼容）。
            eprintln!("[steam-list] 版本不符：房主 {:?} vs 本端 {}", l.version, game_core::PROTOCOL_VERSION);
            self.steam_lobby_error = Some(i18n::tf(
                "版本不符（房主 {host:?}，本端 {mine}），无法加入",
                &[("host", format!("{:?}", l.version)), ("mine", game_core::PROTOCOL_VERSION.to_string())],
            ));
        } else {
            let lobby_id = l.id;
            eprintln!("[steam] join lobby by id {lobby_id}");
            self.steam_lobby_list = false;
            self.steam_lobby_menu = true;
            self.steam_join_lobby_id = Some(lobby_id); // enter_steam_mode client 分支优先按其加入
            self.enter_steam_mode(ctx, false, 2, None, None);
        }
    }

    /// 从主菜单进入 Steam 大厅模式（S12 异步）：只发起建厅/加入（`start_*`），
    /// 真正「进房」由 `update` 每帧 `run_callbacks` 后 `tick_lobby` 完成、再调 `finish_enter_steam_mode` 落地
    /// （建 lockstep / 世界 / 战绩）。`is_host`=创建大厅，否则加入；`players` 仅 host 用；
    /// `room_name`/`room_note` 参数已废弃（落地时改读 `self.room_meta`，见 `finish_enter_steam_mode`）。
    #[cfg(feature = "steam")]
    fn enter_steam_mode(&mut self, ctx: &mut Context, is_host: bool, players: u8, _room_name: Option<&str>, _room_note: Option<&str>) {
        let started = self.steam_sess.as_mut()
            .ok_or_else(|| std::io::Error::other(i18n::t("Steam 不可用").to_string()))
            .and_then(|sess| {
                if is_host {
                    sess.start_host_create(players.max(1) as u32, STEAM_LOBBY_CREATE_BEATS)?;
                    Ok(SteamLobbyPending::Host { players, from_menu: true })
                } else {
                    SteamLobbyPending::join(sess, self.steam_join_lobby_id.take())
                }
            });
        match started {
            Ok(kind) => {
                self.steam_lobby_pending = Some(kind);
                self.steam_lobby_error = None;
                self.steam_lobby_pending_since = Some(ctx.time.time_since_start().as_secs_f64());
            }
            Err(err) => self.steam_cancel_entry(err.to_string()),
        }
    }

    #[cfg(feature = "steam")]
    fn steam_cancel_entry(&mut self, message: String) {
        eprintln!("[steam-menu] {message}");
        self.steam_lobby_error = Some(message);
        if self.steam_rejoin_target.take().is_some() {
            self.refresh_rejoin_prompt();
        }
        self.app = AppState::MainMenu;
        self.steam_lobby_menu = true;
        self.steam_lobby_create = false;
        self.steam_lobby_list = false;
        self.steam_in_lobby = false;
        self.steam_lobby_pending = None;
        self.steam_lobby_pending_since = None;
    }

    #[cfg(feature = "steam")]
    fn steam_join_admission(&self, id: u64) -> Result<Option<&rejoin::RejoinSession>, &'static str> {
        let sess = self.steam_sess.as_ref().ok_or("Steam 不可用")?;
        let lobby = net_steam::steamworks::LobbyId::from_raw(id);
        let raw = sess.transport.matchmaking().lobby_data(lobby, net_steam::session::MATCH_ROSTER_KEY);
        let me = sess.transport.steam_id();
        let now = unix_now();
        let max_age = self.local_settings.rejoin_window.secs();
        let ticket = self.steam_rejoin_target.as_ref().filter(|h| h.lobby_id == id);
        #[cfg(feature = "unified-ffa")]
        let ticket = ticket.or_else(|| self.unified_away.as_ref()?.history_for_join(id, me, now, max_age));
        // 使用同一份已校验的记录启动握手，避免归队时限恰好到期后落入普通房间。
        steam::allows_room_entry(raw.as_deref(), id, me, ticket, now, max_age)
            .then_some(ticket)
            .ok_or("对局已开始，仅限原玩家归队")
    }

    /// 查询期间不占 Steam 席位。房间列表和邀请都可能早于开局，不能只查本地旧缓存。
    #[cfg(feature = "steam")]
    fn steam_poll_entry_check(&mut self, id: u64, since: std::time::Instant) {
        let reply = self.steam_sess.as_ref().and_then(|s| s.take_lobby_data_updates()
            .into_iter().rev().find(|(lid, _)| *lid == id));
        if reply.is_none() && since.elapsed() < std::time::Duration::from_secs(5) {
            return;
        }
        if !matches!(reply, Some((_, true))) {
            eprintln!("[steam-admission] cannot verify lobby={id} reply={reply:?}");
            self.steam_cancel_entry(i18n::t("无法确认房间状态，请刷新后重试").to_string());
            return;
        }
        #[cfg(feature = "unified-ffa")]
        if matches!(self.app, AppState::SteamJoin { .. }) {
            // 启动直连没有经过主菜单，先恢复本账号的归队凭据。
            self.load_unified_checkpoint();
        }
        if let Err(message) = self.steam_join_admission(id) {
            eprintln!("[steam-admission] reject before JoinLobby lobby={id}");
            self.steam_cancel_entry(i18n::t(message).to_string());
            return;
        }
        let Some(sess) = self.steam_sess.as_mut() else { return };
        let lobby = net_steam::steamworks::LobbyId::from_raw(id);
        let me = sess.transport.steam_id();
        let mm = sess.transport.matchmaking();
        if mm.lobby_members(lobby).iter().any(|s| s.raw() == me) {
            eprintln!("[steam] 归队前发现本端仍在厅内（幽灵成员）→ 先退厅再重入");
            mm.leave_lobby(lobby);
        }
        match sess.start_join_by_id(id, STEAM_LOBBY_JOIN_BEATS, STEAM_LOBBY_JOIN_ATTEMPTS) {
            Ok(()) => self.steam_lobby_pending = Some(SteamLobbyPending::Join { inspect: None }),
            Err(err) => self.steam_cancel_entry(err.to_string()),
        }
    }

    /// 每帧推进进行中的大厅操作（S12）：须先 `run_callbacks` 泵出 steamworks 回调，再 `tick_lobby`。
    /// 完成（返回 `Done`）即落地进房或退回菜单。在 `update` 顶部、`steam_in_lobby` 检查之前调用。
    #[cfg(feature = "steam")]
    fn steam_poll_lobby_pending(&mut self, ctx: &mut Context) {
        if let Some(SteamLobbyPending::Join { inspect: Some((id, since)) }) = self.steam_lobby_pending {
            self.steam_poll_entry_check(id, since);
            return;
        }
        let prog = match self.steam_sess.as_mut() {
            Some(sess) => sess.tick_lobby(),
            None => net_steam::session::LobbyProgress::Idle,
        };
        match prog {
            net_steam::session::LobbyProgress::Done(Ok(lobby)) => {
                self.finish_enter_steam_mode(ctx, lobby);
            }
            net_steam::session::LobbyProgress::Done(Err(e)) => {
                eprintln!("[steam] lobby op failed: {e:?}");
                let timed_out = e.kind() == std::io::ErrorKind::TimedOut;
                // 失败后给 Y 加冷却：连发 `JoinLobby` 会被 Steam 直接拒（速率限制）。
                self.steam_rejoin_retry_at =
                    ctx.time.time_since_start().as_secs_f64() + STEAM_REJOIN_RETRY_COOLDOWN;
                // 超时（非 Steam 明确拒绝）：**不要**判定上一局已结束，保留会话/提示，让用户可再按 Y 重试。
                if timed_out {
                    // 清掉“本次归队目标”：避免用户改而建房/加入其它房时被误当归队处理（按 Y 会重新置位）。
                    self.steam_rejoin_target = None;
                    self.steam_lobby_error = Some(i18n::t("连接超时，请重试").to_string());
                    self.menu_hint = i18n::t("连接超时，可按 Y 重试").to_string();
                    self.steam_lobby_pending = None;
                    self.steam_lobby_pending_since = None;
                    self.app = AppState::MainMenu;
                    self.steam_lobby_menu = true;
                    self.steam_lobby_create = false;
                    self.steam_lobby_list = false;
                    self.steam_in_lobby = false;
                    self.refresh_rejoin_prompt();
                    return;
                }
                // 失败提示上屏：返回大厅菜单后用红字展示，避免只 eprintln 用户看不到。
                self.steam_lobby_error = Some(i18n::tf("加入失败：{err}", &[("err", e.to_string())]));
                // 若本次是「重新加入上一局」尝试失败：先看**大厅是否还在**（加入被拒 ≠ 房已散）——
                // 房间还在（matchkey 匹配）时多为“满员/名额未释放（幽灵成员）”，不该判该局结束。
                if let Some(rj) = self.steam_rejoin_target.take() {
                    let note = self.steam_lobby_membership_note(rj.lobby_id);
                    eprintln!("[steam-rejoin] 归队被拒：lobby={} {note}", rj.lobby_id);
                    let lobby = net_steam::steamworks::LobbyId::from_raw(rj.lobby_id);
                    let still_alive = self
                        .steam_transport()
                        .and_then(|t| t.matchmaking().lobby_data(lobby, net_steam::session::MATCH_KEY))
                        .as_deref()
                        == Some(net_steam::session::MATCH_VALUE);
                    if still_alive {
                        self.menu_hint = i18n::t("房间仍在，稍后可再按 Y 重试").to_string();
                    } else {
                        // H1/H2：归队尝试失败且大厅已关 ⇒ 该局标 ended（不删历史），并**回退到上一条活跃**。
                        rejoin::mark_ended(&rejoin::default_path(), rj.lobby_id);
                        #[cfg(feature = "unified-ffa")]
                        self.forget_unified_return(rj.lobby_id);
                        self.menu_hint = i18n::t("上一局已结束").to_string();
                    }
                    self.refresh_rejoin_prompt();
                }
                self.steam_lobby_pending = None;
                self.steam_lobby_pending_since = None;
                // 收回主菜单态（CLI 直通时 app 是 SteamHost/SteamJoin，不清回会有崩溃/黑屏风险）。
                self.app = AppState::MainMenu;
                self.steam_lobby_menu = true;
                self.steam_lobby_create = false;
                self.steam_lobby_list = false;
                self.steam_in_lobby = false;
            }
            net_steam::session::LobbyProgress::Pending | net_steam::session::LobbyProgress::Idle => {}
        }
    }

    /// 大厅操作完成后的落地（S12）：建 lockstep / 世界 / 战绩，并停在「房间/就绪界面」。
    /// `lobby` 已由 `tick_lobby` 的 `finalize_lobby` 写入 `sess.lobby` / `sess.table`。
    #[cfg(feature = "steam")]
    fn finish_enter_steam_mode(&mut self, ctx: &mut Context, lobby: net_steam::steamworks::LobbyId) {
        let Some(kind) = self.steam_lobby_pending.take() else {
            return;
        };
        let created_from_menu = matches!(kind, SteamLobbyPending::Host { from_menu: true, .. });
        // 再检查实际加入的房号，覆盖开局与 JoinLobby 交错、自动匹配等情况。
        let rejoin = if matches!(kind, SteamLobbyPending::Join { .. }) {
            #[cfg(feature = "unified-ffa")]
            if matches!(self.app, AppState::SteamJoin { .. }) {
                self.load_unified_checkpoint();
            }
            match self.steam_join_admission(lobby.raw()) {
                Ok(ticket) => ticket.cloned(),
                Err(message) => {
                    eprintln!("[steam-admission] reject at LobbyEnter lobby={}", lobby.raw());
                    if let Some(sess) = self.steam_sess.as_mut() {
                        sess.reject_lobby();
                    }
                    self.steam_cancel_entry(i18n::t(message).to_string());
                    return;
                }
            }
        } else {
            None
        };
        self.steam_rejoin_target = None;
        self.steam_replay_chat_advertised = false;
        let seed = 20260812u64;
        let res = (|| -> std::io::Result<()> {
            let advertise_chat = !cfg!(feature = "unified-ffa") && self.replay_chat_recording_enabled();
            // Borrow the menu session for all fallible checks. Only transfer it after acceptance.
            let sess = self
                .steam_sess
                .as_mut()
                .ok_or_else(|| std::io::Error::other("steam 会话丢失"))?;
            let n: usize;
            match kind {
                SteamLobbyPending::Host { players, .. } => {
                    sess.host_set_room_info(
                        Some(self.room_meta.name.as_str()),
                        Some(self.room_meta.note.as_str()),
                    )?;
                    // 写入联机兼容版本：加入者/房间列表据此过滤不同版本的游戏（避免 desync）。
                    sess.host_set_version(game_core::PROTOCOL_VERSION)?;
                    sess.host_set_rounds(self.match_rounds)?;
                    sess.host_set_learn(self.match_learn_secs)?;
                    sess.host_set_starting_gold(self.match_starting_gold)?;
                    sess.host_set_gold_per_round(self.match_gold_per_round)?;
                    sess.host_set_mode(self.match_mode)?;
                    sess.host_set_regen(self.match_regen)?;
                    // 房间设置整体写入（单键）；任何改动都会替换该键，供加入者整体对齐。
                    self.match_cfg.game_mode = self.match_mode;
                    self.match_cfg.base_regen = self.match_regen;
                    let rules = self.match_cfg.to_meta_string();
                    sess.host_set_cfg(&rules)?;
                    self.room_rules = steam::room_edit::RoomRules::published(rules);
                    if advertise_chat {
                        self.steam_replay_chat_advertised = sess.transport.matchmaking()
                            .set_lobby_data(lobby, replay::CHAT_CAPTURE_LOBBY_KEY, "1");
                        if !self.steam_replay_chat_advertised {
                            eprintln!("[replay-chat] lobby notification failed; capture disabled");
                        }
                    }
                    sess.prepare_transport()?;
                    self.steam_my_index = sess.my_slot();
                    self.steam_my_id = sess.transport.steam_id();
                    eprintln!("[steam-host] lobby={:?}, my slot={}", lobby.raw(), sess.my_slot());
                    let fr = sess.transport.friends();
                    let mut roster = Vec::new();
                    for (slot, id) in sess.identities() {
                        let name = fr.get_friend(net_steam::steamworks::SteamId::from_raw(id)).name();
                        roster.push((slot, name, id));
                    }
                    self.steam_roster = roster;
                    n = players.max(1) as usize;
                    let ids: Vec<Option<u64>> = sess.identities().iter().skip(1).map(|(_, v)| Some(*v)).collect();
                    let transport = self.steam_sess.take()
                        .ok_or_else(|| std::io::Error::other("steam 会话丢失"))?.into_transport();
                    let mut host_ls = net::lockstep::HostLockstep::new(transport, n, true);
                    host_ls.set_client_identities(&ids);
                    self.steam_host_ls = Some(host_ls);
                    self.steam_cli_ls = None;
                    self.app = AppState::SteamHost { players };
                }
                SteamLobbyPending::Join { .. } => {
                    // 版本校验：不同 `PROTOCOL_VERSION` 的房一律拒绝（避免协议/模拟不兼容导致 desync）。
                    // 旧房未写版本 = None → 视为不兼容（改前构建没有该元数据）。
                    let host_ver = sess.lobby_version();
                    if host_ver != Some(game_core::PROTOCOL_VERSION) {
                        let msg = format!(
                            "房间版本不兼容（房主 {:?}，本端 {}），已拒绝加入",
                            host_ver,
                            game_core::PROTOCOL_VERSION
                        );
                        eprintln!("[steam-join] {msg}");
                        return Err(std::io::Error::other(msg));
                    }
                    // finalize_lobby 在实际入房后调用 GetLobbyOwner，不沿用搜索列表里的旧房主。
                    use steam::room_edit::JoinRole;
                    let lobby_owner = sess.host_steam_id().unwrap_or(0);
                    let members = net_steam::session::lobby_member_ids(&sess.transport, lobby.raw());
                    let Some(role) = steam::room_edit::join_role(
                        lobby_owner, sess.transport.steam_id(), members, rejoin.as_ref(),
                    ) else {
                        return Err(std::io::Error::other(i18n::t("无法确定新主机，已返回主菜单").to_string()));
                    };
                    sess.prepare_transport()?;
                    self.steam_my_id = sess.transport.steam_id();
                    // 首读可能缺失或不完整。只用当前房间的单键值和默认值临时展示。
                    let fallback = MatchConfig {
                        total_rounds: sess.lobby_rounds().unwrap_or(STEAM_DEFAULT_ROUNDS),
                        between_rounds_time_secs: sess.lobby_learn().unwrap_or(STEAM_DEFAULT_LEARN_SECS) as f64,
                        starting_gold: sess.lobby_starting_gold().unwrap_or(STEAM_DEFAULT_STARTING_GOLD),
                        gold_per_round: sess.lobby_gold_per_round().unwrap_or(STEAM_DEFAULT_GOLD_PER_ROUND),
                        game_mode: sess.lobby_mode().unwrap_or(1),
                        base_regen: sess.lobby_regen().unwrap_or(STEAM_DEFAULT_REGEN),
                        ..MatchConfig::default()
                    };
                    self.match_cfg = self.room_rules.join(sess.lobby_cfg(), fallback);
                    if self.room_rules.has_rules() {
                        eprintln!("[cfg] 已对齐 host 房间设置（{} 字节）", self.match_cfg.to_meta_string().len());
                    } else {
                        eprintln!("[cfg] 未读到完整设置串，暂用本房间单项设置和默认值");
                    }
                    if matches!(role, JoinRole::Inherit(_))
                        && (!self.room_rules.has_rules() || !sess.transport.servers_online())
                    {
                        return Err(std::io::Error::other(i18n::t("无法确认房间状态，请刷新后重试").to_string()));
                    }
                    let sess = self.steam_sess.take().ok_or_else(|| std::io::Error::other("steam 会话丢失"))?;
                    self.sync_room_rule_fields();
                    match role {
                        JoinRole::Inherit(table) => {
                            self.room_meta.player_limit = table.total_players().max(2) as u32;
                            n = self.steam_inherit_waiting_room(sess.into_transport(), lobby.raw(), &table);
                            eprintln!("[steam-room] inherited waiting room at LobbyEnter lobby={}", lobby.raw());
                        }
                        JoinRole::Follow(host_id) => {
                            if rejoin.is_some() {
                                eprintln!("[steam-rejoin] lobby_owner={lobby_owner} recovery_host={host_id}");
                            }
                            self.steam_my_index = sess.my_slot();
                            let fr = sess.transport.friends();
                            self.steam_roster = sess.identities().into_iter().map(|(slot, id)| {
                                let name = fr.get_friend(net_steam::steamworks::SteamId::from_raw(id)).name();
                                (slot, name, id)
                            }).collect();
                            n = self.steam_roster.len().max(2);
                            self.steam_cli_ls = Some(net::lockstep::ClientLockstep::new(
                                sess.into_transport(),
                                self.steam_my_index,
                                net::transport::Peer::Steam { id: host_id, conn: None },
                            ));
                            self.steam_host_ls = None;
                            self.app = AppState::SteamJoin { lobby_id: None };
                        }
                    }
                }
            }
            // Establish a per-room fallback. Clients refresh the actual limit
            // from the lobby before advertising presence or taking over.
            self.room_meta.player_limit = n as u32;
            self.world = game_core::world::World::new(n.max(1) as u32, seed);
            self.world.configure_mode(self.match_mode);
        self.world.configure_shrink(self.match_cfg.shrink_delay_secs, self.match_cfg.shrink_total_secs);
            self.world.configure_regen(self.match_regen);
            self.world.configure_mults(self.match_cfg.damage_mult, self.match_cfg.knockback_mult, self.match_cfg.lava_damage_mult);
            self.world.configure_terrain(self.match_cfg.pillar_mode, self.match_cfg.ice_mode);
            self.meta = game_core::meta::MatchState::new(
                self.match_config(),
                &(0..n.max(1)).map(|i| i as u32).collect::<Vec<u32>>(),
                8,
            );
            Ok(())
        })();
        if let Err(e) = res {
            eprintln!("[steam-menu] failed to enter steam mode: {e:?}");
            if let Some(sess) = self.steam_sess.as_mut() {
                sess.reject_lobby();
            }
            self.steam_lobby_id = None;
            self.steam_replay_chat_advertised = false;
            if rejoin.is_some() {
                self.refresh_rejoin_prompt();
            }
            self.steam_lobby_error = Some(i18n::tf("进入房间失败：{err}", &[("err", e.to_string())]));
            self.app = AppState::MainMenu;
            self.steam_lobby_menu = true;
            self.steam_lobby_create = false;
            self.steam_lobby_list = false;
            self.steam_in_lobby = false;
            self.steam_lobby_pending = None;
            self.steam_lobby_pending_since = None;
            return;
        }
        // 进入房间/就绪界面（无需再手动输入房间号）。
        if created_from_menu {
            self.remember_host_rules();
        }
        self.steam_lobby_error = None;
        self.steam_lobby_id = Some(lobby.raw());
        // 客户端进房第一帧也不能沿用本地建房草稿。房主保留自己创建的内容。
        self.steam_sync_room_meta();
        self.steam_room_clock = steam::room_time::RoomClock::enter(ctx.time.time_since_start());
        self.steam_rejoin_probe = Default::default();
        self.steam_lobby_pending_since = None;
        self.steam_lobby_menu = false;
        self.steam_in_lobby = true;
        self.steam_active = true;
        self.steam_local_ready = false;
        self.clear_room_ready_view();
        self.pre_game_config = false; // 由房间就绪 → StartConfig → true
        self.net_cfg = NetCfgSync::Idle;
        self.net_link = None;
        self.net_host = None;
        self.net_host_ls = None;
        self.conn_dropped = false;
        self.desync_detected = false;
        self.reconnect_attempting = false;
        self.host_frame_count = 0;
        self.steam_cli_stale_ticks = 0;
        self.steam_last_host_pkt_at = 0.0;
        self.steam_last_online_bcast_at = 0.0;
        self.steam_last_sent_cfg.clear();
        self.steam_cfg_wait_since = 0.0;
        self.steam_participants = Vec::new();
        self.steam_online = Vec::new();
        self.steam_migrating = false;
        self.steam_migrate_ticks = 0;
        self.steam_new_host_id = 0;
        self.steam_migration_origin = None;
        self.steam_host_broadcasting_takeover = false;
        // 邀请面板/好友列表状态复位；进房后立刻上报一次 Rich Presence（好友可一键加入）。
        self.steam_friend_list = false;
        self.steam_friends = Vec::new();
        self.steam_friend_selection = 0;
        self.steam_friend_hint = String::new();
        self.steam_played_with = Vec::new(); // 新房间：重新标记「近期一起玩过」
        self.steam_presence_text = String::new(); // 强制立即写（不节流）
        self.steam_presence_last = -999.0;
        // 会话已被消费（成功），下次回主菜单允许再初始化一次。
        self.steam_session_tried = false;
        // 新一场：允许重新上报战绩（进新房间的入口）。
        self.steam_stats_attempt = Default::default();
        self.steam_stats_snapshot = None;
        self.steam_toast = (String::new(), 0.0);
        if let Some(rj) = rejoin.as_ref() {
            // R5c：归队——跳过就绪界面，直接进入「归队握手」（等 host 快照重建 world+meta）。
            self.steam_rejoin_prompt = None;
            self.steam_in_lobby = false;
            self.steam_rejoin_handshaking = true;
            self.steam_rejoin_ticks = 0;
            self.steam_participants = rj.participants.clone();
            self.steam_online = rj.participants.clone();
            self.steam_my_index = rj
                .participants
                .iter()
                .position(|&x| x == rj.my_steam_id)
                .unwrap_or(0) as u8;
            eprintln!("[steam-rejoin] joined lobby, start handshake (lobby={})", rj.lobby_id);
            #[cfg(feature = "unified-ffa")]
            if self.unified_away.is_some() {
                self.begin_unified_return(rj, ctx.time.time_since_start().as_secs_f64());
                return;
            }
        }
        // 新会话：判活计时从“现在”开始（若 3s 内没收到 host 包/权威帧则判掉线）；
        // 注意这里的“现在”——不能置 0.0（= 不启用），否则首包丢失时会永远不判掉线。
        self.steam_last_host_pkt_at = ctx.time.time_since_start().as_secs_f64();
        self.steam_last_online_bcast_at = 0.0;
        self.steam_cli_stale_ticks = 0;
        self.accumulator = 0.0;
    }

    /// R5c：把已确认的对局房主写入归队历史。
    #[cfg(feature = "steam")]
    pub(crate) fn persist_rejoin_session(&self) {
        if self.unified_active() { return; }
        // A retargeted peer has no confirmed World until the handshake completes.
        if self.steam_in_lobby || self.steam_migrating || self.steam_rejoin_handshaking {
            return;
        }
        let Some(lobby_id) = self.steam_lobby_id else { return };
        let (host_id, participants) = if let Some(host) = self.steam_host_ls.as_ref() {
            let me = host.transport_ref().steam_id();
            (me, host.participant_ids(me))
        } else if let Some(client) = self.steam_cli_ls.as_ref() {
            let net::transport::Peer::Steam { id, .. } = client.host_peer() else { return };
            (id, self.steam_participants.clone())
        } else {
            return;
        };
        let room_name = self.steam_current_room_info().0;
        let s = rejoin::RejoinSession {
            lobby_id,
            match_key: net_steam::session::MATCH_VALUE.to_string(),
            my_steam_id: self.steam_my_id,
            participants,
            protocol_version: game_core::PROTOCOL_VERSION,
            saved_at_unix: unix_now(),
            ended: false,
            in_match: true,
            round: self.meta.round,
            host_id,
            room_name,
        };
        // H1：追加/就地更新到历史（不删旧条目）。
        rejoin::push(&rejoin::default_path(), &s);
        eprintln!("[steam-rejoin] persisted session for lobby {lobby_id} ({} participants)", s.participants.len());
    }

    /// R6b：旧 host（被取缔 / 自栅栏）转 client 归队——用 host 的 transport 重建 `ClientLockstep`，
    /// 连回 `new_host` 并进入归队握手（R5b：发 `ReconnectReq` 等快照重建 world+meta）。
    /// 返回是否成功进入归队；失败时调用方应回退到主菜单。
    #[cfg(feature = "steam")]
    fn steam_begin_rejoin_as_client(
        &mut self,
        host: net::lockstep::HostLockstep<net_steam::SteamTransport>,
        new_host: u64,
    ) -> bool {
        if new_host == 0 || new_host == self.steam_my_id {
            return false;
        }
        self.end_partial_steam_replay("host handed authority to another node");
        let my_index = self
            .steam_participants
            .iter()
            .position(|&x| x == self.steam_my_id)
            .unwrap_or(0) as u8;
        let transport = host.into_transport();
        let cli = net::lockstep::ClientLockstep::new(
            transport,
            my_index,
            net::transport::Peer::Steam { id: new_host, conn: None },
        );
        self.steam_cli_ls = Some(cli);
        self.steam_host_ls = None;
        self.app = AppState::SteamJoin { lobby_id: None };
        self.steam_active = true;
        self.steam_in_lobby = false;
        self.steam_my_index = my_index;
        self.steam_rejoin_handshaking = true;
        self.steam_rejoin_ticks = 0;
        self.steam_new_host_id = new_host;
        self.steam_migrating = false;
        self.steam_migration_origin = None;
        eprintln!("[steam-rejoin] host stepping down -> rejoin as client to new host {new_host} (my_index={my_index})");
        true
    }

    /// R7：当前是否处于暂停（host 看 HostLockstep，client 看广播视图）。
    #[cfg(feature = "steam")]
    fn steam_paused_now(&self) -> bool {
        if let Some(h) = self.steam_host_ls.as_ref() {
            h.is_paused()
        } else if let Some(c) = self.steam_cli_ls.as_ref() {
            c.pause_view().paused
        } else {
            false
        }
    }

    #[cfg(feature = "steam")]
    fn steam_send_pending_pause(&mut self, cli: &mut net::lockstep::ClientLockstep<net_steam::SteamTransport>) {
        if let Some(want) = self.pause_pending.take() {
            let result = cli.send_pause_req(self.steam_my_id, !want);
            if self.net_diag {
                eprintln!("[steam-pause] sent request want_pause={want} config={:?} result={result:?}", self.net_cfg);
            }
        }
    }

    /// client：记下“刚收到 host 包/权威帧”的墙钟时间（时间判活，见 `STEAM_HOST_SILENT_SECS`）；
    /// 同时清零旧帧数计数（UI/诊断仍用它：`steam_cli_stale_ticks / 60` ≈ 秒）。
    #[cfg(feature = "steam")]
    fn steam_note_host_alive(&mut self, now: f64) {
        self.steam_cli_stale_ticks = 0;
        self.steam_last_host_pkt_at = now;
    }

    #[cfg(feature = "steam")]
    fn steam_host_timeout(&mut self, now: f64, received: bool, local_online: bool, track_stale_ticks: bool) -> Option<f64> {
        if received || !local_online || self.steam_last_host_pkt_at <= 0.0 {
            self.steam_note_host_alive(now);
            return None;
        }
        if track_stale_ticks {
            self.steam_cli_stale_ticks = self.steam_cli_stale_ticks.saturating_add(1);
        } else {
            self.steam_cli_stale_ticks = 0;
        }
        let elapsed = now - self.steam_last_host_pkt_at;
        host_silence_timed_out(elapsed).then_some(elapsed)
    }

    /// #4 诊断：暂停状态发生变化时打一行日志（host 与 client 共用）。
    #[cfg(feature = "steam")]
    fn steam_pause_log_tick(&mut self) {
        let p = self.steam_paused_now();
        if p != self.steam_pause_logged {
            let v = self.steam_pause_view();
            eprintln!(
                "[steam-pause] paused={} by={} resume_in={} (host={})",
                p,
                v.by,
                v.resume_in,
                self.steam_host_ls.is_some()
            );
            self.steam_pause_logged = p;
        }
    }

    /// R7：暂停状态视图（host/client 统一口径）。
    #[cfg(feature = "steam")]
    fn steam_pause_view(&self) -> net::lockstep::PauseView {
        if let Some(h) = self.steam_host_ls.as_ref() {
            h.pause_view()
        } else if let Some(c) = self.steam_cli_ls.as_ref() {
            c.pause_view().clone()
        } else {
            net::lockstep::PauseView::default()
        }
    }

    /// R7d：按 SteamID 取显示名（房间名单优先，回退「玩家 #id」）。
    #[cfg(feature = "steam")]
    fn steam_name_of(&self, id: u64) -> String {
        if let Some((_, name, _)) = self.steam_roster.iter().find(|(_, _, i)| *i == id) {
            if !name.is_empty() {
                return name.clone();
            }
        }
        i18n::tf("玩家 #{id}", &[("id", id.to_string())])
    }

    /// R7：本端（我的 steam id）剩余暂停次数。
    #[cfg(feature = "steam")]
    fn steam_pause_remaining_mine(&self) -> u8 {
        self.steam_pause_view()
            .remaining
            .iter()
            .find(|(id, _)| *id == self.steam_my_id)
            .map(|(_, b)| *b)
            .unwrap_or(self.match_cfg.pause_budget)
    }

    /// R7：按暂停键→弹确认框（防误触）；额度用尽直接提示。
    #[cfg(feature = "steam")]
    fn steam_pause_try_open(&mut self, ctx: &Context) {
        if !self.bind_just(ctx, local_settings::BindAction::Pause) {
            return;
        }
        let paused = self.steam_paused_now();
        if !paused && self.match_cfg.pause_budget == 0 {
            let now = ctx.time.time_since_start().as_secs_f64();
            self.pause_toast = (i18n::t("本局已禁用暂停").to_string(), now + 2.5);
            return;
        }
        if !paused && self.steam_pause_remaining_mine() == 0 {
            let now = ctx.time.time_since_start().as_secs_f64();
            self.pause_toast = (i18n::t("暂停次数已用尽").to_string(), now + 2.5);
            return;
        }
        self.pause_confirm = true;
    }

    /// R7：暂停确认框的按键处理（Esc/再次按暂停键=取消，回车/=确认）；确认后置 `pause_pending`。
    #[cfg(feature = "steam")]
    fn pause_confirm_update(&mut self, ctx: &Context, menu_keys: &MatchMenuKeys) {
        let pause_key = self.bind_just(ctx, local_settings::BindAction::Pause);
        let confirm = menu_keys.enter || keys::confirm_just(ctx);
        match resolve_pause_confirm_key(menu_keys.escape, pause_key, confirm) {
            PauseConfirmKey::Cancel => self.pause_confirm = false,
            PauseConfirmKey::Confirm => {
                self.pause_confirm = false;
                let want = !self.steam_paused_now(); // true=请求暂停
                eprintln!(
                    "[steam-pause] confirm -> request want={} (host={})",
                    want,
                    self.steam_host_ls.is_some()
                );
                self.pause_pending = Some(want);
            }
            PauseConfirmKey::Ignore => {}
        }
    }

    /// R7：暂停覆盖层（确认框 / 暂停中 / 恢复倒计时）。
    #[cfg(feature = "steam")]
    fn draw_pause_overlay(&self, canvas: &mut Canvas, ctx: &Context) -> GameResult {
        let (sw, sh) = ui::view_size(ctx);
        let cx = sw / 2.0;
        let v = self.steam_pause_view();
        if !self.pause_confirm {
            let dim = Mesh::new_rectangle(
                &ctx.gfx,
                DrawMode::fill(),
                graphics::Rect::new(0.0, 0.0, sw, sh),
                Color::from_rgba(8, 8, 12, 170),
            )?;
            canvas.draw(&dim, graphics::DrawParam::new());
        }
        let key = self.local_settings.bind_key(local_settings::BindAction::Pause).label();
        // C2'：换主机**系统暂停**（`by == 0`）——文案/提示与玩家暂停不同。
        let handover = v.paused && v.by == 0;
        let pauser = if v.by == self.steam_my_id {
            i18n::t("你").to_string()
        } else {
            self.steam_name_of(v.by)
        };
        let need = if handover { v.total.saturating_sub(v.present) } else { 0 };
        let status = if self.pause_confirm {
            if handover && need > 0 {
                // 软门禁：未就绪时仍可恢复，但先二次确认（仍是同一个确认框，只换文案）。
                i18n::tf("仍有 {n} 人未回到本局，仍要恢复？（回车确认 / Esc 取消）", &[("n", need.to_string())])
            } else if self.steam_paused_now() {
                i18n::t("恢复本局？（回车确认 / Esc 取消）").to_string()
            } else {
                i18n::t("暂停本局？（回车确认 / Esc 取消）").to_string()
            }
        } else if v.resume_in > 0 {
            let secs = ((v.resume_in as f32) / 60.0).ceil() as u32;
            i18n::tf("{n} 秒后恢复…", &[("n", secs.to_string())])
        } else if handover {
            i18n::t("房主已更换，本局已暂停").to_string()
        } else {
            i18n::tf("{by} 暂停了本局", &[("by", pauser)])
        };
        let col = if self.pause_confirm { Color::from_rgb(255, 210, 140) } else { Color::from_rgb(255, 190, 90) };
        draw_text(canvas, ctx, &status, 34.0, col, Point2 { x: cx, y: sh * 0.40 }, true)?;
        // 换主机暂停：第二行显示“等待玩家连接 x/y”（就绪数由 host 在 PauseState 里带过来）。
        if handover && !self.pause_confirm && v.resume_in == 0 {
            let line = i18n::tf(
                "等待玩家连接：{n}/{m}",
                &[("n", v.present.to_string()), ("m", v.total.to_string())],
            );
            let c = if need == 0 { Color::from_rgb(150, 230, 170) } else { Color::from_rgb(230, 200, 150) };
            draw_text(canvas, ctx, &line, 22.0, c, Point2 { x: cx, y: sh * 0.40 + 44.0 }, true)?;
        }
        if !self.pause_confirm && v.resume_in == 0 {
            let hint = if handover && need > 0 {
                i18n::tf("按 {key} 恢复（仍有 {n} 人未回）", &[("key", key.clone()), ("n", need.to_string())])
            } else {
                i18n::tf("按 {key} 可请求恢复（任何人）", &[("key", key.clone())])
            };
            draw_text(canvas, ctx, &hint, 20.0, Color::from_rgb(180, 210, 240), Point2 { x: cx, y: sh * 0.40 + 52.0 }, true)?;
        }
        // R7d：各参与者剩余次数（名字 + 剩余；本端排在前面并标注「你」）。
        let mut entries: Vec<(u64, u8)> = v.remaining.clone();
        entries.sort_by_key(|(id, _)| if *id == self.steam_my_id { (0u8, 0u64) } else { (1, *id) });
        let list = entries
            .iter()
            .map(|(id, left)| {
                if *id == self.steam_my_id {
                    format!("{} {left}", i18n::t("你"))
                } else {
                    format!("{} {left}", self.steam_name_of(*id))
                }
            })
            .collect::<Vec<_>>()
            .join("  ·  ");
        if !list.is_empty() {
            draw_text(canvas, ctx, &i18n::tf("剩余暂停：{list}", &[("list", list)]), 19.0, Color::from_rgb(170, 176, 190), Point2 { x: cx, y: sh * 0.40 + 84.0 }, true)?;
        }
        Ok(())
    }

    fn close_settings_panels(&mut self) {
        self.settings_open = false;
        self.audition_scene = None;
        self.workshop_open = false;
        self.keybinds_open = false;
        self.keybinds_capture = false;
    }

    /// 设置界面键鼠输入：↑↓ 选择、←→ 调值、回车/点击 调整、Esc/Q/返回 关闭。自动保存。
    fn settings_update(&mut self, ctx: &Context) {
        use ggez::input::keyboard::Key;
        use ggez::input::mouse::MouseButton;
        use winit::keyboard::NamedKey;
        if self.workshop_open {
            self.workshop_list_update(ctx);
            return;
        }
        if self.keybinds_open {
            self.keybinds_update(ctx);
            return;
        }
        let pressed = |nm: NamedKey| ctx.keyboard.is_logical_key_just_pressed(&Key::Named(nm));
        let q = ctx.keyboard.is_logical_key_just_pressed(&Key::Character("q".into()))
            || ctx.keyboard.is_logical_key_just_pressed(&Key::Character("Q".into()));
        let n = SETTINGS_ROWS.len();

        let mut clicked: Option<usize> = None;
        let mut back = false;
        if ctx.mouse.button_just_pressed(MouseButton::Left) {
            let m = ui::mouse_design(ctx);
            for a in self.settings_hitboxes.hits_at(m) {
                match a {
                    SettingsAction::Row(i) => clicked = Some(i),
                    SettingsAction::Back => back = true,
                }
            }
        }

        if back || q || pressed(NamedKey::Escape) {
            self.close_settings_panels();
            self.audio.play(audio::AudioCue::UiCancel);
            return;
        }

        let mut moved = false;
        if pressed(NamedKey::ArrowUp) {
            self.settings_row = (self.settings_row + n - 1) % n;
            moved = true;
        }
        if pressed(NamedKey::ArrowDown) {
            self.settings_row = (self.settings_row + 1) % n;
            moved = true;
        }
        if moved {
            self.audio.play(audio::AudioCue::UiMove);
        }
        if let Some(i) = clicked {
            self.settings_row = i;
        }
        // 键盘/点击移动后保持当前行在可见窗口内（滚轮另见 `mouse_wheel_event`）。
        self.settings_scroll =
            scroll_to_show(self.settings_row, self.settings_scroll, SETTINGS_VISIBLE, n);

        let mut delta = 0i32;
        if pressed(NamedKey::ArrowLeft) {
            delta -= 1;
        }
        if pressed(NamedKey::ArrowRight) {
            delta += 1;
        }
        let enter = pressed(NamedKey::Enter)
            || ctx.keyboard.is_logical_key_just_pressed(&Key::Character("\r".into()));
        if enter || clicked.is_some() {
            // 回车 / 点击 = 调一档（音量 +5% 且满则回 0；静音则切换）。
            self.settings_adjust(self.settings_row, 1, true);
        } else if delta != 0 {
            self.settings_adjust(self.settings_row, delta, false);
        }
    }

    /// 当前生效的语言偏好：`--lang` 命令行覆盖优先，其次本地设置。
    fn lang_pref(&self) -> i18n::LangPref {
        self.lang_override.unwrap_or(self.local_settings.lang)
    }

    /// 调整设置行并应用/保存。`wrap` = 满则回 0（点击/回车）；否则夹到 0..1（方向键）。
    fn settings_adjust(&mut self, row: usize, delta: i32, wrap: bool) {
        let Some((row_kind, _)) = SETTINGS_ROWS.get(row).copied() else { return };
        if row_kind.is_action() && !wrap {
            return;
        }
        // demo 构建：创意工坊相关行**保留可见但不可用**（比隐藏行简单，且玩家知道“买了正式版能用”）。
        // 行结构（`SETTINGS_ROWS` 定长数组 + 行号被 layout/键位索引引用）不动，只在这里早退。
        if let Some(r) = SETTINGS_ROWS.get(row).map(|r| r.0) {
            let workshop_row = matches!(
                r,
                SetRow::Workshop
                    | SetRow::PublishTarget
                    | SetRow::PublishPack
                    | SetRow::PublishReuse
                    | SetRow::PublishVisibility
                    | SetRow::PublishIconTarget
                    | SetRow::PublishIconPack
            );
            if workshop_row && !appid::workshop_enabled() {
                self.settings_flash(i18n::t("demo 版不支持创意工坊（正式版可用）").to_string());
                return;
            }
        }
        let previous_cloud_preferences = (
            self.local_settings.cam_pan_speed,
            self.local_settings.edge_scroll,
            self.local_settings.rejoin_window,
        );
        match SETTINGS_ROWS.get(row).map(|r| r.0) {
            Some(SetRow::Mute) => {
                self.local_settings.toggle_mute();
            }
            Some(SetRow::Lang) => {
                // 左右键按方向切换，点击和回车前进一档。
                // 玩家主动选择 = 清除 `--lang` 覆盖并持久化。
                let next = self.lang_pref().cycle(delta);
                self.lang_override = None;
                self.local_settings.lang = next;
                i18n::set_lang(next.resolve(self.steam_lang));
            }
            Some(SetRow::SfxPack) => {
                let ids: Vec<String> = self.sfx_pack_options().into_iter().map(|(v, _)| v).collect();
                self.local_settings.sfx_pack =
                    audio_pack::cycle_id(&ids, &self.local_settings.sfx_pack, delta);
                self.pending_audio_reload = true;
            }
            Some(SetRow::MusicPack) => {
                let ids: Vec<String> =
                    self.music_pack_options().into_iter().map(|(v, _)| v).collect();
                self.local_settings.music_pack =
                    audio_pack::cycle_id(&ids, &self.local_settings.music_pack, delta);
                self.pending_audio_reload = true;
            }
            Some(SetRow::IconPack) => {
                let ids: Vec<String> =
                    self.icon_pack_options().into_iter().map(|(v, _)| v).collect();
                self.local_settings.icon_pack =
                    icon_pack::cycle_id(&ids, &self.local_settings.icon_pack, delta);
                self.rescan_icon_packs();
            }
            Some(SetRow::Workshop) => {
                self.open_workshop_list();
            }
            Some(SetRow::PublishTarget) => {
                let ids: Vec<String> =
                    self.publish_pack_options().into_iter().map(|(v, _)| v).collect();
                self.local_settings.publish_pack =
                    audio_pack::cycle_id(&ids, &self.local_settings.publish_pack, delta);
            }
            Some(SetRow::PublishPack) => {
                #[cfg(feature = "steam")]
                {
                    self.start_workshop_publish();
                }
                #[cfg(not(feature = "steam"))]
                {
                    eprintln!("[workshop] 本构建未启用 Steam，无法发布");
                }
            }
            Some(SetRow::OpenAudioDir) => {
                self.open_audio_dir();
            }
            Some(SetRow::OpenIconDir) => {
                self.open_icon_dir();
            }
            Some(SetRow::Audition) => {
                self.audition_pack();
            }
            Some(SetRow::AuditionBgm) => {
                use audio_pack::MusicScene;
                let order = [
                    None,
                    Some(MusicScene::Menu),
                    Some(MusicScene::Lobby),
                    Some(MusicScene::Battle),
                    Some(MusicScene::Result),
                ];
                let idx = order.iter().position(|s| *s == self.audition_scene).unwrap_or(0);
                self.audition_scene = order[(idx + 1) % order.len()];
            }
            Some(SetRow::GenerateExample) => {
                self.generate_example_pack();
            }
            Some(SetRow::CamPanSpeed) => {
                // 相机平移速度：点击/回车步进 0.25，方向键按 delta 微调；夹紧 0.25..=3.0。
                let step = if wrap { 0.25 } else { delta as f32 * 0.25 };
                self.local_settings.cam_pan_speed =
                    local_settings::clamp_cam_pan_speed(self.local_settings.cam_pan_speed + step);
            }
            Some(SetRow::Resolution) => {
                // 分辨率：循环切档（含自适应）；下一帧按需应用窗口尺寸。
                // 全屏时分辨率跟随显示器，此行无效（给出提示）。
                if self.local_settings.fullscreen.is_fullscreen() {
                    self.settings_flash(i18n::t("全屏时分辨率跟随显示器").to_string());
                } else {
                    self.local_settings.window_resolution =
                        self.local_settings.window_resolution.cycle(delta);
                    self.pending_display_apply = true;
                }
            }
            Some(SetRow::Fullscreen) => {
                // 全屏模式：循环切档（窗口化/无边框/独占）；下一帧应用。
                self.local_settings.fullscreen = self.local_settings.fullscreen.cycle(delta);
                self.pending_display_apply = true;
            }
            Some(SetRow::EdgeScroll) => {
                // 边缘滚屏开关（玩家自选；窗口化/全屏通用）。
                self.local_settings.edge_scroll = !self.local_settings.edge_scroll;
            }
            Some(SetRow::RejoinWindow) => {
                // 归队会话时长：循环切档（2h/12h/24h/不限）。
                self.local_settings.rejoin_window = self.local_settings.rejoin_window.cycle(delta);
            }
            Some(SetRow::RecordReplay) => {
                self.local_settings.set_record_replay(!self.local_settings.record_replay);
            }
            Some(SetRow::RecordReplayChat) => {
                self.local_settings.set_record_replay_chat(!self.local_settings.record_replay_chat);
            }
            Some(SetRow::RememberRoomRules) => {
                self.local_settings.set_remember_room_rules(!self.local_settings.remember_room_rules);
            }
            Some(SetRow::Keybinds) => {
                self.keybinds_open = true;
                self.keybinds_sel = 0;
                self.keybinds_capture = false;
                self.keybinds_msg.clear();
            }
            Some(SetRow::PublishReuse) => {
                self.local_settings.workshop_reuse = !self.local_settings.workshop_reuse;
            }
            Some(SetRow::PublishVisibility) => {
                self.local_settings.workshop_public = !self.local_settings.workshop_public;
            }
            Some(SetRow::PublishIconTarget) => {
                let ids: Vec<String> =
                    self.publish_icon_options().into_iter().map(|(v, _)| v).collect();
                self.local_settings.publish_icon_pack =
                    icon_pack::cycle_id(&ids, &self.local_settings.publish_icon_pack, delta);
            }
            Some(SetRow::PublishIconPack) => {
                #[cfg(feature = "steam")]
                {
                    self.start_workshop_publish_icon();
                }
                #[cfg(not(feature = "steam"))]
                {
                    eprintln!("[workshop] 本构建未启用 Steam，无法发布");
                }
            }
            Some(kind) => {
                // 音量行：`wrap` 时满则回 0（点击/回车步进一格）；否则按 delta 微调。
                let step = if wrap { 0.05 } else { delta as f32 * 0.05 };
                let cur = match kind {
                    SetRow::Master => self.local_settings.master_volume,
                    SetRow::Sfx => self.local_settings.sfx_volume,
                    SetRow::Music => self.local_settings.music_volume,
                    SetRow::Mute
                    | SetRow::Lang
                    | SetRow::CamPanSpeed
                    | SetRow::Resolution
                    | SetRow::Fullscreen
                    | SetRow::EdgeScroll
                    | SetRow::RejoinWindow
                    | SetRow::RecordReplay
                    | SetRow::RecordReplayChat
                    | SetRow::RememberRoomRules
                    | SetRow::SfxPack
                    | SetRow::MusicPack
                    | SetRow::IconPack
                    | SetRow::Workshop
                    | SetRow::PublishTarget
                    | SetRow::PublishPack
                    | SetRow::PublishReuse
                    | SetRow::PublishVisibility
                    | SetRow::PublishIconTarget
                    | SetRow::PublishIconPack
                    | SetRow::OpenAudioDir
                    | SetRow::OpenIconDir
                    | SetRow::Audition
                    | SetRow::AuditionBgm
                    | SetRow::GenerateExample
                    | SetRow::Keybinds => 0.0,
                };
                let mut v = cur + step;
                if wrap && v > 1.0 + 1e-4 {
                    v = 0.0;
                }
                v = v.clamp(0.0, 1.0);
                match kind {
                    SetRow::Master => self.local_settings.master_volume = v,
                    SetRow::Sfx => self.local_settings.sfx_volume = v,
                    SetRow::Music => self.local_settings.music_volume = v,
                    SetRow::Mute
                    | SetRow::Lang
                    | SetRow::CamPanSpeed
                    | SetRow::Resolution
                    | SetRow::Fullscreen
                    | SetRow::EdgeScroll
                    | SetRow::RejoinWindow
                    | SetRow::RecordReplay
                    | SetRow::RecordReplayChat
                    | SetRow::RememberRoomRules
                    | SetRow::SfxPack
                    | SetRow::MusicPack
                    | SetRow::IconPack
                    | SetRow::Workshop
                    | SetRow::PublishTarget
                    | SetRow::PublishPack
                    | SetRow::PublishReuse
                    | SetRow::PublishVisibility
                    | SetRow::PublishIconTarget
                    | SetRow::PublishIconPack
                    | SetRow::OpenAudioDir
                    | SetRow::OpenIconDir
                    | SetRow::Audition
                    | SetRow::AuditionBgm
                    | SetRow::GenerateExample
                    | SetRow::Keybinds => {}
                }
            }
            None => {}
        }
        if row_kind.is_action() {
            self.audio.play(audio::AudioCue::UiConfirm);
            return;
        }
        self.audio.apply(&self.local_settings);
        let cloud_preferences = (
            self.local_settings.cam_pan_speed,
            self.local_settings.edge_scroll,
            self.local_settings.rejoin_window,
        );
        if cloud_preferences != previous_cloud_preferences {
            self.save_cloud_settings();
        } else {
            local_settings::save(&self.local_settings_path, &self.local_settings);
        }
        self.audio.play(audio::AudioCue::UiConfirm);
    }

    /// 可用音效包选项：`(值, 显示名)`。首项为“内置”。
    fn sfx_pack_options(&self) -> Vec<(String, String)> {
        let mut v = vec![(audio_pack::PACK_BUILTIN.to_string(), i18n::t("内置").to_string())];
        for p in &self.audio_packs {
            if p.kind.has_sfx() {
                v.push((p.id.clone(), p.display()));
            }
        }
        v
    }

    /// 可用图标包选项：`(值, 显示名)`。首项为“无”（保持纯文字）。
    fn icon_pack_options(&self) -> Vec<(String, String)> {
        let mut v = vec![(icon_pack::PACK_NONE.to_string(), i18n::t("无").to_string())];
        for p in &self.icon_packs {
            v.push((p.id.clone(), p.display()));
        }
        v
    }

    /// 可用 BGM 包选项：`(值, 显示名)`。首项为“关闭”。
    fn music_pack_options(&self) -> Vec<(String, String)> {
        let mut v = vec![(audio_pack::PACK_OFF.to_string(), i18n::t("关闭").to_string())];
        for p in &self.audio_packs {
            if p.kind.has_bgm() {
                v.push((p.id.clone(), p.display()));
            }
        }
        v
    }

    /// 在选项列表中取当前值的显示名（未找到那么回退显示原 id）。
    fn pack_label(options: &[(String, String)], cur: &str) -> String {
        options
            .iter()
            .find(|(v, _)| v == cur)
            .map(|(_, label)| label.clone())
            .unwrap_or_else(|| cur.to_string())
    }

    /// 可选发布目标：`(值, 显示名)`。首项“自动（音效优先）”；其余为**本地包**（音效/BGM/都含）。
    fn publish_pack_options(&self) -> Vec<(String, String)> {
        let local = audio_pack::local_root();
        let mut v = vec![(PUBLISH_AUTO.to_string(), i18n::t("自动（音效优先）").to_string())];
        for p in &self.audio_packs {
            if audio_pack::is_under(&local, &p.root) {
                v.push((p.id.clone(), p.display()));
            }
        }
        v
    }

    /// 可选**图标包**发布目标：`(值, 显示名)`。首项“（不发布）”；其余为**本地**图标包。
    fn publish_icon_options(&self) -> Vec<(String, String)> {
        let local = icon_pack::local_root();
        let mut v = vec![(icon_pack::PACK_NONE.to_string(), i18n::t("（不发布）").to_string())];
        for p in &self.icon_packs {
            if icon_pack::is_under(&local, &p.root) {
                v.push((p.id.clone(), p.display()));
            }
        }
        v
    }

    /// 当前选中的“可查看详情”的包：包行→对应该包；发布行→发布目标。
    fn selected_pack(&self) -> Option<&audio_pack::Pack> {
        match SETTINGS_ROWS.get(self.settings_row).map(|r| r.0) {
            Some(SetRow::SfxPack) => {
                audio_pack::find(&self.audio_packs, &self.local_settings.sfx_pack)
            }
            Some(SetRow::MusicPack) => {
                audio_pack::find(&self.audio_packs, &self.local_settings.music_pack)
            }
            Some(SetRow::PublishTarget) => self.publish_target(),
            _ => None,
        }
    }

    fn settings_detail_text(&self) -> Option<String> {
        match SETTINGS_ROWS.get(self.settings_row).map(|row| row.0) {
            Some(SetRow::RememberRoomRules) => return Some(i18n::t(
                "仅在本机保存自己创建的房间规则，关闭后清除"
            ).to_owned()),
            Some(SetRow::RecordReplay) => return Some(i18n::t(if cfg!(feature = "unified-ffa") {
                "在本机保存 Steam 自由混战录像，房主和玩家均可使用"
            } else { "作为 Steam 自由混战房主时保存录像" }).to_owned()),
            Some(SetRow::RecordReplayChat) => return Some(i18n::t(if cfg!(feature = "unified-ffa") {
                "同时开启本机录像，另存本机看到的对战聊天"
            } else { "同时开启录像；开打前提示参赛者" }).to_owned()),
            _ => {}
        }
        let pack = self.selected_pack()?;
        let stems: Vec<&str> = audio::AudioCue::ALL
            .iter()
            .map(|c| c.file().trim_end_matches(".wav"))
            .collect();
        let total = stems.len();
        let n = audio_pack::sfx_coverage(&pack.root, &stems);
        let scenes = audio_pack::bgm_scenes(&pack.root);
        let author = if pack.author.is_empty() {
            "—".to_string()
        } else {
            pack.author.clone()
        };
        let scenes_txt = if scenes.is_empty() {
            "—".to_string()
        } else {
            scenes.join(", ")
        };
        Some(i18n::tf(
            "作者 {author} ｜ 音效 {n}/{total} ｜ BGM：{scenes}",
            &[
                ("author", author),
                ("n", n.to_string()),
                ("total", total.to_string()),
                ("scenes", scenes_txt),
            ],
        ))
    }

    /// 当前发布目标包：`publish_pack` 指定（且仍为本地包）优先；否则“音效包 → BGM 包”的本地包。
    #[cfg_attr(not(feature = "steam"), allow(dead_code))]
    fn publish_target(&self) -> Option<&audio_pack::Pack> {
        let local = audio_pack::local_root();
        if self.local_settings.publish_pack != PUBLISH_AUTO {
            if let Some(p) = audio_pack::find(&self.audio_packs, &self.local_settings.publish_pack) {
                if audio_pack::is_under(&local, &p.root) {
                    return Some(p);
                }
            }
        }
        audio_pack::find(&self.audio_packs, &self.local_settings.sfx_pack)
            .filter(|p| audio_pack::is_under(&local, &p.root) && p.kind.has_sfx())
            .or_else(|| {
                audio_pack::find(&self.audio_packs, &self.local_settings.music_pack)
                    .filter(|p| audio_pack::is_under(&local, &p.root) && p.kind.has_bgm())
            })
    }

    /// 当前**图标包**发布目标：`publish_icon_pack` 指定（且仍为本地包）；未指定/非本地 → `None`。
    #[cfg_attr(not(feature = "steam"), allow(dead_code))]
    fn publish_icon_target(&self) -> Option<&icon_pack::IconPack> {
        if self.local_settings.publish_icon_pack == icon_pack::PACK_NONE {
            return None;
        }
        let local = icon_pack::local_root();
        icon_pack::find(&self.icon_packs, &self.local_settings.publish_icon_pack)
            .filter(|p| icon_pack::is_under(&local, &p.root))
    }

    /// 重扫图标包并应用当前设置选择（启动 / 改设置 / 打开设置时调用）。
    fn rescan_icon_packs(&mut self) {
        self.icon_packs = icon_pack::discover(&icon_pack::default_roots());
        let root = icon_pack_root(&self.local_settings, &self.icon_packs);
        self.icon_bank.set_pack(root);
    }

    /// 在 Steam 覆盖层打开本作创意工坊页（订阅音频包）。非 Steam 构建只记日志。
    fn open_workshop(&self) {
        #[cfg(feature = "steam")]
        {
            self.steam_open_workshop();
        }
        #[cfg(not(feature = "steam"))]
        {
            eprintln!("[workshop] 本构建未启用 Steam（需 --features client/steam）");
        }
    }

    /// 刷新创意工坊订阅计数缓存（打开设置时调一次，避免每帧调 Steam API）。
    fn refresh_workshop_counts(&mut self) {
        #[cfg(feature = "steam")]
        {
            self.workshop_counts = self.steam_subscribed_counts();
        }
        #[cfg(not(feature = "steam"))]
        {
            self.workshop_counts = None;
        }
    }

    /// 打开本地音频包目录（不存在则创建），写一份说明并交给系统文件管理器。
    fn open_audio_dir(&self) {
        match audio_pack::ensure_local_root() {
            Ok(root) => {
                let stems: Vec<&str> = audio::AudioCue::ALL
                    .iter()
                    .map(|c| c.file().trim_end_matches(".wav"))
                    .collect();
                if let Err(e) = audio_pack::write_readme(&root, &stems) {
                    eprintln!("[audio] 写说明文件失败（忽略）：{e}");
                }
                open_in_file_manager(&root);
            }
            Err(e) => eprintln!("[audio] 创建音频包目录失败：{e}"),
        }
    }

    /// 打开本地图标包目录（不存在则创建），写说明/键名清单并交给系统文件管理器。
    fn open_icon_dir(&self) {
        match icon_pack::ensure_local_root() {
            Ok(root) => {
                if let Err(e) = icon_pack::write_readme(&root) {
                    eprintln!("[icon] 写说明文件失败（忽略）：{e}");
                }
                open_in_file_manager(&root);
            }
            Err(e) => eprintln!("[icon] 创建图标包目录失败：{e}"),
        }
    }

    /// 试听当前选中的音效包（播一个代表性 cue）。
    fn audition_pack(&mut self) {
        self.audio.play(audio::AudioCue::CombatHit);
    }

    /// 购买/升级：全局确认键（`=`/回车）+ 自定义绑定。
    fn confirm_just(&self, ctx: &Context) -> bool {
        keys::confirm_just(ctx) || self.bind_just(ctx, local_settings::BindAction::Buy)
    }

    /// 卖出/取消：只走自定义绑定（默认 `退格`，可在「按键设置」改）。
    fn sell_just(&self, ctx: &Context) -> bool {
        self.bind_just(ctx, local_settings::BindAction::Sell)
    }

    /// 静音：只走自定义绑定（默认 `F10`）。
    fn mute_just(&self, ctx: &Context) -> bool {
        // A global Enter binding must not also fire when opening chat with Shift+Enter.
        #[cfg(feature = "steam")]
        if self.lobby_chat.claims_binding(self.frame, self.local_settings.key_mute) {
            return false;
        }
        self.bind_just(ctx, local_settings::BindAction::Mute)
    }

    /// 某可绑动作是否刚按下（字符键 / 命名键统一判定；未绑定恒为 false）。
    fn bind_just(&self, ctx: &Context, a: local_settings::BindAction) -> bool {
        use ggez::input::keyboard::Key;
        match self.local_settings.bind_key(a) {
            local_settings::BindKey::Char(c) => self.char_just(ctx, &c.to_string()),
            local_settings::BindKey::Named(n) => {
                ctx.keyboard.is_logical_key_just_pressed(&Key::Named(named_key(n)))
            }
            local_settings::BindKey::Unbound => false,
        }
    }

    /// 同 `bind_just`，但取“按住”状态（停止移动需持续生效）。
    fn bind_pressed(&self, ctx: &Context, a: local_settings::BindAction) -> bool {
        use ggez::input::keyboard::Key;
        match self.local_settings.bind_key(a) {
            local_settings::BindKey::Char(c) => Self::char_pressed(ctx, &c.to_string()),
            local_settings::BindKey::Named(n) => {
                ctx.keyboard.is_logical_key_pressed(&Key::Named(named_key(n)))
            }
            local_settings::BindKey::Unbound => false,
        }
    }

    /// 购买/升级提示：`[当前键 / 回车]`（跟随自定义绑定）。
    fn confirm_hint(&self) -> String {
        let key = self.local_settings.bind_key(local_settings::BindAction::Buy);
        if key.is_unbound() {
            return String::new();
        }
        i18n::tf("[{key} / 回车]", &[("key", key.label())])
    }

    /// 卖出提示：`[当前键]`（跟随自定义绑定；已解除绑定则不显示）。
    fn sell_hint(&self) -> String {
        let key = self.local_settings.bind_key(local_settings::BindAction::Sell);
        if key.is_unbound() {
            return String::new();
        }
        format!("[{}]", key.label())
    }

    /// 该字符在学习页是否已被它用（页签 `K/L`、数字、或学习期动作的当前绑定）。
    fn learn_key_taken(&self, c: char) -> bool {
        self.learn_key_taken_excluding(None, c)
    }

    /// 同上，但忽略某个动作**自己**（用于改键时的自我判定，避免“绑回默认键也报警”）。
    fn learn_key_taken_excluding(&self, me: Option<local_settings::BindAction>, c: char) -> bool {
        use local_settings::{BindKey, BindScope};
        if LEARN_RESERVED.contains(&c) {
            return true;
        }
        let is_learn = |s: BindScope| {
            matches!(s, BindScope::Learn | BindScope::LearnSkill | BindScope::LearnShop)
        };
        local_settings::BIND_ACTIONS.iter().any(|b| {
            Some(*b) != me
                && is_learn(b.scope())
                && self.local_settings.bind_key(*b) == BindKey::Char(c)
        })
    }

    /// 键位导出文件路径（与云端 `keybinds.txt` 同格式，便于分享/备份）。
    fn keybinds_export_path(&self) -> std::path::PathBuf {
        self.local_settings_path.with_file_name("keybinds.txt")
    }

    /// 导出当前键位到 `keybinds.txt`（仅键位，不含音量/包选择）。
    fn export_keybinds(&self) -> Result<std::path::PathBuf, String> {
        let path = self.keybinds_export_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        std::fs::write(&path, self.keybinds_payload()).map_err(|e| e.to_string())?;
        Ok(path)
    }

    /// 从 `keybinds.txt` 导入键位（仅键位字段），返回实际变更的动作数。
    fn import_keybinds(&mut self) -> Result<usize, String> {
        let path = self.keybinds_export_path();
        let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let mut candidate = self.local_settings.clone();
        if candidate.apply_keybinds(&text) == 0 {
            return Err(i18n::t("文件中没有有效键位").to_owned());
        }
        if let Some((action, other)) = candidate.new_bind_conflict(&self.local_settings) {
            return Err(Self::keybind_import_conflict(&candidate, action, other));
        }
        let changed = local_settings::BIND_ACTIONS
            .iter()
            .filter(|&&a| candidate.bind_key(a) != self.local_settings.bind_key(a))
            .count();
        if changed > 0 {
            self.local_settings = candidate;
            self.save_cloud_settings();
        }
        Ok(changed)
    }

    fn keybind_import_conflict(
        candidate: &local_settings::LocalSettings,
        action: local_settings::BindAction,
        other: local_settings::BindAction,
    ) -> String {
        i18n::tf(
            "{first}与{second}都绑定了 {key}",
            &[
                ("first", Self::bind_action_label(action)),
                ("second", Self::bind_action_label(other)),
                ("key", candidate.bind_key(action).label()),
            ],
        )
    }

    /// 云同步文件名：键位 + 相机平移速度 + 边缘滚屏等**跨机偏好**
    /// （分辨率/全屏/音量/包选择等**本机相关项不同步**）。
    #[cfg_attr(not(feature = "steam"), allow(dead_code))]
    const SETTINGS_CLOUD_FILE: &str = "settings_cloud.txt";
    /// 旧版云文件名（仅含键位）；首次读取时迁移到新档名。
    #[cfg_attr(not(feature = "steam"), allow(dead_code))]
    const LEGACY_KEYBINDS_CLOUD_FILE: &str = "keybinds.txt";

    /// 仅含键位的载荷（键位导出/备份用；不含音量/包选择/显示等本机相关项）。
    fn keybinds_payload(&self) -> String {
        let keys: String = self
            .local_settings
            .skill_keys
            .iter()
            .map(|&c| local_settings::BindKey::Char(c).code())
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "skill_keys={keys}\nkey_stop={}\nkey_cam_center={}\nkey_cam_self={}\nkey_cam_follow={}\nkey_buy={}\nkey_sell={}\nkey_mute={}\nkey_pause={}\nkey_form_switch={}\nkey_shop_cat={}\n",
            self.local_settings.key_stop.code(),
            self.local_settings.key_cam_center.code(),
            self.local_settings.key_cam_self.code(),
            self.local_settings.key_cam_follow.code(),
            self.local_settings.key_buy.code(),
            self.local_settings.key_sell.code(),
            self.local_settings.key_mute.code(),
            self.local_settings.key_pause.code(),
            self.local_settings.key_form_switch.code(),
            self.local_settings.key_shop_cat.iter().map(|k| k.code()).collect::<Vec<_>>().join(",")
        )
    }

    /// 云同步载荷：键位 + 相机平移速度 + 边缘滚屏（不含音量/包选择/分辨率/全屏等本机相关项）。
    #[cfg_attr(not(feature = "steam"), allow(dead_code))]
    fn cloud_settings_payload(&self) -> String {
        format!(
            "{}cam_pan_speed={}\nedge_scroll={}\nrejoin_window={}\n",
            self.keybinds_payload(),
            self.local_settings.cam_pan_speed,
            if self.local_settings.edge_scroll { 1 } else { 0 },
            self.local_settings.rejoin_window.code()
        )
    }

    /// 保存跨机偏好和独立时间戳，有 Steam Cloud 时再上传。
    fn save_cloud_settings(&mut self) {
        self.local_settings.mark_cloud_preferences_changed();
        local_settings::save(&self.local_settings_path, &self.local_settings);
        #[cfg(feature = "steam")]
        if let Some(t) = self.steam_transport() {
            if t.cloud_enabled() {
                let ok = t.cloud_write(Self::SETTINGS_CLOUD_FILE, &self.cloud_settings_payload());
                eprintln!("[cloud] settings upload -> {ok}");
            }
        }
    }

    /// 启动时从 Steam Cloud 拉设置（云端较新则覆盖本地）。仅 Steam 构建。
    #[cfg(feature = "steam")]
    fn sync_settings_from_cloud(&mut self) {
        let Some(t) = self.steam_transport() else { return };
        if !t.cloud_enabled() {
            return;
        }
        // 新档名不存在时回退旧档名（仅键位），读后迁移到新档。
        let mut file = Self::SETTINGS_CLOUD_FILE;
        let mut cloud_ts = t.cloud_timestamp(file);
        let mut legacy = false;
        if cloud_ts <= 0 {
            let old_ts = t.cloud_timestamp(Self::LEGACY_KEYBINDS_CLOUD_FILE);
            if old_ts > 0 {
                file = Self::LEGACY_KEYBINDS_CLOUD_FILE;
                cloud_ts = old_ts;
                legacy = true;
            }
        }
        if cloud_ts <= 0 {
            // 云端无档 → 用本地上传一次建立基线
            let payload = self.cloud_settings_payload();
            let _ = t.cloud_write(Self::SETTINGS_CLOUD_FILE, &payload);
            return;
        }
        let local_ts = self.local_settings.cloud_preferences_updated_at;
        let text = if cloud_ts > local_ts {
            let Some(text) = t.cloud_read(file) else {
                eprintln!("[cloud] could not read settings (file={file})");
                return;
            };
            Some(text)
        } else {
            None
        };
        // 至此不再借用 `t`（`cloud_read` 返回拥有所有权的 `String`），以下可安全改 `self`。
        if let Some(text) = text {
            let mut candidate = self.local_settings.clone();
            if !candidate.apply_cloud_preferences(&text) {
                eprintln!("[cloud] cloud settings contained no valid preferences");
                return;
            }
            if let Some((action, other)) = candidate.new_bind_conflict(&self.local_settings) {
                let error = Self::keybind_import_conflict(&candidate, action, other);
                eprintln!("[cloud] rejected conflicting settings (file={file}): {error}");
                if self.app == AppState::MainMenu {
                    self.menu_hint = i18n::tf("云端设置未应用：{err}", &[("err", error)]);
                }
                return;
            }
            candidate.cloud_preferences_updated_at = cloud_ts;
            self.local_settings = candidate;
            local_settings::save(&self.local_settings_path, &self.local_settings);
            eprintln!("[cloud] applied cloud settings (file={file}, cloud={cloud_ts} > local={local_ts})");
        }
        // 迁移：读取旧档后把当前状态写回新档名，下次直接用新档。
        if legacy {
            if let Some(t2) = self.steam_transport() {
                let payload = self.cloud_settings_payload();
                let _ = t2.cloud_write(Self::SETTINGS_CLOUD_FILE, &payload);
            }
        }
    }

    /// 生成本地**示例包**（结构+清单+静音占位），并用文件管理器打开。
    fn generate_example_pack(&self) {
        match audio_pack::ensure_local_root() {
            Ok(root) => match audio_pack::write_example_pack(&root) {
                Ok(dir) => {
                    eprintln!("[audio] 已生成示例包：{}", dir.display());
                    open_in_file_manager(&dir);
                }
                Err(e) => eprintln!("[audio] 生成示例包失败：{e}"),
            },
            Err(e) => eprintln!("[audio] 创建音频包目录失败：{e}"),
        }
    }

    /// 发布行显示文本。
    fn publish_status_text(&self) -> String {
        #[cfg(feature = "steam")]
        {
            match &self.workshop_publish {
                Some(WorkshopPublish::Creating { .. }) => i18n::t("创建中…").to_string(),
                Some(WorkshopPublish::Uploading { text, .. }) => text.clone(),
                Some(WorkshopPublish::Finished(t)) => t.clone(),
                None => match self.publish_target() {
                    Some(p) => i18n::tf("将发布：{name}", &[("name", p.display())]),
                    None => i18n::t("无可发布的本地包").to_string(),
                },
            }
        }
        #[cfg(not(feature = "steam"))]
        {
            i18n::t("需要 Steam").to_string()
        }
    }

    /// 图标包发布行显示文本（与音频发布共用一个进行中状态）。
    fn icon_publish_status_text(&self) -> String {
        #[cfg(feature = "steam")]
        {
            match &self.workshop_publish {
                Some(WorkshopPublish::Creating { .. }) => i18n::t("创建中…").to_string(),
                Some(WorkshopPublish::Uploading { text, .. }) => text.clone(),
                Some(WorkshopPublish::Finished(t)) => t.clone(),
                None => match self.publish_icon_target() {
                    Some(p) => i18n::tf("将发布：{name}", &[("name", p.display())]),
                    None => i18n::t("无可发布的本地包").to_string(),
                },
            }
        }
        #[cfg(not(feature = "steam"))]
        {
            i18n::t("需要 Steam").to_string()
        }
    }

    /// 发布当前**音频包发布目标**（见 `publish_target`）到创意工坊（仅 Steam 构建）。
    #[cfg(feature = "steam")]
    fn start_workshop_publish(&mut self) {
        let Some(pack) = self.publish_target() else {
            eprintln!(
                "[workshop] 没有可发布的本地包：请在「要发布的包」或「音效包/BGM 包」里选一个本地包"
            );
            return;
        };
        let pack_id = pack.id.clone();
        let content = pack.root.clone();
        let meta = audio_pack::publish_meta(pack);
        let preview = audio_pack::preview_path(&pack.root);
        self.begin_workshop_publish(pack_id, content, meta.title, meta.description, meta.tags, preview);
    }

    /// 发布当前**图标包发布目标**（见 `publish_icon_target`）到创意工坊（仅 Steam 构建）。
    /// 发布映射键用 `icon:<id>`，避免与音频包 id 冲突。
    #[cfg(feature = "steam")]
    fn start_workshop_publish_icon(&mut self) {
        let Some(pack) = self.publish_icon_target() else {
            eprintln!("[workshop] 没有可发布的本地图标包：请在「要发布的图标包」里选一个本地包");
            return;
        };
        let pack_id = format!("icon:{}", pack.id);
        let content = pack.root.clone();
        let meta = icon_pack::publish_meta(pack);
        let preview = icon_pack::preview_path(&pack.root);
        self.begin_workshop_publish(pack_id, content, meta.title, meta.description, meta.tags, preview);
    }

    /// 通用发布：创建/更新工坊物品并进入上传状态机（音频包与图标包共用）。
    #[cfg(feature = "steam")]
    fn begin_workshop_publish(
        &mut self,
        pack_id: String,
        content: std::path::PathBuf,
        title: String,
        description: String,
        tags: Vec<String>,
        preview: Option<std::path::PathBuf>,
    ) {
        let public = self.local_settings.workshop_public;
        let reuse_id = if self.local_settings.workshop_reuse {
            self.local_settings.published_id(&pack_id)
        } else {
            None
        };
        let tags = if SEND_WORKSHOP_TAGS { tags } else { Vec::new() };
        let Some(t) = self.steam_transport() else {
            eprintln!("[workshop] Steam 不可用，无法发布");
            return;
        };
        let vis = if public {
            net_steam::steamworks::PublishedFileVisibility::Public
        } else {
            net_steam::steamworks::PublishedFileVisibility::Private
        };
        eprintln!(
            "[workshop] 发布包 {pack_id}：app_id={} 已安装={} title={:?} tags={:?} preview={:?} public={public} content={}",
            t.app_id(),
            t.app_installed(),
            title,
            tags,
            preview,
            content.display()
        );
        if let Some(id) = reuse_id {
            eprintln!("[workshop] 复用上次物品 id={id}（更新）");
            let (handle, done) = t.submit_workshop_update(net_steam::WorkshopUpdate {
                file_id: id,
                content_path: content,
                title,
                description,
                tags,
                preview,
                visibility: vis,
            });
            self.workshop_publish = Some(WorkshopPublish::Uploading {
                handle,
                done,
                pack_id,
                text: format!("更新中… (id {id})"),
            });
        } else {
            let rx = t.create_workshop_item();
            self.workshop_publish = Some(WorkshopPublish::Creating {
                rx,
                pack_id,
                content,
                title,
                description,
                tags,
                preview,
                public,
            });
        }
    }

    /// 每帧推进发布状态机（Steam 回调 + 上传进度）。
    #[cfg(feature = "steam")]
    fn poll_workshop_publish(&mut self) {
        use std::sync::mpsc::TryRecvError;
        let Some(state) = self.workshop_publish.take() else {
            return;
        };
        match state {
            WorkshopPublish::Creating {
                rx,
                pack_id,
                content,
                title,
                description,
                tags,
                preview,
                public,
            } => {
                match rx.try_recv() {
                    Ok(Ok((id, needs_agreement))) => {
                        eprintln!(
                            "[workshop] create_item 成功：id={id} 需同意协议={needs_agreement}"
                        );
                        if needs_agreement {
                            self.workshop_publish = Some(WorkshopPublish::Finished(
                                i18n::t("需先在 Steam 同意 Workshop 协议").to_string(),
                            ));
                        } else if let Some(t) = self.steam_transport() {
                            let vis = if public {
                                net_steam::steamworks::PublishedFileVisibility::Public
                            } else {
                                net_steam::steamworks::PublishedFileVisibility::Private
                            };
                            let (handle, done) = t.submit_workshop_update(net_steam::WorkshopUpdate {
                                file_id: id,
                                content_path: content,
                                title,
                                description,
                                tags,
                                preview,
                                visibility: vis,
                            });
                            eprintln!("[workshop] 开始上传 id={id}…");
                            self.workshop_publish = Some(WorkshopPublish::Uploading {
                                handle,
                                done,
                                pack_id,
                                text: format!("准备上传… (id {id})"),
                            });
                        } else {
                            self.workshop_publish =
                                Some(WorkshopPublish::Finished(i18n::t("Steam 不可用").to_string()));
                        }
                    }
                    Ok(Err(e)) => {
                        eprintln!("[workshop] create_item 失败：{e}");
                        self.workshop_publish =
                            Some(WorkshopPublish::Finished(format!("创建失败：{e}")))
                    }
                    Err(TryRecvError::Empty) => {
                        self.workshop_publish = Some(WorkshopPublish::Creating {
                            rx,
                            pack_id,
                            content,
                            title,
                            description,
                            tags,
                            preview,
                            public,
                        });
                    }
                    Err(TryRecvError::Disconnected) => {
                        self.workshop_publish = Some(WorkshopPublish::Finished(
                            i18n::t("发布失败：通道断开").to_string(),
                        ));
                    }
                }
            }
            WorkshopPublish::Uploading { handle, done, pack_id, .. } => match done.try_recv() {
                Ok(Ok(id)) => {
                    eprintln!("[workshop] 上传完成：id={id}");
                    self.local_settings.set_published(&pack_id, id);
                    local_settings::save(&self.local_settings_path, &self.local_settings);
                    self.workshop_publish =
                        Some(WorkshopPublish::Finished(format!("已发布 (id {id})")))
                }
                Ok(Err(e)) => {
                    eprintln!("[workshop] 上传失败：{e}（清除该包的复用记录，下次将新建）");
                    self.local_settings.clear_published(&pack_id);
                    local_settings::save(&self.local_settings_path, &self.local_settings);
                    self.workshop_publish =
                        Some(WorkshopPublish::Finished(format!("上传失败：{e}")))
                }
                Err(TryRecvError::Empty) => {
                    let (status, progress, total) = handle.progress();
                    let pct = if total > 0 { progress * 100 / total } else { 0 };
                    self.workshop_publish = Some(WorkshopPublish::Uploading {
                        handle,
                        done,
                        pack_id,
                        text: format!("上传中 {pct}% ({status:?})"),
                    });
                }
                Err(TryRecvError::Disconnected) => {
                    self.workshop_publish = Some(WorkshopPublish::Finished(
                        i18n::t("发布失败：通道断开").to_string(),
                    ));
                }
            },
            WorkshopPublish::Finished(t) => {
                self.workshop_publish = Some(WorkshopPublish::Finished(t))
            }
        }
    }

    /// 设置行的值文本（音量百分比 / 静音开关 / 语言名 / 音频包名）。
    fn settings_value_text(
        &self,
        row: usize,
        actual_fullscreen: local_settings::FullscreenPref,
    ) -> String {
        // demo 构建：创意工坊相关行的值列直接标“demo 不支持”（行仍可见，点击会给出提示）。
        if !appid::workshop_enabled() {
            if let Some(r) = SETTINGS_ROWS.get(row).map(|r| r.0) {
                if matches!(
                    r,
                    SetRow::Workshop
                        | SetRow::PublishTarget
                        | SetRow::PublishPack
                        | SetRow::PublishReuse
                        | SetRow::PublishVisibility
                        | SetRow::PublishIconTarget
                        | SetRow::PublishIconPack
                ) {
                    return i18n::t("demo 不支持").to_string();
                }
            }
        }
        match SETTINGS_ROWS.get(row).map(|r| r.0) {
            Some(SetRow::Master) => format!("{}%", (self.local_settings.master_volume * 100.0).round() as i32),
            Some(SetRow::Sfx) => format!("{}%", (self.local_settings.sfx_volume * 100.0).round() as i32),
            Some(SetRow::Music) => format!("{}%", (self.local_settings.music_volume * 100.0).round() as i32),
            Some(SetRow::Mute) => {
                if self.local_settings.muted {
                    i18n::t("开（静音）").to_string()
                } else {
                    i18n::t("关").to_string()
                }
            }
            Some(SetRow::Lang) => i18n::t(self.lang_pref().display()).to_string(),
            Some(SetRow::SfxPack) => {
                Self::pack_label(&self.sfx_pack_options(), &self.local_settings.sfx_pack)
            }
            Some(SetRow::MusicPack) => {
                Self::pack_label(&self.music_pack_options(), &self.local_settings.music_pack)
            }
            Some(SetRow::IconPack) => {
                Self::pack_label(&self.icon_pack_options(), &self.local_settings.icon_pack)
            }
            Some(SetRow::Workshop) => match self.workshop_counts {
                Some((n, ok)) => {
                    i18n::tf("已订阅 {n}（就绪 {ok}）", &[("n", n.to_string()), ("ok", ok.to_string())])
                }
                None => i18n::t("需要 Steam").to_string(),
            },
            Some(SetRow::PublishTarget) => {
                Self::pack_label(&self.publish_pack_options(), &self.local_settings.publish_pack)
            }
            Some(SetRow::PublishPack) => self.publish_status_text(),
            Some(SetRow::PublishIconTarget) => {
                Self::pack_label(&self.publish_icon_options(), &self.local_settings.publish_icon_pack)
            }
            Some(SetRow::PublishIconPack) => self.icon_publish_status_text(),
            Some(SetRow::PublishReuse) => {
                if self.local_settings.workshop_reuse {
                    i18n::t("复用（更新）").to_string()
                } else {
                    i18n::t("新建").to_string()
                }
            }
            Some(SetRow::PublishVisibility) => {
                if self.local_settings.workshop_public {
                    i18n::t("公开").to_string()
                } else {
                    i18n::t("私有").to_string()
                }
            }
            Some(SetRow::OpenAudioDir) => i18n::t("[打开]").to_string(),
            Some(SetRow::OpenIconDir) => i18n::t("[打开]").to_string(),
            Some(SetRow::Audition) => i18n::t("[试听]").to_string(),
            Some(SetRow::AuditionBgm) => match self.audition_scene {
                Some(s) => i18n::t(music_scene_label(s)).to_string(),
                None => i18n::t("跟随场景").to_string(),
            },
            Some(SetRow::GenerateExample) => i18n::t("[生成]").to_string(),
            Some(SetRow::CamPanSpeed) => format!("{:.2}×", self.local_settings.cam_pan_speed),
            Some(SetRow::Resolution) => {
                if self.local_settings.fullscreen.is_fullscreen() {
                    i18n::t("跟随显示器").to_string()
                } else {
                    match self.local_settings.window_resolution.fixed_dimensions() {
                        Some((w, h)) => format!("{}×{}", w as i32, h as i32),
                        None => i18n::t("自适应（跟随显示器）").to_string(),
                    }
                }
            }
            Some(SetRow::Fullscreen) => actual_fullscreen.menu_value(self.local_settings.fullscreen),
            Some(SetRow::EdgeScroll) => {
                if self.local_settings.edge_scroll {
                    i18n::t("开").to_string()
                } else {
                    i18n::t("关").to_string()
                }
            }
            Some(SetRow::RejoinWindow) => i18n::t(match self.local_settings.rejoin_window {
                local_settings::RejoinWindow::H2 => "2 小时",
                local_settings::RejoinWindow::H12 => "12 小时",
                local_settings::RejoinWindow::H24 => "24 小时",
                local_settings::RejoinWindow::Unlimited => "不限",
            })
            .to_string(),
            Some(SetRow::RememberRoomRules) => {
                i18n::t(if self.local_settings.remember_room_rules { "开" } else { "关" }).to_owned()
            }
            Some(SetRow::RecordReplay) | Some(SetRow::RecordReplayChat) => {
                let chat_row = SETTINGS_ROWS[row].0 == SetRow::RecordReplayChat;
                #[cfg(feature = "steam")]
                if if chat_row { replay::chat_capture_enabled() } else { replay::capture_enabled() } {
                    return i18n::t("开（启动参数）").to_owned();
                }
                let enabled = if chat_row { self.local_settings.record_replay_chat } else { self.local_settings.record_replay };
                i18n::t(if enabled { "开" } else { "关" }).to_owned()
            }
            Some(SetRow::Keybinds) => {
                let n = self.local_settings.non_default_binds();
                if n == 0 {
                    i18n::t("默认").to_string()
                } else {
                    i18n::tf("已自定义 {n} 项", &[("n", n.to_string())])
                }
            }
            None => String::new(),
        }
    }

    /// 主菜单「设置」界面（本机音量/静音）。
    /// 工坊物品列表的一行 `(名称, 状态)`（非 Steam 构建为空）。
    fn workshop_row_views(&self) -> Vec<(String, String)> {
        #[cfg(feature = "steam")]
        {
            self.workshop_items
                .iter()
                .map(|it| {
                    let name = audio_pack::find(&self.audio_packs, &it.id.to_string())
                        .map(|p| p.display())
                        .unwrap_or_else(|| format!("#{}", it.id));
                    let state = workshop_state_text(
                        it.installed,
                        it.needs_update,
                        it.downloading,
                        it.downloaded,
                        it.total,
                    );
                    (name, state)
                })
                .collect()
        }
        #[cfg(not(feature = "steam"))]
        {
            Vec::new()
        }
    }

    /// 打开「创意工坊物品」一屏概览（刷新订阅状态）。
    fn open_workshop_list(&mut self) {
        #[cfg(feature = "steam")]
        {
            self.refresh_workshop_items();
            self.workshop_sel = 0;
            self.workshop_open = true;
        }
        #[cfg(not(feature = "steam"))]
        {
            eprintln!("[workshop] 本构建未启用 Steam");
        }
    }

    /// 刷新订阅/下载状态（Steam 构建）。
    #[cfg(feature = "steam")]
    fn refresh_workshop_items(&mut self) {
        self.workshop_items = self
            .steam_transport()
            .map(|t| t.workshop_items())
            .unwrap_or_default();
    }

    /// 「创意工坊物品」概览的键盘输入。
    fn workshop_list_update(&mut self, ctx: &Context) {
        use ggez::input::keyboard::Key;
        use winit::keyboard::NamedKey;
        let pressed = |nm: NamedKey| ctx.keyboard.is_logical_key_just_pressed(&Key::Named(nm));
        if self.char_just(ctx, "q") || pressed(NamedKey::Escape) {
            self.workshop_open = false;
            self.audio.play(audio::AudioCue::UiCancel);
            return;
        }
        let n = self.workshop_row_views().len();
        if n > 0 && pressed(NamedKey::ArrowDown) {
            self.workshop_sel = (self.workshop_sel + 1) % n;
            self.audio.play(audio::AudioCue::UiMove);
        }
        if n > 0 && pressed(NamedKey::ArrowUp) {
            self.workshop_sel = (self.workshop_sel + n - 1) % n;
            self.audio.play(audio::AudioCue::UiMove);
        }
        if self.char_just(ctx, "o") {
            self.open_workshop();
            return;
        }
        if self.char_just(ctx, "r") {
            #[cfg(feature = "steam")]
            {
                self.refresh_workshop_items();
                self.workshop_sel = 0;
            }
            self.audio.play(audio::AudioCue::UiConfirm);
            return;
        }
        if pressed(NamedKey::Enter) {
            #[cfg(feature = "steam")]
            {
                if let Some(it) = self.workshop_items.get(self.workshop_sel).cloned() {
                    if it.needs_update || !it.installed {
                        let id = it.id;
                        if let Some(t) = self.steam_transport() {
                            let ok = t.download_item(id);
                            eprintln!("[workshop] 下载/更新 id={id} -> {ok}");
                        }
                    }
                }
            }
            self.audio.play(audio::AudioCue::UiConfirm);
        }
    }

    /// 「创意工坊物品」一屏概览界面。
    fn draw_workshop_list(&mut self, ctx: &mut Context) -> GameResult {
        let mut canvas = graphics::Canvas::from_frame(ctx, graphics::Color::from_rgb(18, 20, 26));
        ui::set_design_coordinates(&mut canvas, ctx);
        let (sw, sh) = ui::view_size(ctx);
        let cx = sw / 2.0;
        ui::text_center(
            &mut canvas, ctx, i18n::t("创意工坊物品"), 34.0, ui::theme::accent(), cx, sh * 0.13,
        )?;
        let rows = self.workshop_row_views();
        let panel = layout::centered_panel(sw, sh, 0.66, 0.7);
        let (px, py, pw, ph) = (panel.x, panel.y, panel.w, panel.h);
        if rows.is_empty() {
            ui::text_center(
                &mut canvas, ctx, i18n::t("（无已订阅物品）"), ui::theme::BODY, ui::theme::text_dim(),
                cx, py + 40.0,
            )?;
        } else {
            let content = graphics::Rect::new(px + 24.0, py + 20.0, pw - 48.0, ph - 100.0);
            for (i, (name, state)) in rows.iter().enumerate() {
                let r = layout::row_in(content, i, rows.len());
                let sel = i == self.workshop_sel;
                ui::paint_row(&mut canvas, ctx, r, sel, false)?;
                let col = if sel { ui::theme::accent() } else { ui::theme::text() };
                ui::text_left(&mut canvas, ctx, name, ui::theme::BODY, col, r.x + 14.0, r.y + 8.0)?;
                ui::text_right(&mut canvas, ctx, state, ui::theme::BODY, col, r.x + r.w - 14.0, r.y + 8.0)?;
            }
        }
        ui::text_center(
            &mut canvas, ctx,
            i18n::t("回车：下载/更新 · O：在工坊页打开 · R：刷新 · Esc/Q：返回"),
            ui::theme::SMALL, ui::theme::text_dim(), cx, py + ph - 22.0,
        )?;
        canvas.finish(ctx)?;
        Ok(())
    }

    /// 技能槽当前绑定键（大写显示）。
    fn key_label(&self, key: game_core::skill::CastKey) -> String {
        self.local_settings
            .skill_key(key.as_u32() as usize)
            .to_ascii_uppercase()
            .to_string()
    }

    /// 捕获“刚按下的可绑定字符”（字母/数字/几个符号），无则 `None`。
    fn capture_char(&self, ctx: &Context) -> Option<char> {
        const CHARS: &str = "abcdefghijklmnopqrstuvwxyz0123456789=-[];',./";
        CHARS.chars().find(|c| self.char_just(ctx, &c.to_string()))
    }

    /// 捕获“刚按下的可绑定绑定值”（命名键优先，避免空格被当成字符），无则 `None`。
    fn capture_key(&self, ctx: &Context) -> Option<local_settings::BindKey> {
        use ggez::input::keyboard::Key;
        for n in local_settings::NamedBind::ALL {
            if ctx.keyboard.is_logical_key_just_pressed(&Key::Named(named_key(n))) {
                return Some(local_settings::BindKey::Named(n));
            }
        }
        self.capture_char(ctx).map(local_settings::BindKey::Char)
    }

    /// 可绑动作的显示名（左列）。
    fn bind_action_label(a: local_settings::BindAction) -> String {
        use local_settings::BindAction::*;
        match a {
            Skill(i) => i18n::tf(
                "{letter} 槽技能",
                &[("letter", game_core::skill::CastKey::ALL[i].letter().to_string())],
            ),
            Stop => i18n::t("停止移动 / 清队列").to_string(),
            CamCenter => i18n::t("镜头回场地中心").to_string(),
            CamSelf => i18n::t("镜头跳到自己").to_string(),
            CamFollow => i18n::t("镜头跟随开关").to_string(),
            Buy => i18n::t("购买 / 升级").to_string(),
            Sell => i18n::t("卖出 / 取消").to_string(),
            FormSwitch => i18n::t("切换技能形态").to_string(),
            ShopCat(i) => i18n::tf("商店分类 {n}", &[("n", (i + 1).to_string())]),
            Mute => i18n::t("静音").to_string(),
            Pause => i18n::t("暂停 / 恢复（联机）").to_string(),
        }
    }

    /// 可绑动作当前键的显示（右列）。
    fn bind_action_value(&self, a: local_settings::BindAction) -> String {
        let k = self.local_settings.bind_key(a);
        if k.is_unbound() {
            i18n::t("未绑定").to_string()
        } else {
            k.label()
        }
    }

    /// 「按键设置」子界面的键盘输入。
    fn keybinds_update(&mut self, ctx: &Context) {
        use ggez::input::keyboard::Key;
        use ggez::input::mouse::MouseButton;
        use winit::keyboard::NamedKey;
        let pressed = |nm: NamedKey| ctx.keyboard.is_logical_key_just_pressed(&Key::Named(nm));
        if self.keybinds_capture {
            if pressed(NamedKey::Escape) {
                self.keybinds_capture = false;
                self.keybinds_msg = i18n::t("已取消").to_string();
                return;
            }
            if let Some(k) = self.capture_key(ctx) {
                let action = local_settings::BIND_ACTIONS[self.keybinds_sel];
                if !local_settings::LocalSettings::accepts(action, k) {
                    self.keybinds_msg = if action.char_only() {
                        i18n::t("技能键需用字母/数字/符号").to_string()
                    } else {
                        i18n::t("无效键").to_string()
                    };
                } else if let Some(other) = self.local_settings.bind_conflict(action, k) {
                    let name = Self::bind_action_label(other);
                    self.keybinds_msg = i18n::tf("冲突：已被 {name} 占用", &[("name", name)]);
                } else {
                    self.local_settings.set_bind(action, k);
                    let name = Self::bind_action_label(action);
                    let mut msg = i18n::tf(
                        "已改：{name} → {key}",
                        &[("name", name), ("key", k.label())],
                    );
                    // Q1-b：可改键落在学习页已用字符上 → 固定键/学习期动作优先，**必须明示**（不能沉默）。
                    if let local_settings::BindKey::Char(c) = k {
                        let taken = if action.char_only() {
                            // 技能键还要避开学习期动作的绑定（如默认的 `b/n/m`）
                            self.learn_key_taken_excluding(Some(action), c)
                        } else {
                            LEARN_RESERVED.contains(&c)
                        };
                        if taken {
                            msg.push_str(i18n::t("（注意：学习页该键已作它用）"));
                        }
                    }
                    self.keybinds_msg = msg;
                    self.keybinds_capture = false;
                    self.save_cloud_settings();
                }
            }
            return;
        }
        if self.char_just(ctx, "q") || pressed(NamedKey::Escape) {
            self.keybinds_open = false;
            self.keybinds_msg.clear();
            self.audio.play(audio::AudioCue::UiCancel);
            return;
        }
        // ——— 鼠标（点击=选中，再点已选行=改键；右键=解除绑定；返回按钮=关闭）———
        let mut start_capture = false;
        let mut unbind_now = false;
        let mut back = false;
        let m = ui::mouse_design(ctx);
        let hits = self.keybinds_hitboxes.hits_at(m);
        let right_click = ctx.mouse.button_just_pressed(MouseButton::Right);
        if ctx.mouse.button_just_pressed(MouseButton::Left) || right_click {
            for a in hits {
                match a {
                    KeybindsAction::Row(i) => {
                        if right_click {
                            self.keybinds_sel = i;
                            unbind_now = true;
                        } else if self.keybinds_sel == i {
                            start_capture = true; // 再点一次已选行 → 改键
                        } else {
                            self.keybinds_sel = i;
                            self.audio.play(audio::AudioCue::UiMove);
                        }
                    }
                    KeybindsAction::Back => back = true,
                }
            }
        }
        if back {
            self.keybinds_open = false;
            self.keybinds_msg.clear();
            self.audio.play(audio::AudioCue::UiCancel);
            return;
        }
        if unbind_now {
            self.unbind_selected();
            return;
        }
        if start_capture {
            self.keybinds_capture = true;
            self.keybinds_msg.clear();
            self.audio.play(audio::AudioCue::UiConfirm);
            return;
        }
        let n = local_settings::BIND_ACTIONS.len();
        if pressed(NamedKey::ArrowDown) {
            self.keybinds_sel = (self.keybinds_sel + 1) % n;
            self.audio.play(audio::AudioCue::UiMove);
        }
        if pressed(NamedKey::ArrowUp) {
            self.keybinds_sel = (self.keybinds_sel + n - 1) % n;
            self.audio.play(audio::AudioCue::UiMove);
        }
        if self.char_just(ctx, "r") {
            self.local_settings.reset_binds();
            self.keybinds_msg = i18n::t("已恢复默认").to_string();
            self.save_cloud_settings();
            self.audio.play(audio::AudioCue::UiConfirm);
            return;
        }
        // E：导出键位到文件（便于备份/分享）；I：从该文件导入。
        if self.char_just(ctx, "e") {
            self.keybinds_msg = match self.export_keybinds() {
                Ok(p) => i18n::tf("已导出键位：{path}", &[("path", p.display().to_string())]),
                Err(e) => i18n::tf("导出失败：{err}", &[("err", e)]),
            };
            self.audio.play(audio::AudioCue::UiConfirm);
            return;
        }
        if self.char_just(ctx, "i") {
            self.keybinds_msg = match self.import_keybinds() {
                Ok(n) => i18n::tf("已导入键位（{n} 项已变）", &[("n", n.to_string())]),
                Err(e) => {
                    eprintln!("[keybinds] import failed: {e}");
                    i18n::tf("导入失败：{err}", &[("err", e)])
                }
            };
            self.audio.play(audio::AudioCue::UiConfirm);
            return;
        }
        // Delete：解除当前选中动作的绑定（**导航层命令**，不进捕获模式，避免与“想绑 Delete”歧义）。
        if pressed(NamedKey::Delete) {
            self.unbind_selected();
            return;
        }
        if pressed(NamedKey::Enter) {
            self.keybinds_capture = true;
            self.keybinds_msg.clear();
            self.audio.play(audio::AudioCue::UiConfirm);
        }
    }

    /// 解除当前选中动作的绑定（键盘 `Delete` 与鼠标右键共用）。
    fn unbind_selected(&mut self) {
        let action = local_settings::BIND_ACTIONS[self.keybinds_sel];
        if !action.can_unbind() {
            self.keybinds_msg = i18n::t("该动作不支持解除绑定（技能/购买必绑）").to_string();
        } else {
            self.local_settings
                .set_bind(action, local_settings::BindKey::Unbound);
            let name = Self::bind_action_label(action);
            self.keybinds_msg = i18n::tf("已解除绑定：{name}", &[("name", name)]);
            self.save_cloud_settings();
        }
        self.audio.play(audio::AudioCue::UiConfirm);
    }

    /// 「按键设置」子界面：分组展示全部可绑动作（技能/停止/镜头/商店/系统）+ 只读固定键说明。
    fn draw_keybinds(&mut self, ctx: &mut Context) -> GameResult {
        let mut canvas = graphics::Canvas::from_frame(ctx, graphics::Color::from_rgb(18, 20, 26));
        ui::set_design_coordinates(&mut canvas, ctx);
        self.keybinds_hitboxes.clear();
        let mouse = ui::mouse_design(ctx);
        let (sw, sh) = ui::view_size(ctx);
        let cx = sw / 2.0;
        ui::text_center(
            &mut canvas, ctx, i18n::t("按键设置"), 34.0, ui::theme::accent(), cx, sh * 0.1,
        )?;
        let n_custom = self.local_settings.non_default_binds();
        let overview = if n_custom == 0 {
            i18n::t("全部为默认").to_string()
        } else {
            i18n::tf(
                "已自定义 {n} / {total} 项",
                &[
                    ("n", n_custom.to_string()),
                    ("total", local_settings::BIND_ACTIONS.len().to_string()),
                ],
            )
        };
        ui::text_center(
            &mut canvas, ctx, &overview, ui::theme::SMALL, ui::theme::text_dim(), cx, sh * 0.155,
        )?;
        let panel = layout::centered_panel(sw, sh, 0.72, 0.94);
        let (px, py, pw, ph) = (panel.x, panel.y, panel.w, panel.h);
        let content = graphics::Rect::new(px + 24.0, py + 14.0, pw - 48.0, ph - 92.0);
        let rows = keybind_rows();
        let hoverable = !self.keybinds_capture;
        for (i, row) in rows.iter().enumerate() {
            let r = layout::row_in(content, i, rows.len());
            match row {
                KeybindRow::Header(title) => {
                    ui::text_left(
                        &mut canvas, ctx, i18n::t(title), ui::theme::SMALL, ui::theme::accent(),
                        r.x + 6.0, r.y + 4.0,
                    )?;
                }
                KeybindRow::Action(a) => {
                    // 显示行 → `BIND_ACTIONS` 下标（鼠标动作用下标，与键盘导航一致）。
                    let Some(sel_idx) = keybind_row_action(*row) else {
                        continue;
                    };
                    let sel = sel_idx == self.keybinds_sel;
                    let hover = hoverable && r.contains(mouse);
                    ui::paint_row(&mut canvas, ctx, r, sel, hover)?;
                    let col = if sel { ui::theme::accent() } else { ui::theme::text() };
                    ui::text_left(
                        &mut canvas, ctx, &Self::bind_action_label(*a), ui::theme::SMALL, col,
                        r.x + 26.0, r.y + 4.0,
                    )?;
                    let right = if sel && self.keybinds_capture {
                        i18n::t("按新键…").to_string()
                    } else {
                        self.bind_action_value(*a)
                    };
                    ui::text_right(&mut canvas, ctx, &right, ui::theme::SMALL, col, r.x + r.w - 14.0, r.y + 4.0)?;
                    self.keybinds_hitboxes.push((r, KeybindsAction::Row(sel_idx)));
                }
            }
        }
        if !self.keybinds_msg.is_empty() {
            ui::text_center(
                &mut canvas, ctx, &self.keybinds_msg, ui::theme::SMALL, ui::theme::warn(),
                cx, py + ph - 60.0,
            )?;
        }
        // 只读固定键区：让玩家知道“这些键改不了，也不该改”。
        ui::text_center(
            &mut canvas, ctx,
            i18n::t("固定键（不可改）：Esc/Q 返回 · ↑↓←→ 选择/平移 · 回车 确认 · Tab 页签 · Shift 预输入 · 鼠标左/右/中 · 滚轮"),
            ui::theme::SMALL, ui::theme::text_dim(), cx, py + ph - 38.0,
        )?;
        // 底部「返回」按钮（鼠标入口）。
        let bw = 110.0;
        let bh = 30.0;
        let br = graphics::Rect::new(px + 12.0, py + ph - bh - 8.0, bw, bh);
        let br_hover = br.contains(mouse);
        ui::paint_row(&mut canvas, ctx, br, false, br_hover)?;
        ui::text_center(
            &mut canvas, ctx, i18n::t("返回  [Esc]"), ui::theme::SMALL,
            if br_hover { ui::theme::text() } else { ui::theme::text_dim() },
            br.x + bw / 2.0, br.y + 7.0,
        )?;
        self.keybinds_hitboxes.push((br, KeybindsAction::Back));
        ui::text_center(
            &mut canvas, ctx,
            i18n::t("↑/↓ 选择 · 回车/点击 改键 · Delete/右键 解除 · R 恢复默认 · E 导出 · I 导入 · Esc/Q 返回"),
            ui::theme::SMALL, ui::theme::text_dim(), cx, py + ph - 18.0,
        )?;
        canvas.finish(ctx)?;
        Ok(())
    }

    fn draw_settings(&mut self, ctx: &mut Context) -> GameResult {
        if self.workshop_open {
            return self.draw_workshop_list(ctx);
        }
        if self.keybinds_open {
            return self.draw_keybinds(ctx);
        }
        let mut canvas = graphics::Canvas::from_frame(ctx, graphics::Color::from_rgb(18, 20, 26));
        ui::set_design_coordinates(&mut canvas, ctx);
        let (sw, sh) = ui::view_size(ctx);
        let cx = sw / 2.0;
        let mouse = ui::mouse_design(ctx);
        self.settings_hitboxes.clear();

        ui::text_center(&mut canvas, ctx, i18n::t("设置（本机）"), 34.0, ui::theme::accent(), cx, sh * 0.035)?;
        ui::text_center(&mut canvas, ctx, i18n::t("音量与静音仅影响本机，不影响联机"), 17.0, ui::theme::text_dim(), cx, sh * 0.035 + 34.0)?;

        let panel = layout::centered_panel(sw, sh, 0.66, 0.80);
        let (px, py, pw, ph) = (panel.x, panel.y, panel.w, panel.h);
        let need_scroll = SETTINGS_ROWS.len() > SETTINGS_VISIBLE;
        let content_w = pw - 48.0 - if need_scroll { 12.0 } else { 0.0 };
        let content = graphics::Rect::new(px + 24.0, py + 20.0, content_w, ph - 100.0);
        let (win_start, win_end) =
            ui::scroll_window(SETTINGS_ROWS.len(), SETTINGS_VISIBLE, self.settings_scroll);
        let vis = win_end - win_start;
        let actual_fullscreen = match ctx.gfx.window().fullscreen() {
            Some(winit::window::Fullscreen::Exclusive(_)) => local_settings::FullscreenPref::Exclusive,
            Some(winit::window::Fullscreen::Borderless(_)) => local_settings::FullscreenPref::Borderless,
            None => local_settings::FullscreenPref::Windowed,
        };
        for (i, item) in SETTINGS_ROWS.iter().enumerate().take(win_end).skip(win_start) {
            let (kind, label) = *item;
            let r = layout::row_in(content, i - win_start, vis);
            let sel = i == self.settings_row;
            let hover = !sel && r.contains(mouse);
            ui::paint_row(&mut canvas, ctx, r, sel, hover)?;
            let col = if sel { ui::theme::accent() } else { ui::theme::text() };
            ui::text_left(&mut canvas, ctx, i18n::t(label), ui::theme::BODY, col, r.x + 14.0, r.y + 8.0)?;
            if matches!(kind, SetRow::Master | SetRow::Sfx | SetRow::Music) {
                let bar = graphics::Rect::new(r.x + r.w * 0.5, r.y + r.h / 2.0 - 5.0, r.w * 0.34, 10.0);
                let bg = Mesh::new_rectangle(&ctx.gfx, DrawMode::fill(), bar, ui::theme::row_bg())?;
                canvas.draw(&bg, graphics::DrawParam::new());
                let frac = match kind {
                    SetRow::Master => self.local_settings.master_volume,
                    SetRow::Sfx => self.local_settings.sfx_volume,
                    _ => self.local_settings.music_volume,
                };
                let fill = graphics::Rect::new(bar.x, bar.y, bar.w * frac.clamp(0.0, 1.0), bar.h);
                let fg = Mesh::new_rectangle(&ctx.gfx, DrawMode::fill(), fill, ui::theme::ok())?;
                canvas.draw(&fg, graphics::DrawParam::new());
            }
            ui::text_right(&mut canvas, ctx, &self.settings_value_text(i, actual_fullscreen), ui::theme::BODY, col, r.x + r.w - 14.0, r.y + 8.0)?;
            self.settings_hitboxes.push((r, SettingsAction::Row(i)));
        }
        // 滚动条（仅超一屏时）：右缘细轨 + 按偏移定位的滑块。
        if need_scroll {
            let track = graphics::Rect::new(content.x + content.w + 4.0, content.y, 4.0, content.h);
            let tb = Mesh::new_rectangle(&ctx.gfx, DrawMode::fill(), track, ui::theme::row_bg())?;
            canvas.draw(&tb, graphics::DrawParam::new());
            let total = SETTINGS_ROWS.len() as f32;
            let vis_f = SETTINGS_VISIBLE as f32;
            let bar_h = (content.h * (vis_f / total)).max(24.0);
            let max_off = (total - vis_f).max(1.0);
            let frac_y = (self.settings_scroll as f32 / max_off).clamp(0.0, 1.0);
            let bar = graphics::Rect::new(track.x, content.y + (content.h - bar_h) * frac_y, track.w, bar_h);
            let bb = Mesh::new_rectangle(&ctx.gfx, DrawMode::fill(), bar, ui::theme::accent())?;
            canvas.draw(&bb, graphics::DrawParam::new());
        }

        let bw = 110.0;
        let bh = 30.0;
        let br = graphics::Rect::new(px + pw - bw - 24.0, py + ph - 50.0, bw, bh);
        let br_hover = br.contains(mouse);
        ui::paint_row(&mut canvas, ctx, br, false, br_hover)?;
        ui::text_center(
            &mut canvas, ctx, i18n::t("返回  [Esc]"), ui::theme::SMALL,
            if br_hover { ui::theme::text() } else { ui::theme::text_dim() },
            br.x + bw / 2.0, br.y + 7.0,
        )?;
        self.settings_hitboxes.push((br, SettingsAction::Back));

        // 底部一行：优先显示一闪而过的反馈（demo 拦截提示），否则是当前包详情/快捷键提示。
        if !self.settings_msg.is_empty() && self.frame < self.settings_msg_until {
            ui::text_center(
                &mut canvas, ctx, &self.settings_msg, ui::theme::SMALL, ui::theme::warn(),
                cx, py + ph - 22.0,
            )?;
        } else {
            match self.settings_detail_text() {
                Some(detail) => {
                    ui::text_center(
                        &mut canvas, ctx, &detail, ui::theme::SMALL, ui::theme::text_dim(),
                        cx, py + ph - 22.0,
                    )?;
                }
                None => {
                    ui::text_center(
                        &mut canvas, ctx,
                        i18n::t(if SETTINGS_ROWS[self.settings_row].0.is_action() {
                            "↑/↓ 选择 · 回车/点击 执行 · Esc/Q 返回"
                        } else {
                            "↑/↓ 选择 · ←/→ 调值 · 回车/点击 调整 · Esc/Q 返回"
                        }),
                        ui::theme::SMALL, ui::theme::text_dim(), cx, py + ph - 22.0,
                    )?;
                }
            }
        }
        let mute_key = self.local_settings.bind_key(local_settings::BindAction::Mute).label();
        if self.local_settings.muted {
            ui::text_center(
                &mut canvas, ctx,
                &i18n::tf("{key} 切换：当前已静音", &[("key", mute_key)]),
                ui::theme::SMALL, ui::theme::warn(), cx, py + ph + 22.0,
            )?;
        } else {
            ui::text_center(
                &mut canvas, ctx,
                &i18n::tf("{key} 一键静音", &[("key", mute_key)]),
                ui::theme::SMALL, ui::theme::text_dim(), cx, py + ph + 22.0,
            )?;
        }
        canvas.finish(ctx)?;
        Ok(())
    }

    /// 进入单机训练场：按当前「训练场设置」重建世界/meta，并进首局配置阶段（单机手动开始）。
    fn enter_solo(&mut self) {
        eprintln!(
            "[menu] -> Solo (training, bots={}, move={:?})",
            self.local_settings.training_bots, self.local_settings.training_move
        );
        self.menu_hint.clear();
        let (mut w, m) = solo_world_and_meta_with_settings(self.local_settings.training_bots, &self.local_settings);
        // 训练场只用启动时的规则与训练设置，不受联机房间或个人建房偏好影响。
        #[cfg(feature = "steam")]
        let cfg = &self.startup_rules;
        #[cfg(not(feature = "steam"))]
        let cfg = &self.match_cfg;
        w.configure_shrink(cfg.shrink_delay_secs, cfg.shrink_total_secs);
        w.configure_regen(cfg.base_regen);
        w.configure_mults(cfg.damage_mult, cfg.knockback_mult, cfg.lava_damage_mult);
        w.configure_terrain(cfg.pillar_mode, cfg.ice_mode);
        apply_training_settings(&mut w, &self.local_settings);
        self.world = w;
        self.meta = m;
        self.app = AppState::Solo;
        self.meta.begin_first_round_config(); // 进首局配置学习（单机手动开始）
        self.pre_game_config = true;
        // 靶子 AI 状态清空 → 下一帧懒初始化，避免沿用上一局的旧目标点。
        self.bot_targets.clear();
        self.bot_rngs.clear();
        self.bot_retarget.clear();
        self.bot_cast_wait.clear();
        self.audio.play(audio::AudioCue::UiConfirm);
    }

    /// 设置页底部一闪而过的反馈（如 demo 拦截），用**帧数**计时，不引额外时间状态。
    /// F5: reset the training arena (settings/skills kept; positions/HP/projectiles/stats reset).
    fn training_reset(&mut self) {
        if self.app != AppState::Solo || self.meta.phase != game_core::meta::MatchPhase::Fighting {
            return;
        }
        self.world.reset_round();
        apply_training_settings(&mut self.world, &self.local_settings);
        self.reseed_presentation();
        self.accumulator = 0.0;
        self.clear_match_transient_input();
        self.bot_targets.clear();
        self.bot_rngs.clear();
        self.bot_retarget.clear();
        self.bot_cast_wait.clear();
        self.audio.play(audio::AudioCue::UiConfirm);
        self.push_banner(
            i18n::t("训练场已重置").to_string(),
            Color::from_rgb(120, 225, 150),
        );
    }

    fn settings_flash(&mut self, msg: String) {
        self.settings_msg = msg;
        self.settings_msg_until = self.frame + SETTINGS_MSG_FRAMES;
    }

    /// 训练场设置面板的当前值文本（右列）。
    fn training_value_text(&self, row: usize) -> String {
        match row {
            0 => i18n::tf("{n} 个", &[("n", self.local_settings.training_bots.to_string())]),
            1 => match self.local_settings.training_move {
                local_settings::TrainingMove::Still => i18n::t("静止（纯靶子）").to_string(),
                local_settings::TrainingMove::Wander => i18n::t("漫游").to_string(),
                local_settings::TrainingMove::Sparring => i18n::t("移动施法").to_string(),
            },
            2 => if self.local_settings.training_lava { i18n::t("开").to_string() } else { i18n::t("关").to_string() },
            3 => if self.local_settings.training_shrink { i18n::t("开").to_string() } else { i18n::t("关").to_string() },
            _ => if self.local_settings.training_obstacles { i18n::t("开").to_string() } else { i18n::t("关").to_string() },
        }
    }

    /// 调整训练场设置，数量与陪练行为按方向切换。
    fn training_adjust(&mut self, delta: i32) {
        match self.training_row {
            0 => {
                let cur = self.local_settings.training_bots as i32;
                let n = (cur + delta).clamp(
                    local_settings::TRAINING_BOTS_MIN as i32,
                    local_settings::TRAINING_BOTS_MAX as i32,
                ) as u8;
                self.local_settings.training_bots = n;
            }
            1 => {
                self.local_settings.training_move = self.local_settings.training_move.cycle(delta);
            }
            2 => self.local_settings.training_lava = !self.local_settings.training_lava,
            3 => self.local_settings.training_shrink = !self.local_settings.training_shrink,
            _ => self.local_settings.training_obstacles = !self.local_settings.training_obstacles,
        }
        local_settings::save(&self.local_settings_path, &self.local_settings);
        self.audio.play(audio::AudioCue::UiMove);
    }

    /// 「训练场设置」面板输入：↑↓ 选行 · ←→/回车 调值 · 空格/P 开始 · Esc/Q 返回（鼠标可点）。
    fn training_update(&mut self, ctx: &Context) {
        use ggez::input::keyboard::Key;
        use ggez::input::mouse::MouseButton;
        use winit::keyboard::NamedKey;
        let pressed = |nm: NamedKey| ctx.keyboard.is_logical_key_just_pressed(&Key::Named(nm));
        let m = ui::mouse_design(ctx);
        let mut start = false;
        let mut back = false;
        let mut click_adjust = false;
        if ctx.mouse.button_just_pressed(MouseButton::Left) {
            for a in self.training_hitboxes.hits_at(m) {
                match a {
                    TrainingAction::Row(i) => {
                        self.training_row = i;
                        click_adjust = true;
                    }
                    TrainingAction::Start => start = true,
                    TrainingAction::Back => back = true,
                }
            }
        }
        if back || self.char_just(ctx, "q") || pressed(NamedKey::Escape) {
            self.training_open = false;
            self.audio.play(audio::AudioCue::UiCancel);
            return;
        }
        // 开始：**回车**（主）/ 空格（别名）。
        // 注：winit 的空格是 `NamedKey::Space`，不是字符 `" "` → 旧写法 `char_just(ctx, " ")` 永远不成立（这就是“按空格没反应”的根因）。
        if start || pressed(NamedKey::Enter) || space_just(ctx) {
            self.training_open = false;
            self.enter_solo();
            return;
        }
        if pressed(NamedKey::ArrowUp) {
            self.training_row = (self.training_row + TRAINING_ROWS - 1) % TRAINING_ROWS;
            self.audio.play(audio::AudioCue::UiMove);
        }
        if pressed(NamedKey::ArrowDown) {
            self.training_row = (self.training_row + 1) % TRAINING_ROWS;
            self.audio.play(audio::AudioCue::UiMove);
        }
        // 调值：←/→ 或 鼠标点击行（**不用回车**，回车留给“开始”）。
        let mut delta = 0i32;
        if pressed(NamedKey::ArrowLeft) {
            delta -= 1;
        }
        if pressed(NamedKey::ArrowRight) || click_adjust {
            delta += 1;
        }
        if delta != 0 {
            self.training_adjust(delta);
        }
    }

    /// 「训练场设置」面板（进入 Solo 前的极简配置：靶子数量 / 靶子移动）。
    fn draw_training(&mut self, ctx: &mut Context) -> GameResult {
        let mut canvas = graphics::Canvas::from_frame(ctx, graphics::Color::from_rgb(18, 20, 26));
        ui::set_design_coordinates(&mut canvas, ctx);
        self.training_hitboxes.clear();
        let mouse = ui::mouse_design(ctx);
        let (sw, sh) = ui::view_size(ctx);
        let cx = sw / 2.0;
        ui::text_center(
            &mut canvas, ctx, i18n::t("训练场设置"), 34.0, ui::theme::accent(), cx, sh * 0.22,
        )?;
        let panel = layout::centered_panel(sw, sh, 0.62, 0.42);
        let (px, py, pw, ph) = (panel.x, panel.y, panel.w, panel.h);
        let content = graphics::Rect::new(px + 24.0, py + 20.0, pw - 48.0, ph - 100.0);
        for i in 0..TRAINING_ROWS {
            let r = layout::row_in(content, i, TRAINING_ROWS);
            let sel = i == self.training_row;
            let hover = r.contains(mouse);
            ui::paint_row(&mut canvas, ctx, r, sel, hover)?;
            let col = if sel { ui::theme::accent() } else { ui::theme::text() };
            let label = match i {
                0 => i18n::t("靶子数量"),
                1 => i18n::t("靶子移动"),
                2 => i18n::t("岩浆（出界）"),
                3 => i18n::t("缩圈"),
                _ => i18n::t("障碍物"),
            };
            ui::text_left(&mut canvas, ctx, label, ui::theme::BODY, col, r.x + 14.0, r.y + 8.0)?;
            ui::text_right(
                &mut canvas, ctx, &self.training_value_text(i), ui::theme::BODY, col,
                r.x + r.w - 14.0, r.y + 8.0,
            )?;
            self.training_hitboxes.push((r, TrainingAction::Row(i)));
        }
        // 底部：开始（主） / 返回
        let bwe = 150.0;
        let bh = 32.0;
        let start_r = graphics::Rect::new(cx - bwe - 8.0, py + ph - bh - 16.0, bwe, bh);
        let back_r = graphics::Rect::new(cx + 8.0, py + ph - bh - 16.0, bwe, bh);
        for (r, label, act, primary) in [
            (start_r, i18n::t("开始训练"), TrainingAction::Start, true),
            (back_r, i18n::t("返回  [Esc]"), TrainingAction::Back, false),
        ] {
            let hover = r.contains(mouse);
            ui::paint_row(&mut canvas, ctx, r, primary && !hover, hover)?;
            let col = if primary {
                ui::theme::accent()
            } else if hover {
                ui::theme::text()
            } else {
                ui::theme::text_dim()
            };
            ui::text_center(
                &mut canvas, ctx, label, ui::theme::SMALL, col, r.x + bwe / 2.0, r.y + 8.0,
            )?;
            self.training_hitboxes.push((r, act));
        }
        ui::text_center(
            &mut canvas, ctx,
            i18n::t("↑/↓ 选择 · ←/→ 或点击 调整 · **回车** 开始训练 · Esc/Q 返回"),
            ui::theme::SMALL, ui::theme::text_dim(), cx, py + ph + 30.0,
        )?;
        ui::text_center(
            &mut canvas, ctx,
            i18n::t("对局中按 F5 重置训练场"),
            ui::theme::SMALL, ui::theme::text_dim(), cx, py + ph + 52.0,
        )?;
        canvas.finish(ctx)?;
        Ok(())
    }

    fn draw_menu(&mut self, ctx: &mut Context) -> GameResult {
        if self.settings_open {
            return self.draw_settings(ctx);
        }
        if self.training_open {
            return self.draw_training(ctx);
        }
        let mut canvas = graphics::Canvas::from_frame(ctx, graphics::Color::from_rgb(18, 20, 26));
        ui::set_design_coordinates(&mut canvas, ctx);
        let (sw, sh) = ui::view_size(ctx);
        let cx = sw / 2.0;

        // 标题区（上移，给 4 张卡片 + 底部提示留出空间，避免重叠）
        let title = i18n::t("圆圈之战 Circle Brawl");
        draw_text(&mut canvas, ctx, title, 54.0, graphics::Color::from_rgb(255, 210, 120), Point2 { x: cx, y: 64.0 }, true)?;
        draw_text(&mut canvas, ctx, i18n::t("—— 选择对战模式 ——"), 22.0, graphics::Color::from_rgb(200, 205, 215), Point2 { x: cx, y: 124.0 }, true)?;

        // 卡片几何由 `main_menu_card_rect` 统一提供（与点击命中盒同源，避免再次错位）。

        #[cfg(feature = "steam")]
        let in_lobby_menu = self.steam_lobby_menu || self.steam_lobby_create || self.steam_lobby_list;
        #[cfg(not(feature = "steam"))]
        let in_lobby_menu = false;

        // Steam 大厅：建房设置 / 房间列表 / 大厅主界面三种子界面。
        if in_lobby_menu {
            // LAYOUT-CLEAR: lobby sub-screen clears the canvas before drawing
            // **清屏**：主菜单的标题/卡片/提示已经画在同一张画布上；子界面直接叠画会让它们透在
            // 下面（用户看到的"创建房间"下面还有一行"圆圈之战 Circle Brawl"就是此因）。
            // 注意必须清在**这里**（菜单内容之后、子界面之前），早一步清等于没清。
            #[cfg(feature = "steam")]
            {
                let bg = Mesh::new_rectangle(
                    &ctx.gfx,
                    DrawMode::fill(),
                    graphics::Rect::new(0.0, 0.0, sw, sh),
                    Color::from_rgb(18, 20, 26),
                )?;
                canvas.draw(&bg, graphics::DrawParam::new());
            }
            // 建房设置界面。
            #[cfg(feature = "steam")]
            // CREATE-BRANCH: unified settings editor in create mode
            if self.steam_lobby_create {
                // 统一设置界面（创建模式）：与房内 `O` 同一个编辑器。
                self.draw_room_cfg_editor(&mut canvas, ctx)?;
                canvas.finish(ctx)?;
                return Ok(());
            }
            // 房间列表界面。
            #[cfg(feature = "steam")]
            if self.steam_lobby_list {
                self.draw_steam_lobby_list(&mut canvas, ctx)?;
                self.draw_lobby_overlays(&mut canvas, ctx)?;
                canvas.finish(ctx)?;
                return Ok(());
            }
            // 大厅主界面：创建 / 加入 / 返回（主题行样式 + 鼠标可点）。
            #[cfg(feature = "steam")]
            {
                use ui::theme;
                self.lobby_hitboxes.clear();
                let subs: [(&str, &str, &str, LobbyListAction); 3] = [
                    ("创建房间", "选房间名与玩家人数，然后进入房间", "H", LobbyListAction::MenuCreate),
                    ("加入房间", "从房间列表选择并加入", "J", LobbyListAction::MenuJoin),
                    ("返回主菜单", "回到主菜单选择", "Q", LobbyListAction::MenuBack),
                ];
                ui::text_center(&mut canvas, ctx, i18n::t("Steam 对战 · 大厅"), 34.0, theme::accent(), cx, sh * 0.15)?;
                ui::text_center(
                    &mut canvas, ctx,
                    &i18n::tf("本端版本 v{v}，仅同版本可联机", &[("v", game_core::PROTOCOL_VERSION.to_string())]),
                    17.0, theme::text_dim(), cx, sh * 0.15 + 34.0,
                )?;
                let row_w = (sw * 0.62).min(600.0);
                let row_h = 88.0;
                let gap_m = 18.0;
                let row_x = cx - row_w / 2.0;
                let mpos = ui::mouse_design(ctx);
                for (i, (name, desc, key, act)) in subs.into_iter().enumerate() {
                    let y = MAIN_MENU_CARD_Y0 + (i as f32) * (row_h + gap_m);
                    let rect = graphics::Rect::new(row_x, y, row_w, row_h);
                    let selected = i == self.steam_lobby_selection;
                    let hover = !selected && rect.contains(mpos);
                    ui::paint_row(&mut canvas, ctx, rect, selected, hover)?;
                    let name_col = if selected { Color::WHITE } else { theme::text() };
                    ui::text_left(
                        &mut canvas, ctx,
                        &format!("{}{}", if selected { "▶ " } else { "  " }, i18n::t(name)),
                        28.0, name_col, row_x + 20.0, y + 22.0,
                    )?;
                    ui::text_left(&mut canvas, ctx, i18n::t(desc), 16.0, theme::text_dim(), row_x + 20.0, y + 58.0)?;
                    ui::text_right(
                        &mut canvas, ctx, &format!("[{key}]"), 22.0,
                        if selected || hover { theme::accent() } else { theme::text_dim() },
                        row_x + row_w - 20.0, y + row_h / 2.0 - 12.0,
                    )?;
                    self.lobby_hitboxes.push((rect, act));
                }
                // 失败提示（加入失败/房间已满/进入房间失败）红字展示，返回菜单后可见。
                if let Some(err) = self.steam_lobby_error.as_ref() {
                    ui::text_center(
                        &mut canvas, ctx, err, 20.0,
                        Color::from_rgb(255, 130, 120), cx,
                        MAIN_MENU_CARD_Y0 + 3.0 * (row_h + gap_m) + 6.0,
                    )?;
                }
            }
            #[cfg(not(feature = "steam"))]
            {
                draw_text(&mut canvas, ctx, i18n::t("Steam 未启用"), 34.0, graphics::Color::from_rgb(255, 210, 120), Point2 { x: cx, y: sh * 0.36 }, true)?;
                draw_text(&mut canvas, ctx, i18n::t("需要 --features client/steam 构建"), 20.0, Color::from_rgb(200, 205, 215), Point2 { x: cx, y: sh * 0.44 }, true)?;
            }
            ui::text_center(&mut canvas, ctx, i18n::t("↑/↓ 选择    回车 确认    H/J/Q 快捷键"), 18.0, Color::from_rgb(160, 168, 182), cx, sh * 0.90)?;
            canvas.finish(ctx)?;
            return Ok(());
        }

        // 主菜单三个入口卡片
        let items: [(u8, &str, &str); 4] = [
            (1, "单机技能试验场", "无 AI 自由试技能与数值（进入后配置技能开始）"),
            (2, "局域网对战", "同机/内网：命令行 --host <port> / --join <host:port>"),
            (3, "Steam 在线对战", "联网与好友实时对抗（进入 Steam 大厅）"),
            (4, "设置", "本机音量与静音（F10 快捷静音）"),
        ];
        let mpos = ui::mouse_design(ctx);
        for (i, (num, name, desc)) in items.iter().enumerate() {
            let card = main_menu_card_rect(sw, i);
            let selected = i == self.menu_selection;
            let hover = !selected && card.contains(mpos);
            // 选中卡片：高亮背景条；悬停：中亮；未选中：深灰背景。
            let bg_color = if selected {
                Color::from_rgb(52, 60, 74)
            } else if hover {
                Color::from_rgb(40, 46, 58)
            } else {
                Color::from_rgb(28, 31, 38)
            };
            let bg = Mesh::new_rectangle(&ctx.gfx, DrawMode::fill(), card, bg_color)?;
            canvas.draw(&bg, graphics::DrawParam::new());
            let mark = if selected { "[v]" } else { "[ ]" };
            let name_col = if selected { Color::WHITE } else { Color::from_rgb(210, 214, 225) };
            draw_text(&mut canvas, ctx, &format!("[{num}]  {mark}{}", i18n::t(name)), 30.0, name_col, Point2 { x: cx, y: card.y + card.h * 0.5 - 16.0 }, true)?;
            draw_text(&mut canvas, ctx, i18n::t(desc), 17.0, Color::from_rgb(150, 156, 172), Point2 { x: cx, y: card.y + card.h * 0.5 + 20.0 }, true)?;
        }

        // 底部操作提示条（卡片下方，不重叠）
        draw_text(&mut canvas, ctx, i18n::t("↑/↓ 选择    回车 确认    或直接按数字键"), 18.0, graphics::Color::from_rgb(160, 168, 182), Point2 { x: cx, y: sh - 34.0 }, true)?;
        // 局域网等需在 GUI 外接管的提示（拾取对应卡片后显示，避免只 eprintln 看不到）。
        if !self.menu_hint.is_empty() {
            draw_text(&mut canvas, ctx, i18n::t(&self.menu_hint), 19.0, graphics::Color::from_rgb(255, 200, 120), Point2 { x: cx, y: sh - 76.0 }, true)?;
        }
        // R5c：上一局归队提示。
        #[cfg(feature = "steam")]
        if let Some(rj) = self.steam_rejoin_prompt.as_ref() {
            // H2：提示带轮次/人数/房名（房名空则省略）。
            let room = rj.room_name.trim();
            let line = if room.is_empty() {
                i18n::tf(
                    "上一局：第 {round} 轮 · {n} 人 · 按 Y 归队，Delete 忽略",
                    &[("round", rj.round.to_string()), ("n", rj.participants.len().to_string())],
                )
            } else {
                i18n::tf(
                    "上一局「{room}」：第 {round} 轮 · {n} 人 · 按 Y 归队，Delete 忽略",
                    &[
                        ("room", room.to_string()),
                        ("round", rj.round.to_string()),
                        ("n", rj.participants.len().to_string()),
                    ],
                )
            };
            draw_text(&mut canvas, ctx, &line, 19.0, graphics::Color::from_rgb(140, 230, 160), Point2 { x: cx, y: sh - 110.0 }, true)?;
        } else if let Some(note) = self.steam_rejoin_note.as_ref() {
            draw_text(&mut canvas, ctx, note, 19.0, graphics::Color::from_rgb(235, 190, 140), Point2 { x: cx, y: sh - 110.0 }, true)?;
        }
        canvas.finish(ctx)?;
        Ok(())
    }

    /// 连接中界面（S12 异步建厅/加入期间）：显示状态/转圈/已等待时长，并可取消。
    #[cfg(feature = "steam")]
    fn draw_steam_connecting(&self, ctx: &mut Context) -> GameResult {
        let mut canvas = graphics::Canvas::from_frame(ctx, graphics::Color::from_rgb(18, 20, 26));
        ui::set_design_coordinates(&mut canvas, ctx);
        let (sw, sh) = ui::view_size(ctx);
        let cx = sw / 2.0;
        let is_host = matches!(self.steam_lobby_pending, Some(SteamLobbyPending::Host { .. }));
        let status = if is_host { "正在创建房间…" } else { "正在加入房间…" };
        let title = if is_host { "创建房间" } else { "加入房间" };
        // 居中面板（与技能/商店/房间列表一致的风格）。
        let panel = layout::centered_panel(sw, sh, 0.5, 0.4);
        let panel_bg = Mesh::new_rectangle(
            &ctx.gfx, DrawMode::fill(),
            graphics::Rect::new(panel.x, panel.y, panel.w, panel.h),
            Color::from_rgba(22, 26, 36, 245),
        )?;
        canvas.draw(&panel_bg, graphics::DrawParam::new());
        // 顶部标题 + 当前阶段
        ui::text_center(&mut canvas, ctx, title, 30.0, ui::theme::accent(), cx, panel.y + 30.0)?;
        ui::text_center(&mut canvas, ctx, status, 34.0, ui::theme::text(), cx, panel.y + panel.h * 0.32)?;
        ui::text_center(&mut canvas, ctx, "正在连接 Steam 大厅，请稍候", 18.0, ui::theme::text_dim(), cx, panel.y + panel.h * 0.32 + 36.0)?;
        // 转圈动画（基于帧，无需额外字段）
        let spinner = ["|", "/", "-", "\\"][(self.frame as usize / 8) % 4];
        ui::text_center(&mut canvas, ctx, spinner, 30.0, ui::theme::ok(), cx, panel.y + panel.h * 0.62)?;
        // 已等待时长（连接界面让用户知道是否在卡住）
        if let Some(t0) = self.steam_lobby_pending_since {
            let waited = ctx.time.time_since_start().as_secs_f64() - t0;
            ui::text_center(&mut canvas, ctx, &i18n::tf("已等待 {secs}s", &[("secs", format!("{waited:.1}"))]), 17.0, ui::theme::text_dim(), cx, panel.y + panel.h * 0.62 + 34.0)?;
        }
        ui::text_center(&mut canvas, ctx, "按 Q / Esc 取消", 18.0, ui::theme::text_dim(), cx, panel.y + panel.h - 26.0)?;
        canvas.finish(ctx)?;
        Ok(())
    }

    /// 房主提前离开后的提示覆盖层（A）：等待 Steam 移除断线房主并自动移交 owner；超时后可按 Q 返回主菜单。
    #[cfg(feature = "steam")]
    fn draw_steam_host_left_overlay(&self, ctx: &mut Context) -> GameResult {
        let mut canvas = graphics::Canvas::from_frame(ctx, graphics::Color::from_rgb(18, 20, 26));
        ui::set_design_coordinates(&mut canvas, ctx);
        let (sw, sh) = ui::view_size(ctx);
        let cx = sw / 2.0;
        let cy = sh / 2.0;
        let remaining = self.steam_room_clock.remaining(ctx.time.time_since_start());
        draw_text(&mut canvas, ctx, "暂未收到房主回应", 44.0, graphics::Color::from_rgb(255, 130, 120), Point2 { x: cx, y: cy - 40.0 }, true)?;
        if !remaining.is_zero() {
            let secs = remaining.as_secs_f64().ceil() as u64;
            let line = format!("等待恢复通信或 Steam 移交房主…（最多约 {secs}s）");
            draw_text(&mut canvas, ctx, &line, 22.0, graphics::Color::from_rgb(200, 205, 215), Point2 { x: cx, y: cy + 8.0 }, true)?;
            draw_text(&mut canvas, ctx, "Steam 会自动把房主移交给仍在线的成员（约需数十秒）", 20.0, graphics::Color::from_rgb(170, 178, 190), Point2 { x: cx, y: cy + 44.0 }, true)?;
        } else {
            draw_text(&mut canvas, ctx, "等待 Steam 移交超时", 22.0, graphics::Color::from_rgb(200, 205, 215), Point2 { x: cx, y: cy + 8.0 }, true)?;
            draw_text(&mut canvas, ctx, "按 Q / 回车 / Esc 返回主菜单", 20.0, graphics::Color::from_rgb(150, 200, 255), Point2 { x: cx, y: cy + 56.0 }, true)?;
        }
        canvas.finish(ctx)?;
        Ok(())
    }

    /// 绘制「房间列表」界面：公开大厅列表（房主昵称/房名/人数/备注），当前选中高亮。
    #[cfg(feature = "steam")]
    fn draw_steam_lobby_list(&mut self, canvas: &mut Canvas, ctx: &Context) -> GameResult {
        let (sw, sh) = ui::view_size(ctx);
        let cx = sw / 2.0;
        let pad = ui::theme::PAD;
        let mouse = ui::mouse_design(ctx);
        self.lobby_hitboxes.clear();

        // 遮罩（与技能/商店页一致）
        let dim = Mesh::new_rectangle(
            &ctx.gfx, DrawMode::fill(),
            graphics::Rect::new(0.0, 0.0, sw, sh),
            Color::from_rgba(8, 10, 16, 210),
        )?;
        canvas.draw(&dim, graphics::DrawParam::new());

        // 标题 + 右上状态（搜索中 / 当前筛选 / 总数）
        ui::text_center(canvas, ctx, "加入房间", 34.0, ui::theme::accent(), cx, sh * 0.11)?;
        let filter_name = if self.steam_list_mode_filter == 0 {
            i18n::t("全部").to_string()
        } else {
            i18n::t(game_core::meta::MatchState::mode_name(self.steam_list_mode_filter)).to_string()
        };
        let status = match self.steam_search {
            steam::RoomSearch::Idle | steam::RoomSearch::Searching => i18n::t("搜索中…").to_string(),
            steam::RoomSearch::Failed(_) => String::new(),
            steam::RoomSearch::Complete => i18n::tf("模式：[{mode}]    共 {n} 个", &[("mode", filter_name), ("n", self.steam_list_lobbies.len().to_string())]),
        };
        ui::text_right(canvas, ctx, &status, 18.0, ui::theme::text_dim(), sw - pad, sh * 0.11)?;

        // 面板几何：左列表 + 右详情
        let panel_y = sh * 0.19;
        let panel_h = sh * 0.66;
        let list_w = (sw * 0.56).max(360.0);
        let list_x = pad;
        let det_x = list_x + list_w + pad;
        let det_w = (sw - det_x - pad).max(220.0);

        const ROW_H: f32 = 56.0;
        const VISIBLE: usize = 9;

        if self.steam_list_lobbies.is_empty() {
            // 空态（搜索中 / 筛选无结果 / 真没有）——与旧文案一致
            let (title, sub, col) = if let steam::RoomSearch::Failed(reason) = self.steam_search {
                (reason, "请检查 Steam 连接，按 R 重新搜索", Color::from_rgb(255, 130, 120))
            } else if self.steam_search != steam::RoomSearch::Complete {
                ("搜索中…", "正在向 Steam 查询公开房间，请稍候", ui::theme::text())
            } else if self.steam_list_mode_filter != 0 && !self.steam_list_all.is_empty() {
                ("（无此模式的房间）", "按 F 切换筛选条件，或 R 重新搜索", ui::theme::ok())
            } else {
                ("（暂无可加入的房间）", "让好友先创建房间，或按 R 重新搜索", ui::theme::text_dim())
            };
            ui::text_center(canvas, ctx, title, 26.0, col, list_x + list_w / 2.0, panel_y + panel_h * 0.42)?;
            ui::text_center(canvas, ctx, sub, 18.0, ui::theme::text_dim(), list_x + list_w / 2.0, panel_y + panel_h * 0.42 + 40.0)?;
        } else {
            let n = self.steam_list_lobbies.len();
            let start = self.steam_list_scroll.min(n.saturating_sub(1));
            let end = (start + VISIBLE).min(n);
            // 列头
            ui::text_left(canvas, ctx, "房间 / 房主", 17.0, ui::theme::text_dim(), list_x + 10.0, panel_y - 8.0)?;
            ui::text_right(canvas, ctx, "人数 · 模式", 17.0, ui::theme::text_dim(), list_x + list_w - 10.0, panel_y - 8.0)?;
            let mut y = panel_y + 18.0;
            for i in start..end {
                let selected = i == self.steam_list_selection;
                let rect = graphics::Rect::new(list_x, y, list_w, ROW_H - 6.0);
                let hover = !selected && rect.contains(mouse);
                ui::paint_row(canvas, ctx, rect, selected, hover)?;

                // 逐行取字段（不持有引用跨过 `lobby_hitboxes.push`）
                let (l_name, l_owner, l_members, l_limit, l_mode, l_note, l_ver, custom_n) = {
                    let l = &self.steam_list_lobbies[i];
                    let owner = self
                        .steam_sess
                        .as_ref()
                        .map(|s| {
                            let id = net_steam::steamworks::SteamId::from_raw(l.owner);
                            s.transport.friends().get_friend(id).name()
                        })
                        .unwrap_or_else(|| i18n::t("房主").to_string());
                    let custom = l
                        .settings
                        .as_deref()
                        .and_then(game_core::meta::MatchConfig::from_meta_string)
                        .map(|c| c.non_default_setting_count())
                        .unwrap_or(0);
                    (l.name.clone(), owner, l.members, l.limit, l.mode, l.note.clone(), l.version, custom)
                };
                let ver_ok = l_ver == Some(game_core::PROTOCOL_VERSION);
                let name_col = if !ver_ok {
                    Color::from_rgb(220, 120, 110)
                } else if selected {
                    Color::WHITE
                } else {
                    ui::theme::text()
                };
                let right = format!("{}/{}    {}", l_members, l_limit, i18n::t(game_core::meta::MatchState::mode_name(l_mode)));
                ui::text_left(canvas, ctx, &format!("{l_name}    {l_owner}"), 22.0, name_col, list_x + 12.0, y + 10.0)?;
                ui::text_right(canvas, ctx, &right, 16.0, ui::theme::text_dim(), list_x + list_w - 12.0, y + 12.0)?;
                // 第二行：备注 + 自定义项 + 版本
                let mut meta = String::new();
                if !l_note.is_empty() {
                    meta.push_str(&l_note);
                }
                if custom_n > 0 {
                    if !meta.is_empty() {
                        meta.push_str("    ");
                    }
                    meta.push_str(&i18n::tf("房间设置：自定义 {n} 项", &[("n", custom_n.to_string())]));
                }
                if !ver_ok {
                    if !meta.is_empty() {
                        meta.push_str("    ");
                    }
                    meta.push_str(&i18n::tf("[版本不符 {ver:?}]", &[("ver", format!("{l_ver:?}"))]));
                }
                if !meta.is_empty() {
                    let mcol = if ver_ok { ui::theme::text_dim() } else { Color::from_rgb(220, 140, 130) };
                    ui::text_left(canvas, ctx, &meta, 15.0, mcol, list_x + 12.0, y + 34.0)?;
                }
                self.lobby_hitboxes.push((rect, LobbyListAction::Row(i)));
                y += ROW_H;
            }
            if n > VISIBLE {
                ui::text_right(canvas, ctx, &format!("{}-{} / {n}", start + 1, end), 16.0, ui::theme::text_dim(), list_x + list_w, panel_y + panel_h + 16.0)?;
            }

            // 右侧详情：选中房间
            let sel = self.steam_list_selection.min(n - 1);
            let det_rect = graphics::Rect::new(det_x, panel_y, det_w, panel_h);
            let det_bg = Mesh::new_rectangle(&ctx.gfx, DrawMode::fill(), det_rect, ui::theme::row_bg())?;
            canvas.draw(&det_bg, graphics::DrawParam::new());
            ui::text_left(canvas, ctx, "房间详情", 18.0, ui::theme::accent(), det_x + 12.0, panel_y + 10.0)?;
            let (d_name, d_owner, d_members, d_limit, d_mode, d_note, d_ver) = {
                let dl = &self.steam_list_lobbies[sel];
                let owner = self
                    .steam_sess
                    .as_ref()
                    .map(|s| {
                        let id = net_steam::steamworks::SteamId::from_raw(dl.owner);
                        s.transport.friends().get_friend(id).name()
                    })
                    .unwrap_or_else(|| i18n::t("房主").to_string());
                (dl.name.clone(), owner, dl.members, dl.limit, dl.mode, dl.note.clone(), dl.version)
            };
            let ver_ok = d_ver == Some(game_core::PROTOCOL_VERSION);
            let mut dy = panel_y + 46.0;
            let mut line = |dy: &mut f32, label: &str, val: &str, col: Color| -> GameResult {
                ui::text_left(canvas, ctx, &format!("{label}{val}"), 18.0, col, det_x + 12.0, *dy)?;
                *dy += 28.0;
                Ok(())
            };
            line(&mut dy, i18n::t("房间名："), &d_name, ui::theme::text())?;
            line(&mut dy, i18n::t("房主："), &d_owner, ui::theme::text())?;
            line(&mut dy, i18n::t("人数："), &format!("{d_members}/{d_limit}"), ui::theme::text())?;
            line(&mut dy, i18n::t("模式："), i18n::t(game_core::meta::MatchState::mode_name(d_mode)), ui::theme::text())?;
            if ver_ok {
                line(&mut dy, i18n::t("版本："), i18n::t("兼容"), ui::theme::ok())?;
            } else {
                line(&mut dy, i18n::t("版本："), &i18n::tf("{ver:?}（不兼容）", &[("ver", format!("{d_ver:?}"))]), Color::from_rgb(220, 130, 120))?;
            }
            if !d_note.is_empty() {
                ui::text_left(canvas, ctx, i18n::t("备注："), 17.0, ui::theme::text_dim(), det_x + 12.0, dy)?;
                dy += 22.0;
                ui::text_wrapped(canvas, ctx, &d_note, 16.0, ui::theme::text(), det_x + 12.0, dy, det_w - 24.0)?;
            }
        }

        // 底部操作条（可点：加入 / 刷新 / 筛选 / 返回）；Join 为主操作。
        let hint_y = sh * 0.93;
        let btns = [
            ("回车 加入", LobbyListAction::Join, true),
            ("R 刷新", LobbyListAction::Refresh, false),
            ("F 筛选", LobbyListAction::Filter, false),
            ("Q 返回", LobbyListAction::Back, false),
        ];
        let bw = 122.0;
        let bh = 34.0;
        let total_w = bw * btns.len() as f32 + pad * (btns.len() as f32 - 1.0);
        let mut bx = cx - total_w / 2.0;
        for (label, act, primary) in btns {
            let r = graphics::Rect::new(bx, hint_y - bh / 2.0, bw, bh);
            let hover = r.contains(mouse);
            ui::paint_row(canvas, ctx, r, primary && !hover, hover)?;
            let col = if hover {
                ui::theme::text()
            } else if primary {
                ui::theme::accent()
            } else {
                ui::theme::text_dim()
            };
            ui::text_center(canvas, ctx, label, 18.0, col, bx + bw / 2.0, hint_y)?;
            self.lobby_hitboxes.push((r, act));
            bx += bw + pad;
        }
        if let Some(err) = self.steam_lobby_error.as_ref() {
            ui::text_center(canvas, ctx, err, 19.0, Color::from_rgb(255, 130, 120), cx, hint_y - 34.0)?;
        }
        Ok(())
    }
}


/// 画一条「闪电」折线：`N` 段、沿法线做**确定性抖动**（`seed` 固定、`t` 随时间缓慢流动）。
///
/// 用途：锁链（S019）的连线——098c 用 War3 闪电 `AddLightningEx("AFOD")`（每 tick `MoveLightningEx` 更新）
/// 与红链切割用的 `"CLSB"`；这里用折线近似。两端不抖、中间抖（更接近闪电外观）。
#[allow(clippy::too_many_arguments)]
fn draw_lightning_polyline(
    canvas: &mut Canvas,
    ctx: &Context,
    a: Point2<f32>,
    b: Point2<f32>,
    width: f32,
    color: Color,
    jag: f32,
    seed: f32,
    t: f32,
) -> GameResult {
    const N: usize = 7;
    let d = Point2 { x: b.x - a.x, y: b.y - a.y };
    let len = (d.x * d.x + d.y * d.y).sqrt().max(1.0);
    let normal = Point2 { x: -d.y / len, y: d.x / len };
    let mut pts: Vec<Point2<f32>> = Vec::with_capacity(N);
    for i in 0..N {
        let f = i as f32 / (N - 1) as f32;
        let amp = if i == 0 || i == N - 1 { 0.0 } else { jag };
        let phase = seed * 12.9898 + i as f32 * 78.233 + t * 9.0;
        let off = (phase.sin() * 0.7 + (phase * 1.7).sin() * 0.3) * amp;
        pts.push(Point2 {
            x: a.x + d.x * f + normal.x * off,
            y: a.y + d.y * f + normal.y * off,
        });
    }
    let line = Mesh::new_line(&ctx.gfx, &pts, width, color)?;
    canvas.draw(&line, graphics::DrawParam::new());
    Ok(())
}

/// 098c `AI`：被击杀者本回合造成伤害为 0 ⇒ Ludicrous Kill。
fn is_ludicrous_kill(world: &game_core::world::World, victim: u32) -> bool {
    world.round_damage_of(victim) <= 0.0
}

fn player_color(id: u32, me: u32) -> Color {
    if id == me {
        Color::from_rgb(90, 200, 160)
    } else {
        const PALETTE: [[u8; 3]; 10] = [
            [240, 120, 100],
            [100, 150, 240],
            [245, 200, 90],
            [180, 120, 220],
            [90, 210, 230],
            [240, 160, 60],
            [150, 220, 120],
            [230, 130, 200],
            [160, 180, 90],
            [200, 140, 110],
        ];
        let c = PALETTE[(id as usize) % PALETTE.len()];
        Color::from_rgb(c[0], c[1], c[2])
    }
}

fn hp_color(ratio: f32) -> Color {
    if ratio > 0.5 {
        Color::from_rgb(90, 220, 130)
    } else if ratio > 0.25 {
        Color::from_rgb(240, 200, 70)
    } else {
        Color::from_rgb(235, 80, 70)
    }
}

/// 学习界面可点击元素的动作（U2）。
#[derive(Copy, Clone, Debug, PartialEq)]
enum LearnAction {
    /// 选中技能树
    Tree(game_core::skill::CastKey),
    /// 选中树内第 i 个技能（点击名称=查看详情，不直接购买）
    Skill(usize),
    /// 点击时保留绘制按钮所对应的玩家、轮次和操作，不重新解释当前选项。
    Order(ShopOrder),
    /// 商店：选中某一行查看详情（不直接买卖）
    ShopSelect(game_core::item::ItemId),
    /// 购买精通（0=生命 1=范围 2=射程 3=背包）
    Mastery(usize),
    /// 切换到第 i 页
    Page(u8),
    /// 切换商店大类（0=机动 1=防御续航 2=攻击特殊）——补齐鼠标点击（U3）
    Category(u8),
}

/// 客户端本地表现：飘字（伤害/治疗数字）。世界坐标 + 向上漂移。
///
/// **纯客户端、不进快照**：由绘制期间的 hp 差分推导（见 `Game::update_presentation`），
/// 与确定性无关（PRESENTATION_PLAN §5）。
#[derive(Clone, Debug)]
struct FloatText {
    /// 生成时的世界坐标。
    pos: Vec2,
    text: String,
    color: Color,
    life: f32,
    max_life: f32,
}

/// 客户端本地表现：屏幕右上角的击杀信息流条目。
#[derive(Clone, Debug)]
struct KillFeedEntry {
    text: String,
    color: Color,
    life: f32,
    max_life: f32,
}

/// 客户端本地表现：屏幕中上横幅（首杀 / 连杀 / 击杀播报）。
#[derive(Clone, Debug)]
struct Banner {
    text: String,
    color: Color,
    life: f32,
    max_life: f32,
}

/// 飘字存活秒数。
const FLOAT_TEXT_LIFE: f32 = 1.0;
/// 横幅存活秒数。
const BANNER_LIFE: f32 = 2.6;
/// 击杀信息流每条停留时长（秒）与上限。
const KILL_FEED_LIFE: f32 = 5.0;
const KILL_FEED_MAX: usize = 5;
/// 098c 多重击杀窗口（`Wn` = 9 秒）：同一击杀者在该窗口内的连续击杀计数。
const MULTIKILL_WINDOW_SECS: f32 = 9.0;

/// Arena-shrink warning thresholds (seconds), descending.
const SHRINK_WARN_SECS: [f64; 3] = [5.0, 3.0, 1.0];

/// Newly crossed shrink-warning thresholds: bit0=5s, bit1=3s, bit2=1s.
fn shrink_warn_bits(remaining: f64, played: u8) -> u8 {
    let mut out = 0u8;
    for (i, secs) in SHRINK_WARN_SECS.iter().enumerate() {
        if remaining <= *secs && remaining > 0.0 && (played & (1 << i)) == 0 {
            out |= 1 << i;
        }
    }
    out
}
/// 触发飘字的最小血量变化（过滤回血等微小变化）。
const PRESENTATION_MIN_DELTA: f32 = 1.0;
/// 飘字/横幅数量上限（防刷屏）。
const PRESENTATION_MAX_FLOATS: usize = 64;
const PRESENTATION_MAX_BANNERS: usize = 5;
/// 命中闪光存活秒数（P3-1）。
const HIT_FLASH_LIFE: f32 = 0.18;
/// 命中火花存活秒数（P3-1）。
const HIT_SPARK_LIFE: f32 = 0.22;
/// 死亡扩散圆环存活秒数（P3-2）。
const DEATH_RING_LIFE: f32 = 0.6;
/// 死亡残影存活秒数（P3-2）。
const DEATH_AFTERIMAGE_LIFE: f32 = 0.4;
/// P4-1 技能就绪脉冲高亮存活秒数。
const SKILL_READY_PULSE_LIFE: f32 = 0.5;
/// P3-3 柱子碎裂碎片存活秒数。
const PILLAR_DEBRIS_LIFE: f32 = 0.6;
/// P3-3 爆炸扩散圆环存活秒数。
const EXPLODE_RING_LIFE: f32 = 0.45;
/// 接触 AoE（bA/SI）圈存活秒数。
const SPLASH_RING_LIFE: f32 = 0.4;
/// 治疗脉冲（虔诚）圈存活秒数。
const HEAL_PULSE_LIFE: f32 = 0.7;

/// P4-3 状态图标：一个 buff/状态对应一个小方块（单字 + 颜色）。
#[derive(Clone, Copy, Debug, PartialEq)]
struct StatusIcon {
    label: &'static str,
    color: [u8; 3],
}

/// P4-3：玩家当前状态的图标序列（按优先级）。纯函数，便于单测。
fn active_status_icons(p: &game_core::player::Player) -> Vec<StatusIcon> {
    use game_core::player::BuffKind;
    let mut v = Vec::new();
    // 关键窗口 / 增益
    if p.parry_ready {
        v.push(StatusIcon { label: "格", color: [120, 230, 220] });
    }
    if p.burning {
        v.push(StatusIcon { label: "燃", color: [255, 140, 60] });
    }
    if p.phoenix_remaining > Fix64::ZERO {
        v.push(StatusIcon { label: "凤", color: [255, 170, 80] });
    }
    if p.has_buff(BuffKind::Boost) {
        v.push(StatusIcon { label: "疾", color: [130, 230, 130] });
    }
    if p.has_buff(BuffKind::Haste) {
        v.push(StatusIcon { label: "迅", color: [160, 240, 160] });
    }
    if p.stealth() {
        v.push(StatusIcon { label: "隐", color: [180, 180, 200] });
    }
    if p.shield() {
        v.push(StatusIcon { label: "盾", color: [120, 210, 255] });
    }
    if p.has_buff(BuffKind::Reflect) {
        v.push(StatusIcon { label: "反", color: [140, 230, 240] });
    }
    if p.has_buff(BuffKind::LavaShield) {
        v.push(StatusIcon { label: "岩", color: [255, 130, 40] });
    }
    if p.has_buff(BuffKind::Aegis) {
        v.push(StatusIcon { label: "守", color: [255, 210, 90] });
    }
    if p.has_buff(BuffKind::Mirror) {
        v.push(StatusIcon { label: "镜", color: [200, 150, 240] });
    }
    // 减益
    if p.has_buff(BuffKind::Scorched) {
        v.push(StatusIcon { label: "灼", color: [255, 110, 70] });
    }
    if p.tied() {
        v.push(StatusIcon { label: "束", color: [190, 140, 220] });
    }
    if p.silenced() || p.silenced_trees.iter().any(|s| *s > Fix64::ZERO) {
        v.push(StatusIcon { label: "默", color: [200, 110, 255] });
    }
    if p.has_buff(BuffKind::Pancake) {
        v.push(StatusIcon { label: "饼", color: [220, 190, 140] });
    }
    if p.has_buff(BuffKind::Slow(0.5)) {
        v.push(StatusIcon { label: "慢", color: [150, 200, 240] });
    }
    if p.has_buff(BuffKind::Weakened) {
        v.push(StatusIcon { label: "弱", color: [180, 180, 180] });
    }
    v
}

/// 累积伤害飘字：把本帧血量差 `delta`（负=伤害）累加进 `accum`；
/// 累积到阈值 `threshold` 时返回飘字文本（整数）并清零，否则返回 `None`。
///
/// 解决：持续伤害（引力场/力场等）每帧只掉 0.005 血，若按单帧差判断会永远不出字。
fn accumulate_damage_float(accum: &mut f32, delta: f32, threshold: f32) -> Option<String> {
    if delta >= 0.0 {
        return None;
    }
    *accum += delta;
    if *accum <= -threshold {
        let txt = format!("{}", (*accum).round() as i32);
        *accum = 0.0;
        Some(txt)
    } else {
        None
    }
}

/// 把一次血量变化转成飘字文本：负=伤害（`-N`）、正=治疗（`+N`）、微小变化忽略。
/// 纯函数，便于单测（与绘制/世界无关）。
fn health_delta_text(prev: f32, cur: f32) -> Option<String> {
    let d = cur - prev;
    if d <= -PRESENTATION_MIN_DELTA {
        Some(format!("-{}", (-d).round() as i32))
    } else if d >= PRESENTATION_MIN_DELTA {
        Some(format!("+{}", d.round() as i32))
    } else {
        None
    }
}

/// 镜头跟随状态推进（纯函数，便于单测）：
/// - `manual` = 本帧有手动镜头操作（平移/中键拖拽/回中心），**优先**且一定解除；
/// - 否则 `toggle` = 本帧按了跟随键 `2` → 翻转；
/// - 滚轮缩放**不算**手动，不解除。
fn next_cam_follow(cur: bool, toggle: bool, manual: bool) -> bool {
    if manual {
        false
    } else if toggle {
        !cur
    } else {
        cur
    }
}

/// 边缘滚屏边距（设计空间单位）：鼠标进入窗口边缘这么多像素内即持续平移。
const EDGE_SCROLL_MARGIN: f32 = 8.0;

/// 边缘滚屏方向（纯函数，便于单测）：鼠标在设计空间 `(mx,my)`、场地 `w×h`。
/// 返回 `(dx,dy)`，各分量 ∈ `{-1,0,1}`（越出左/上边 → `-1`，越出右/下边 → `+1`）。
fn edge_scroll_dir(mx: f32, my: f32, w: f32, h: f32, margin: f32) -> (f32, f32) {
    let margin = margin.max(0.0);
    let dx = if mx < margin {
        -1.0
    } else if mx > w - margin {
        1.0
    } else {
        0.0
    };
    let dy = if my < margin {
        -1.0
    } else if my > h - margin {
        1.0
    } else {
        0.0
    };
    (dx, dy)
}

/// 按键设置列表里的一行：分组标题或可绑动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeybindRow {
    Header(&'static str),
    Action(local_settings::BindAction),
}

/// 可绑动作所属的**显示分组**（按 `BIND_ACTIONS` 顺序相邻同组则共用标题）。
fn keybind_group_title(a: local_settings::BindAction) -> &'static str {
    use local_settings::BindAction::*;
    match a {
        Skill(_) => "战斗 · 技能",
        Stop | CamCenter | CamSelf | CamFollow | Pause => "战斗 · 镜头与停止",
        Buy | Sell => "学习期 · 通用",
        FormSwitch => "学习期 · 技能详情",
        ShopCat(_) => "学习期 · 商店页",
        Mute => "系统",
    }
}

/// 展开成带分组标题的显示行（纯函数，便于单测）。
fn keybind_rows() -> Vec<KeybindRow> {
    let mut rows = Vec::new();
    let mut cur = "";
    for a in local_settings::BIND_ACTIONS {
        let title = keybind_group_title(a);
        if title != cur {
            rows.push(KeybindRow::Header(title));
            cur = title;
        }
        rows.push(KeybindRow::Action(a));
    }
    rows
}

/// 显示行 → `BIND_ACTIONS` 下标（UI 鼠标判定用；分组标题返回 `None`）。纯函数，便于单测。
fn keybind_row_action(row: KeybindRow) -> Option<usize> {
    match row {
        KeybindRow::Action(a) => local_settings::BIND_ACTIONS.iter().position(|b| *b == a),
        KeybindRow::Header(_) => None,
    }
}

/// 判断空格是否刚按下。
///
/// **坑**：winit 把空格归入 `NamedKey::Space`，不是 `Key::Character(" ")` →
/// `char_just(ctx, " ")` 永远不成立（曾导致“按空格开始训练没反应”）。
fn space_just(ctx: &Context) -> bool {
    ctx.keyboard
        .is_logical_key_just_pressed(&ggez::input::keyboard::Key::Named(
            winit::keyboard::NamedKey::Space,
        ))
}

/// `NamedBind` → winit 命名键（改键捕获与判定共用，避免两处映射分叉）。
fn named_key(n: local_settings::NamedBind) -> winit::keyboard::NamedKey {
    use local_settings::NamedBind::*;
    use winit::keyboard::NamedKey;
    match n {
        Space => NamedKey::Space,
        Enter => NamedKey::Enter,
        Delete => NamedKey::Delete,
        Backspace => NamedKey::Backspace,
        F8 => NamedKey::F8,
        F9 => NamedKey::F9,
        F10 => NamedKey::F10,
        Home => NamedKey::Home,
        End => NamedKey::End,
    }
}

/// P4-1 就绪脉冲边沿：绑定同一技能、由「未就绪」变为「就绪」时才闪。纯函数，便于单测。
fn ready_pulse_edge(prev_bound: Option<u32>, prev_ready: bool, bound: Option<u32>, ready: bool) -> bool {
    bound.is_some() && prev_bound == bound && ready && !prev_ready
}

/// 连杀计数 → 098c 播报音（3..10 与 >10）二。纯函数，便于单测。
/// 完全对齐 098c 的 `mn[3..10]` / `io`（见 `AUDIO_PLAN.md` §1.2）。
fn spree_cue(count: u32) -> Option<audio::AudioCue> {
    use audio::AudioCue::*;
    match count {
        3 => Some(AnnSpree3),
        4 => Some(AnnSpree4),
        5 => Some(AnnSpree5),
        6 => Some(AnnSpree6),
        7 => Some(AnnSpree7),
        8 => Some(AnnSpree8),
        9 => Some(AnnSpree9),
        10 => Some(AnnSpree10),
        c if c > 10 => Some(AnnSpreeHoly),
        _ => None,
    }
}

/// 多重击杀计数 → 098c 音效 + 屏幕文本（1 不算）。纯函数，便于单测。
/// 对齐 098c `dn[VI+$C]`：2=Double,3=Multi,4=Mega,5=Ultra,>=6=Monster（`Qx/tx/sx/Tx/Sx`）。
fn multikill_cue(count: u32) -> Option<(audio::AudioCue, &'static str)> {
    use audio::AudioCue::*;
    Some(match count {
        2 => (AnnDoubleKill, "Double Kill"),
        3 => (AnnMultiKill, "Multi Kill"),
        4 => (AnnMegaKill, "Mega Kill"),
        5 => (AnnUltraKill, "Ultra Kill"),
        c if c >= 6 => (AnnMonsterKill, "Monster Kill"),
        _ => return None,
    })
}

/// 商店页一行（列表 / 键盘选择 / 详情面板共用同一构造）。
///
/// 旧模型把 `[买]`/`[卖]` 前缀塞进行标签、行内同时编码买卖两个动作，既难读也难点。
/// 新模型：行只描述**这个家族/物品**，买卖是详情区里的两个按钮（各带快捷键 + 禁用态）。
#[derive(Clone, Debug, PartialEq)]
struct ShopRow {
    /// 行标签：家族/物品名 + 当前档 → 目标档 + 价格。**不含 [买]/[卖] 前缀**。
    label: String,
    /// 可购买目标（家族下一步 / 未持有的单体）；已满级为 None。
    buy: Option<game_core::item::ItemId>,
    /// 当前持有（家族当前档，可卖）；未持有为 None。
    sell: Option<game_core::item::ItemId>,
    /// 选中时显示的描述。
    desc: &'static str,
}

impl ShopRow {
    /// 用于「选中」判定的代表 id（优先可购买目标，否则已持有物）。
    fn select_id(&self) -> Option<game_core::item::ItemId> {
        self.buy.or(self.sell)
    }

    /// 该 id 是否属于本行（买卖任一动作）。
    fn contains(&self, id: game_core::item::ItemId) -> bool {
        self.buy == Some(id) || self.sell == Some(id)
    }
}

/// 成长页精通信息：名称 / 描述（选中时显示在详情区）。索引与 `Mastery::COSTS/CAPS` 对应。
const MASTERY_INFO: [(&str, &str); 4] = [
    ("生命精通", "造成伤害时回复生命（吸血 +8%/级）。"),
    ("范围精通", "火球爆炸范围与击退力度 +12%/级（需有落点爆炸）。"),
    ("射程精通", "法术射程与持续 +10%/级（火球系 +15%/级）。"),
    ("背包研究", "物品栏容量提升（3 → 6 → 10 格）。"),
];

/// HUD 技能槽的显示状态：文字 + 形态角标 + 图标键**同源**（避免图标与名字/角标漂移）。
struct SlotDisplay {
    /// 中部主文字（中性技能名 / 锁链附加·释放/诱导 / 占位 `—`）。
    label: &'static str,
    /// 右下角形态角标（空串 = 不显示；链激活时为“”）。
    form_suffix: &'static str,
    /// 图标键（未选包或空槽为 `None`）。
    icon: Option<icon_pack::IconKey>,
}

/// 技能槽显示状态解析（与 [`icon_pack::slot_state`] 同源）。
fn slot_display(skill: Option<SkillId>, form_on: bool, chain_here: Option<bool>) -> SlotDisplay {
    use game_core::skill::DefTable;
    let icon = icon_pack::slot_state(skill, form_on, chain_here);
    match (skill, chain_here) {
        // 链激活：Y 槽实为 S031「锁链附加」——外圈名已标明形态，不再叠角标。
        (_, Some(true)) => SlotDisplay { label: "锁链附加·诱导", form_suffix: "", icon },
        (_, Some(false)) => SlotDisplay { label: "锁链附加·释放", form_suffix: "", icon },
        (Some(s), None) => {
            let form_suffix =
                if DefTable::has_alt(s) { DefTable::form_suffix(s, form_on) } else { "" };
            SlotDisplay { label: DefTable::neutral_name(s), form_suffix, icon }
        }
        (None, _) => SlotDisplay { label: "—", form_suffix: "", icon },
    }
}

/// 当前设置选中的图标包根（`none` / 找不到 → `None`）。
fn icon_pack_root(
    settings: &local_settings::LocalSettings,
    packs: &[icon_pack::IconPack],
) -> Option<std::path::PathBuf> {
    if settings.icon_pack == icon_pack::PACK_NONE {
        return None;
    }
    icon_pack::find(packs, &settings.icon_pack).map(|p| p.root.clone())
}

/// 在屏幕上居中绘制文本（用 ggez 内置默认字体）。
/// **居中**绘制文本（`center` 是**中心点**）。
///
/// ⚠️ 末位 `_centered` 参数**被忽略**（历史遗留）：本函数**始终居中**。
/// 需要左对齐请用 [`ui::text_left`]，右对齐用 [`ui::text_right`]，
/// 否则把 `x` 当中心会让文字左半边出屏（HUD 左上角曾因此被截断）。
fn draw_text(
    canvas: &mut Canvas,
    ctx: &Context,
    text: &str,
    size: f32,
    color: Color,
    center: Point2<f32>,
    _centered: bool,
) -> GameResult {
    use ggez::graphics::{Text, TextFragment};
    use ggez::mint::Vector2;
    // i18n：与 `ui::draw_text_at` 同策略 —— 绘制前统一过一层 `t`（未登记原样返回，幂等）。
    let text = i18n::t(text);
    let fragment = TextFragment::new(text).color(color).scale(size).font("cjk".to_string());
    let mut t = Text::new(fragment);
    t.set_bounds(Vector2 { x: 2000.0, y: 200.0 });
    // 手动粗略居中：先量尺寸
    let sz = t.measure(&ctx.gfx)?;
    let dest = Point2 {
        x: center.x - sz.x / 2.0,
        y: center.y,
    };
    canvas.draw(&t, graphics::DrawParam::new().dest(dest));
    Ok(())
}

/// 本局运行模式已并入 `AppState`（主菜单 / Solo / 局域网主机 / 局域网加入）。
/// 解析命令行（可选直通入口）：`--join <host:port>` / `--host <port>` [--players N] / `--solo`；
/// 无匹配选项 → 返回主菜单。抽成纯函数便于回归测试（曾因 `--solo` 分支漏 `i += 1` 导致死循环）。
fn parse_app_from_args(args: &[String]) -> AppState {
    let mut app = AppState::MainMenu;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--solo" => {
                app = AppState::Solo;
                i += 1;
            }
            "--join" if i + 1 < args.len() => {
                if let Ok(a) = args[i + 1].parse() {
                    app = AppState::LanJoin { addr: a };
                }
                i += 2;
            }
            "--host" if i + 1 < args.len() => {
                let port: u16 = args[i + 1].parse().unwrap_or(0);
                app = AppState::LanHost { port, total: 4 };
                i += 2;
            }
            #[cfg(feature = "steam")]
            "--steam-host" => {
                app = AppState::SteamHost { players: 4 };
                i += 1;
            }
            #[cfg(feature = "steam")]
            "--steam-join" => {
                app = AppState::SteamJoin { lobby_id: None };
                i += 1;
                // 可选：后面跟一个 LobbyId（fallback 手动加入）。
                #[cfg(feature = "steam")]
                if i < args.len() && args[i].parse::<u64>().is_ok() {
                    if let AppState::SteamJoin { lobby_id } = &mut app {
                        *lobby_id = args[i].parse::<u64>().ok();
                    }
                    i += 1;
                }
            }
            // Steam 冷启动加入：好友接受邀请时，若本游戏未在运行，Steam 会用我们自己定义的
            // connect 串启动它（`+connect_lobby <id>`）——这里解析出来直接进那个大厅。
            #[cfg(feature = "steam")]
            "+connect_lobby" if i + 1 < args.len() => {
                if let Some(id) = net_steam::lobby::parse_connect_lobby_id(&args[i + 1]) {
                    app = AppState::SteamJoin { lobby_id: Some(id) };
                }
                i += 2;
            }
            "--players" if i + 1 < args.len() => {
                #[cfg(feature = "steam")]
                if let AppState::SteamHost { players } = &mut app {
                    *players = args[i + 1].parse().unwrap_or(4);
                }
                if let AppState::LanHost { total, .. } = &mut app {
                    *total = args[i + 1].parse().unwrap_or(4);
                }
                i += 2;
            }
            _ => i += 1,
        }
    }
    app
}

/// 解析命令行语言覆盖：`--lang <auto|zh|en>`（也接受 `chinese`/`english` 等码，大小写不敏感）。
///
/// 用途：不开 Steam 也能直接进英文界面（验证/截图/CI），或临时固定语言。
/// 显式覆盖优先于 Steam 与本地设置；`auto` = 仍跟随 Steam。
fn parse_lang_arg(args: &[String]) -> Option<i18n::LangPref> {
    let pos = args.iter().position(|a| a == "--lang")?;
    let v = args.get(pos + 1)?.trim().to_ascii_lowercase();
    if v == "auto" {
        return Some(i18n::LangPref::Auto);
    }
    i18n::Lang::from_code(&v).map(i18n::LangPref::Fixed)
}

/// 自定义 winit 事件循环：在 ggez 官方 `event::run` 基础上，额外接入 winit 的
/// `Ime::Commit` 事件（winit 0.30 已移除 `ReceivedCharacter`），使中文输入法（IME）能输入到房间名/备注等文本字段。
/// 其余事件（键盘/鼠标/触摸/绘制/退出）完全照搬 ggez `GgezApplicationHandler` 的分发逻辑，行为不变。
struct GameApp {
    ctx: Context,
    game: Game,
    ime_allowed: bool,
}

impl GameApp {
    fn sync_ime_allowed(&mut self) {
        let window = self.ctx.gfx.window();
        let allowed = window.has_focus() && self.game.editing_text();
        if allowed != self.ime_allowed {
            self.ime_allowed = allowed;
            if !allowed {
                self.game.ime_composing = false;
                // Keys held during composition must be pressed again to control the game.
                self.ctx.keyboard.pressed_logical_keys.clear();
                self.ctx.keyboard.pressed_physical_keys.clear();
                self.ctx.keyboard.save_keyboard_state();
                self.game.ime_shortcuts = ImeShortcutInput::default();
                self.game.match_menu_keys = MatchMenuKeys::default();
            }
            // This controls the window's text input context, leaving the player's input mode alone.
            window.set_ime_allowed(allowed);
        }
    }
}

impl winit::application::ApplicationHandler for GameApp {
    fn resumed(&mut self, _event_loop: &winit::event_loop::ActiveEventLoop) {
        self.sync_ime_allowed();
    }

    fn new_events(
        &mut self,
        event_loop: &winit::event_loop::ActiveEventLoop,
        _cause: winit::event::StartCause,
    ) {
        use winit::event_loop::ControlFlow;
        if self.ctx.fields.quit_requested {
            let res = self.game.quit_event(&mut self.ctx);
            self.ctx.fields.quit_requested = false;
            match res {
                Ok(false) => {
                    self.game.broadcast_steam_leave();
                    #[cfg(feature = "steam")]
                    self.game.steam_handoff_before_leaving_match();
                    #[cfg(feature = "unified-ffa")]
                    if let Some(run) = &mut self.game.unified {
                        run.end_segment(steam::timeline::gui::recording::SegmentEnd::Quit, &self.game.world, &self.game.meta);
                    }
                    self.ctx.fields.continuing = false;
                }
                Ok(true) => {}
                Err(e) => {
                    eprintln!("Error on quit_event: {e:?}");
                    event_loop.exit();
                    return;
                }
            }
        }
        if !self.ctx.fields.continuing {
            event_loop.exit();
            return;
        }
        event_loop.set_control_flow(ControlFlow::Poll);
    }

    fn window_event(
        &mut self,
        _event_loop: &winit::event_loop::ActiveEventLoop,
        mut window_id: winit::window::WindowId,
        mut event: winit::event::WindowEvent,
    ) {
        use winit::event::{ElementState, Ime, MouseScrollDelta, WindowEvent};
        if let WindowEvent::KeyboardInput { event, is_synthetic, .. } = &event {
            let repeats_cleared_key = event.repeat
                && !self.game.editing_text()
                && !self.ctx.keyboard.is_physical_key_pressed(&event.physical_key);
            if event.state == ElementState::Pressed && (*is_synthetic || repeats_cleared_key) {
                return;
            }
        }
        ggez::event::process_window_event(&mut self.ctx, &mut window_id, &mut event);
        match event {
            WindowEvent::Ime(Ime::Commit(text)) if self.ime_allowed && self.game.editing_text() => {
                self.game.ime_composing = false;
                self.game.on_text_input(&text);
            }
            WindowEvent::Ime(Ime::Preedit(text, _)) if self.ime_allowed && self.game.editing_text() => {
                // 拼音组合中：非空 = 正在预编辑。期间屏蔽手工 ASCII 插入（见 `ime_composing`）。
                #[cfg(feature = "steam")]
                if self.game.text_focus() == Some(TextField::Chat)
                    && (self.game.ime_composing || !text.is_empty())
                {
                    self.game.lobby_chat.ime_activity = true;
                    if self.game.net_diag && !self.game.ime_composing && !text.is_empty() {
                        eprintln!("[room-chat] ime_preedit_started");
                    }
                }
                self.game.ime_composing = !text.is_empty();
            }
            WindowEvent::Ime(Ime::Enabled) | WindowEvent::Ime(Ime::Disabled) => {
                self.game.ime_composing = false;
            }

            WindowEvent::Resized(size) => {
                // 逻辑分辨率 + letterbox 后已能自适应缩放；仅保留一个极小下限防呆（避免窗口被拖到 0 大小）。
                const MIN_W: u32 = 640;
                const MIN_H: u32 = 360;
                if size.width < MIN_W || size.height < MIN_H {
                    let target = winit::dpi::LogicalSize::new(
                        size.width.max(MIN_W) as f64,
                        size.height.max(MIN_H) as f64,
                    );
                    let _ = self.ctx.gfx.window().request_inner_size(target);
                    return; // 等待下一次 Resized（已是合法尺寸）再接常规处理
                }
                let _ = self
                    .game
                    .resize_event(&mut self.ctx, size.width as f32, size.height as f32);
            }
            WindowEvent::CloseRequested => {
                self.ctx.request_quit();
            }
            WindowEvent::Focused(gained) => {
                let _ = self.game.focus_event(&mut self.ctx, gained);
                self.sync_ime_allowed();
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state == ElementState::Pressed && !event.repeat
                    && is_in_match(self.game.app) && !self.game.editing_text()
                {
                    self.game.match_menu_keys.press(&event.logical_key);
                }
                let input = ggez::input::keyboard::KeyInput {
                    event,
                    mods: self.ctx.keyboard.active_modifiers,
                };
                let repeat = input.event.repeat;
                match input.event.state {
                    ElementState::Pressed => {
                        let _ = self.game.key_down_event(&mut self.ctx, input, repeat);
                    }
                    ElementState::Released => {
                        let _ = self.game.key_up_event(&mut self.ctx, input);
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (x, y) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (x, y),
                    MouseScrollDelta::PixelDelta(pos) => {
                        let scale = self.ctx.gfx.window().scale_factor();
                        let logical = pos.to_logical::<f32>(scale);
                        (logical.x, logical.y)
                    }
                };
                let _ = self.game.mouse_wheel_event(&mut self.ctx, x, y);
            }
            WindowEvent::MouseInput {
                state, button, ..
            } => {
                let p = ui::mouse_design(&self.ctx);
                match state {
                    ElementState::Pressed => {
                        let _ =
                            self.game
                                .mouse_button_down_event(&mut self.ctx, button, p.x, p.y);
                    }
                    ElementState::Released => {
                        let _ =
                            self.game
                                .mouse_button_up_event(&mut self.ctx, button, p.x, p.y);
                    }
                }
            }
            WindowEvent::CursorMoved { .. } => {
                let p = ui::mouse_design(&self.ctx);
                let d = self.ctx.mouse.last_delta();
                let _ = self
                    .game
                    .mouse_motion_event(&mut self.ctx, p.x, p.y, d.x, d.y);
            }
            WindowEvent::Touch(touch) => {
                let _ = self.game.touch_event(
                    &mut self.ctx,
                    touch.phase,
                    touch.location.x,
                    touch.location.y,
                );
            }
            WindowEvent::CursorEntered { .. } => {
                let _ = self.game.mouse_enter_or_leave(&mut self.ctx, true);
            }
            WindowEvent::CursorLeft { .. } => {
                let _ = self.game.mouse_enter_or_leave(&mut self.ctx, false);
            }
            _ => {}
        }
    }

    fn device_event(
        &mut self,
        _event_loop: &winit::event_loop::ActiveEventLoop,
        mut device_id: winit::event::DeviceId,
        mut event: winit::event::DeviceEvent,
    ) {
        use winit::event::DeviceEvent;
        ggez::event::process_device_event(&mut self.ctx, &mut device_id, &mut event);
        if let DeviceEvent::MouseMotion { delta } = event {
            let _ = self.game.raw_mouse_motion_event(&mut self.ctx, delta.0, delta.1);
        }
    }

    fn about_to_wait(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        if self.ctx.fields.quit_requested || !self.ctx.fields.continuing {
            return;
        }
        self.ctx.time.tick();
        if let Err(e) = self.game.update(&mut self.ctx) {
            eprintln!("Error on update: {e:?}");
            event_loop.exit();
            return;
        }
        self.sync_ime_allowed();
        if let Err(e) = self.ctx.gfx.begin_frame() {
            eprintln!("Error on begin_frame: {e:?}");
            event_loop.exit();
            return;
        }
        if let Err(e) = self.game.draw(&mut self.ctx) {
            eprintln!("Error on draw: {e:?}");
            event_loop.exit();
            return;
        }
        if let Err(e) = self.ctx.gfx.end_frame() {
            eprintln!("Error on end_frame: {e:?}");
            event_loop.exit();
            return;
        }
        self.game.ime_shortcuts.presses.clear();
        self.ctx.mouse.reset_delta();
        self.ctx.keyboard.save_keyboard_state();
        self.ctx.mouse.save_mouse_state();
    }
}

fn main() -> GameResult {
    // 解析命令行（可选直通入口）：--join <host:port> / --host <port> [--players N] / --solo。
    // 若无任一参数 → 进主菜单选择。
    let args: Vec<String> = std::env::args().collect();
    // The packaging script queries the staged binary before any window,
    // settings, Steam initialization or connection to a lobby.
    if args.get(1).is_some_and(|arg| arg == "--steam-build-info") {
        println!(
            "app_id={} protocol={} unified_ffa={} demo={} steam={} gui={}",
            appid::APP_ID, game_core::PROTOCOL_VERSION, cfg!(feature = "unified-ffa"),
            appid::IS_DEMO, cfg!(feature = "steam"), cfg!(feature = "gui"),
        );
        return Ok(());
    }
    #[cfg(feature = "bot-lab")]
    if args.get(1).is_some_and(|arg| arg == "--bot-duel") {
        return bot_lab::run(&args[2..]).map_err(ggez::GameError::CustomError);
    }
    #[cfg(feature = "bot-lab")]
    if args.get(1).is_some_and(|arg| arg == "--analyze-bot-replay") {
        return bot_lab::analyze(&args[2..]).map_err(|e| ggez::GameError::CustomError(e.to_string()));
    }
    #[cfg(feature = "steam")]
    {
        if args.get(1).is_some_and(|arg| arg == "--verify-replay-chat") {
            let path = args.get(2).ok_or_else(|| {
                ggez::GameError::CustomError("--verify-replay-chat requires a .cbr file path".into())
            })?;
            let summary = replay::verify_chat_file(std::path::Path::new(path))
                .map_err(|error| ggez::GameError::CustomError(error.to_string()))?;
            println!("{summary}");
            return Ok(());
        }
        if let Some(index) = args.iter().position(|arg| arg == "--verify-replay" || arg == "--verify-replay-segment") {
            let flag = &args[index];
            let result = args.get(index + 1)
                .ok_or_else(|| format!("{flag} requires a file path"))
                .and_then(|path| {
                    let path = std::path::Path::new(path);
                    if flag == "--verify-replay-segment" {
                        replay::verify_segment_file(path)
                    } else {
                        replay::verify_file(path)
                    }.map_err(|e| e.to_string())
                });
            match result {
                Ok(summary) => println!("{summary}"),
                Err(error) => {
                    eprintln!("FAIL {error}");
                    return Err(ggez::GameError::CustomError(error));
                }
            }
            return Ok(());
        }
        let record_chat = args.iter().any(|arg| arg == "--record-replay-chat");
        replay::set_chat_capture_enabled(record_chat);
        replay::set_capture_enabled(record_chat || args.iter().any(|arg| arg == "--record-replay"));
    }
    // 无窗口 CLI：导出图标键→名对照表（供 tools/gen_demo_icon_pack.py 使用），打印后退出。
    if args.iter().any(|a| a == "--dump-icon-keys") {
        for (stem, name) in icon_pack::key_entries() {
            println!("{stem}\t{name}");
        }
        return Ok(());
    }
    // 无窗口 CLI：诊断图标包发现/键解析（排查“选了包却无图标”）。
    if args.iter().any(|a| a == "--dump-icon-packs") {
        println!("APPDATA={:?}", std::env::var("APPDATA"));
        let roots = icon_pack::default_roots();
        println!("roots={roots:?}");
        for p in icon_pack::discover(&roots) {
            println!("pack id={:?} name={:?} root={}", p.id, p.name, p.root.display());
            for (label, key) in [
                ("skill/36", icon_pack::IconKey::skill(36, icon_pack::SkillVariant::Base)),
                ("skill/55", icon_pack::IconKey::skill(55, icon_pack::SkillVariant::Base)),
                ("item/0", icon_pack::IconKey::item(0)),
            ] {
                println!("  {label} -> {:?}", icon_pack::icon_path(&p.root, key));
            }
        }
        return Ok(());
    }
    let app = parse_app_from_args(&args);
    // 诊断日志落盘（带 ms 时间戳）：按启动参数区分 host/client，便于两端时序对齐。
    let role = if args.iter().any(|a| a == "--steam-host" || a == "--host") {
        "host"
    } else if args
        .iter()
        .any(|a| a == "--steam-join" || a == "+connect_lobby" || a == "--join")
    {
        "client"
    } else {
        "app"
    };
    logging::init(role);
    logging::log(&format!("[main] app = {:?} args = {:?}", app, args[1..].to_vec()));
    logging::log("[main] building ggez context (window)...");

    // 显示设置：窗口化尺寸在建窗时即生效（自适应需 ctx 知道显示器，建窗后另算）。
    let pre_settings = local_settings::load(&local_settings::default_path());
    let (win_w, win_h) = pre_settings
        .window_resolution
        .fixed_dimensions()
        .unwrap_or((1280.0, 720.0));
    let (mut ctx, event_loop) = ggez::ContextBuilder::new("frame-sync-arena", "remake")
        .window_setup(ggez::conf::WindowSetup::default().title("圆圈之战 Circle Brawl"))
        .window_mode(
            ggez::conf::WindowMode::default()
                .dimensions(win_w, win_h)
                .resizable(true),
        )
        .build()?;

    let mut game = Game::new(&mut ctx, app, !args.iter().any(|arg| arg == "--no-audio"))?;
    // 自适应分辨率 / 全屏：建窗后按当前显示器算一次（固定窗口档已在建窗时生效）。
    if game.local_settings.window_resolution == local_settings::ResolutionPref::Adaptive
        || game.local_settings.fullscreen.is_fullscreen()
    {
        game.apply_display_settings(&mut ctx);
    }
    // `--lang` 命令行覆盖（不开 Steam 也能测英文）：优先于 Steam 与本地设置，不写回磁盘。
    if let Some(pref) = parse_lang_arg(&args) {
        game.lang_override = Some(pref);
        i18n::set_lang(pref.resolve(None));
        eprintln!("[i18n] language override via --lang: {pref:?}");
    }
    // 窗口标题按已解析的语言设置（中文：圆圈之战 Circle Brawl；英文：Circle Brawl）。
    ctx.gfx.set_window_title(i18n::t("圆圈之战 Circle Brawl"));
    // 用自定义事件循环替代 `event::run`，以接入中文 IME 输入。
    let mut app = GameApp {
        ctx,
        game,
        ime_allowed: false,
    };
    logging::log("[main] entering event loop");
    event_loop.run_app(&mut app).map_err(ggez::GameError::EventLoopError)
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "steam")]
    #[test]
    fn host_silence_timeout_is_wall_clock_not_high_refresh_ticks() {
        use super::{host_silence_timed_out, CLIENT_STALE_TICKS, STEAM_HOST_SILENT_SECS};
        // 180 updates at 120/144 Hz is far below the 3s wall-clock budget.
        assert!(!host_silence_timed_out(CLIENT_STALE_TICKS as f64 / 120.0));
        assert!(!host_silence_timed_out(CLIENT_STALE_TICKS as f64 / 144.0));
        assert!(host_silence_timed_out(STEAM_HOST_SILENT_SECS));
    }

    #[cfg(feature = "steam")]
    #[test]
    fn delayed_authority_cast_keeps_newer_intent_through_input_coalescing() {
        use super::{authority_inputs, sample_pending_cast, settle_pending_cast, Fix64, PlayerInput, SkillId, Vec2, World};
        use game_core::netcode::encode_player_input;
        use net::{ClientLockstep, HostLockstep, Peer, StdUdpTransport};

        let (host_transport, address) = StdUdpTransport::bind_loopback().unwrap();
        let (client_transport, _) = StdUdpTransport::bind_loopback().unwrap();
        let mut host = HostLockstep::new(host_transport, 2, true);
        let mut client = ClientLockstep::new(client_transport, 1, Peer::Udp(address));
        let mut world = World::new(2, 160);
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut rx = [0; 4096];
        let first = PlayerInput { cast: Some((SkillId::S001, None)), ..Default::default() };
        client.send_room_state(true, false, &encode_player_input(&first)).unwrap();
        host.poll(&mut rx);
        let (_, first_frame) = host.try_emit().unwrap();

        let replacement = Some((SkillId::S000, Some(Vec2::ZERO)));
        let mut pending = replacement;
        let newer = PlayerInput { cast: sample_pending_cast(&mut pending), ..Default::default() };
        client.send_room_state(true, false, &encode_player_input(&newer)).unwrap();
        world.step(authority_inputs(2, first_frame), dt);
        assert!(!settle_pending_cast(&mut pending, &world.players[1], None));
        assert_eq!(pending, replacement);
        let resend = PlayerInput { cast: sample_pending_cast(&mut pending), ..Default::default() };
        client.send_room_state(true, false, &encode_player_input(&resend)).unwrap();
        host.poll(&mut rx);
        let (_, next_frame) = host.try_emit().unwrap();
        world.step(authority_inputs(2, next_frame), dt);
        assert!(settle_pending_cast(&mut pending, &world.players[1], None));
        assert_eq!(pending, None);
        assert_eq!(world.players[1].caster.cooldown_remaining(SkillId::S001), Fix64::ZERO);
    }

    #[test]
    fn twin_projectile_silence_rejects_replacement_but_keeps_queued_move() {
        use super::{sample_pending_cast, settle_pending_cast, Fix64, PlayerInput, SkillId, Vec2, World};
        use game_core::{player::Cmd, skill::CastPhase};

        let mut world = World::new(2, 1005);
        world.obstacles.clear();
        world.sandbox = true;
        let dt = Fix64::from_num(1.0 / 60.0);
        let victim = Vec2::new(Fix64::from_num(180), Fix64::ZERO);
        let destination = Vec2::new(victim.x, Fix64::from_num(200));
        world.players[0].pos = victim;
        world.players[0].team = 1;
        world.players[1].pos = Vec2::ZERO;
        world.players[1].team = 0;
        world.players[1].forms[SkillId::S017.as_u32() as usize] = true;
        world.step(vec![
            PlayerInput { cast: Some((SkillId::S001, None)), queued: vec![Cmd::Move(destination)], ..Default::default() },
            PlayerInput { cast: Some((SkillId::S017, Some(victim))), ..Default::default() },
        ], dt);

        let skill = SkillId::S000;
        for _ in 0..35 {
            if world.players[0].tree_silenced(skill.tree()) {
                break;
            }
            world.step(vec![PlayerInput::default(); 2], dt);
        }
        assert!(world.players[0].tree_silenced(skill.tree()));
        assert!(matches!(world.players[0].caster.phase(), CastPhase::Windup { id: SkillId::S001, .. }));

        // The client may already have sent the click before observing the hit.
        let mut pending = Some((skill, Some(Vec2::ZERO)));
        world.step(vec![
            PlayerInput { cast: sample_pending_cast(&mut pending), ..Default::default() },
            PlayerInput::default(),
        ], dt);
        assert_eq!(world.players[0].cmd_peek(), Some(Cmd::Move(destination)));
        assert!(matches!(world.players[0].caster.phase(), CastPhase::Windup { id: SkillId::S001, .. }));
        assert!(!settle_pending_cast(&mut pending, &world.players[0], None));
        assert_eq!(pending, None);

        let mut started_moving = false;
        let mut smiting_released = false;
        for _ in 0..400 {
            world.step(vec![
                PlayerInput { cast: sample_pending_cast(&mut pending), ..Default::default() },
                PlayerInput::default(),
            ], dt);
            let player = &world.players[0];
            started_moving |= player.move_target == Some(destination);
            smiting_released |= player.caster.cooldown_remaining(SkillId::S001) > Fix64::ZERO;
            assert_eq!(player.caster.cooldown_remaining(skill), Fix64::ZERO);
        }
        assert!(started_moving && smiting_released);
        assert!(!world.players[0].tree_silenced(skill.tree()));
    }

    #[test]
    fn short_cooldown_preinput_waits_and_is_cleared_on_acceptance() {
        use super::{sample_pending_cast, settle_pending_cast, Fix64, PlayerInput, SkillId, Vec2, World};

        let mut world = World::new(1, 161);
        let skill = SkillId::S000;
        let mut pending = Some((skill, Some(Vec2::ZERO)));
        world.players[0].caster.begin_cooldown(skill, 1, false);
        world.players[0].caster.advance(Fix64::from_num(4.7));
        let dt = Fix64::from_num(1.0 / 60.0);
        let mut accepted = None;
        for tick in 1..=12 {
            world.step(vec![PlayerInput { cast: sample_pending_cast(&mut pending), ..Default::default() }], dt);
            if settle_pending_cast(&mut pending, &world.players[0], None) {
                accepted = Some(tick);
                break;
            }
            assert!(pending.is_some());
        }
        assert!(matches!(accepted, Some(6..=8)));
        assert!(pending.is_none());
        assert!(world.players[0].caster.cooldown_remaining(skill) > Fix64::ONE);
    }

    #[test]
    fn red_chain_one_press_only_induces_once() {
        use super::{sample_pending_cast, Fix64, PlayerInput, SkillId, Vec2, World};
        let mut world = World::new(2, 7202);
        world.obstacles.clear();
        world.sandbox = true;
        world.configure_regen(0.0);
        world.players[0].pos = Vec2::ZERO;
        world.players[0].forms[SkillId::S019.as_u32() as usize] = true;
        let ally = Vec2::new(Fix64::from_num(360), Fix64::ZERO);
        world.players[1].pos = ally;
        world.players[1].team = world.players[0].team;
        let dt = Fix64::from_num(1.0 / 60.0);
        world.step(vec![PlayerInput {
            cast: Some((SkillId::S019, Some(ally))), ..Default::default()
        }, PlayerInput::default()], dt);
        for _ in 0..60 { world.step(vec![PlayerInput::default(); 2], dt); }
        assert!(world.projectiles.iter().any(|p| matches!(p.kind, game_core::world::ProjectileKind::Tether { beam: true, .. })));
        assert!(!world.players[0].caster.is_busy());

        let hp = world.players[0].hp;
        let mut pending = Some((SkillId::S031, None));
        for _ in 0..90 {
            world.step(vec![PlayerInput {
                cast: sample_pending_cast(&mut pending), ..Default::default()
            }, PlayerInput::default()], dt);
        }
        assert_eq!(world.players[0].hp, hp - Fix64::from_num(4));

        pending = Some((SkillId::S031, None));
        world.step(vec![PlayerInput {
            cast: sample_pending_cast(&mut pending), ..Default::default()
        }, PlayerInput::default()], dt);
        assert_eq!(world.players[0].hp, hp - Fix64::from_num(8));
    }

    #[cfg(feature = "steam")]
    #[test]
    fn an_evicted_learning_config_is_resent_until_the_transport_accepts_it() {
        use super::send_learning_cfg_if_needed;
        let cfg = vec![1, 2, 3];
        let mut last_sent = cfg.clone();
        send_learning_cfg_if_needed(cfg.clone(), &mut last_sent, false, |_| {
            panic!("unchanged configuration with no eviction should stay quiet")
        });
        send_learning_cfg_if_needed(cfg.clone(), &mut last_sent, true, |bytes| {
            assert_eq!(bytes, cfg);
            Err(std::io::Error::from(std::io::ErrorKind::WouldBlock))
        });
        assert!(last_sent.is_empty());
        send_learning_cfg_if_needed(cfg.clone(), &mut last_sent, false, |bytes| {
            assert_eq!(bytes, cfg);
            Ok(())
        });
        assert_eq!(last_sent, cfg);
    }

    #[cfg(feature = "steam")]
    #[test]
    fn room_text_accepts_each_letter_once_with_its_original_case() {
        use ggez::input::keyboard::{Key, KeyboardContext};
        use winit::keyboard::NamedKey;
        for letter in ["y", "Y", "Q", "T"] {
            let mut keys = KeyboardContext::new();
            keys.pressed_logical_keys.insert(Key::Character(letter.into()));
            let mut note = String::from("房间");
            super::append_room_keys(&mut note, &keys, true);
            assert_eq!(note, format!("房间{letter}"));
            let mut number = String::from("12");
            super::append_room_keys(&mut number, &keys, false);
            assert_eq!(number, "12");
        }
        let mut keys = KeyboardContext::new();
        keys.pressed_logical_keys.insert(Key::Named(NamedKey::Space));
        let mut text = String::new();
        super::append_room_keys(&mut text, &keys, true);
        assert_eq!(text, " ");
        keys.pressed_logical_keys.insert(Key::Character(" ".into()));
        super::append_room_keys(&mut text, &keys, true);
        assert_eq!(text, "  ");
    }

    #[test]
    fn match_menu_keeps_a_press_released_before_update() {
        use super::MatchMenuKeys;
        use ggez::input::keyboard::KeyboardContext;
        use winit::keyboard::{Key, NamedKey};
        let mut keyboard = KeyboardContext::new();
        let mut menu = MatchMenuKeys::default();
        let enter = Key::Named(NamedKey::Enter);

        keyboard.pressed_logical_keys.insert(enter.clone());
        menu.press(&enter);
        keyboard.pressed_logical_keys.remove(&enter);
        assert!(!keyboard.is_logical_key_just_pressed(&enter));
        assert!(std::mem::take(&mut menu).enter);
        assert!(!std::mem::take(&mut menu).enter);

        menu.press(&Key::Named(NamedKey::ArrowDown));
        menu.press(&Key::Character("\r".into()));
        assert!(menu.down && menu.enter && !menu.up && !menu.escape);
    }

    #[cfg(feature = "steam")]
    #[test]
    fn shop_wait_budget_excludes_multiple_pauses() {
        use super::{ShopPauseTime, STEAM_SHOP_CLIENT_WAIT_SECS};
        let mut clock = ShopPauseTime::default();
        assert_eq!(clock.active_wait(12.0, 10.0, true), 2.0);
        assert_eq!(clock.active_wait(52.0, 10.0, true), 2.0);
        assert_eq!(clock.active_wait(53.0, 10.0, false), 2.0);
        assert_eq!(clock.active_wait(55.0, 10.0, true), 4.0);
        assert_eq!(clock.active_wait(71.0, 10.0, false), 4.0);
        assert_eq!(clock.active_wait(100.0, 10.0, false), STEAM_SHOP_CLIENT_WAIT_SECS);
    }

    #[test]
    fn ime_stop_survives_frame_boundary_but_releases_by_physical_key() {
        use super::{local_settings::BindKey, ImeShortcutInput};
        use winit::keyboard::{KeyCode, PhysicalKey};
        let stop = BindKey::Char('s');
        let physical = PhysicalKey::Code(KeyCode::KeyS);
        let mut input = ImeShortcutInput::default();
        input.press('s', physical, stop);
        input.presses.clear();
        input.release(PhysicalKey::Code(KeyCode::KeyG));
        assert!(input.stop_pressed(stop));
        assert!(!input.stop_pressed(BindKey::Unbound));
        input.release(physical);
        assert!(!input.stop_pressed(stop));
    }

    #[test]
    fn ime_stop_tap_between_updates_still_cancels_once() {
        use super::{local_settings::BindKey, ImeShortcutInput};
        use winit::keyboard::{KeyCode, PhysicalKey};
        let stop = BindKey::Char('s');
        let physical = PhysicalKey::Code(KeyCode::KeyS);
        let mut input = ImeShortcutInput::default();
        input.press('s', physical, stop);
        input.release(physical);
        assert!(input.stop_pressed(stop));
        input.presses.clear();
        assert!(!input.stop_pressed(stop));
    }

    #[test]
    fn ime_shortcuts_fallback_only_accepts_process_with_a_known_scan_code() {
        use super::ime_shortcut_binding;
        use winit::keyboard::{Key, KeyCode, NamedKey, NativeKeyCode, PhysicalKey};
        let process = Key::Named(NamedKey::Process);
        let g = PhysicalKey::Code(KeyCode::KeyG);
        assert_eq!(ime_shortcut_binding(&process, g), Some('g'));
        assert_eq!(ime_shortcut_binding(&process, PhysicalKey::Code(KeyCode::BracketLeft)), Some('['));
        assert_eq!(ime_shortcut_binding(&Key::Character("x".into()), g), None);
        assert_eq!(ime_shortcut_binding(&process, PhysicalKey::Unidentified(NativeKeyCode::Unidentified)), None);
    }

    #[test]
    fn switching_point_aim_replaces_the_unconfirmed_skill_in_both_directions() {
        use super::{AimMode, SkillAim, SkillId};
        for (shift, expected) in [(true, AimMode::Queued), (false, AimMode::Immediate)] {
            let mut aim = SkillAim::default();
            aim.select(SkillId::S000, !shift);
            aim.select(SkillId::S002, shift);
            assert_eq!(aim.take(), Some((SkillId::S002, expected)));
            assert_eq!(aim.take(), None);
        }
    }


    #[test]
    fn cancelling_point_aim_leaves_no_skill_for_the_next_click() {
        use super::{SkillAim, SkillId};
        for shift in [false, true] {
            let mut aim = SkillAim::default();
            aim.select(SkillId::S000, shift);
            aim.cancel();
            assert_eq!(aim.take(), None);
        }
    }

    #[test]
    fn shop_verification_checks_every_applied_profile() {
        use game_core::progress::PlayerConfig;
        use super::{shop_configs_match, MatchConfig, MatchState};

        let mut meta = MatchState::new(MatchConfig::default(), &[0, 1, 2], 8);
        let entries: Vec<_> = meta.profiles.iter().map(|p| (p.player_id as u8, PlayerConfig::from_profile(p).encode())).collect();
        assert!(shop_configs_match(&meta, &entries));
        meta.profiles[2].gold += 1;
        assert!(!shop_configs_match(&meta, &entries));
        PlayerConfig::decode(&entries[2].1).unwrap().apply_to(&mut meta.profiles[2]);
        assert!(shop_configs_match(&meta, &entries));
        assert!(!shop_configs_match(&meta, &[entries[0].clone(), entries[1].clone(), entries[1].clone()]));
    }

    #[test]
    fn ffa_posthumous_kill_earns_points_without_restarting_streak() {
        use super::{settle_round, Fix64, MatchConfig, MatchState, PlayerInput, Vec2, World};

        let mut world = World::new(3, 21);
        let mut meta = MatchState::new(MatchConfig::default(), &[0, 1, 2], game_core::MAX_SKILL_SLOTS);
        meta.enter_first_round();
        // C previously hit B. A eliminates C, then B dies from the lava
        // with C still credited for the knockback.
        for (victim, attacker) in [(1, 0), (2, 1)] {
            let player = &mut world.players[victim];
            player.pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
            player.hp = Fix64::from_num(0.1);
            player.last_hit_by = Some(attacker);
            world.step(vec![PlayerInput::default(); 3], Fix64::from_num(1.0 / 60.0));
            assert!(!world.players[victim].alive);
        }
        settle_round(&mut world, &mut meta);
        let posthumous = &meta.profiles[1];
        assert_eq!((posthumous.total_kills, posthumous.score), (1, 1));
        assert_eq!(posthumous.current_streak, 0);
        assert_eq!(meta.profiles[0].current_streak, 1);
    }

    #[test]
    #[cfg(feature = "steam")]
    fn steam_ffa_three_rounds_settle_once_across_shop_and_snapshot_boundaries() {
        use super::{prepare_battle_world, settle_steam_round_frame, Fix64, MatchConfig,
            MatchPhase, MatchState, PlayerInput, Vec2, World};
        use game_core::world_ser::{pack_snapshot, snapshot_from_bytes, world_to_bytes};

        let config = MatchConfig { total_rounds: 3, game_mode: 1, ..MatchConfig::default() };
        let mut meta = MatchState::new(config, &[0, 1, 2], game_core::MAX_SKILL_SLOTS);
        let mut world = World::new(3, 21);
        meta.begin_first_round_config();
        for round in 1..=3 {
            assert_eq!(meta.phase, MatchPhase::Learning);
            assert_eq!(meta.is_first_config(), round == 1);
            let balances: Vec<_> = meta.profiles.iter().map(|p| p.gold).collect();
            assert!(meta.tick_learning(meta.learn_remaining));
            assert!(!meta.tick_learning(1.0));
            assert_eq!(meta.round, round);
            assert_eq!(meta.profiles.iter().map(|p| p.gold).collect::<Vec<_>>(), balances);
            prepare_battle_world(&mut world, &meta);
            assert_eq!(world.round_number, round);
            assert!(world.players.iter().all(|p| p.alive));
            assert!(!world.round_over());

            // Recover the committed battle baseline before playing the terminal frame.
            (world, meta) = snapshot_from_bytes(&pack_snapshot(&world_to_bytes(&world), &meta)).unwrap();
            for player in &mut world.players[1..] {
                player.pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
                player.hp = Fix64::from_num(0.1);
            }
            world.step(vec![PlayerInput::default(); 3], Fix64::from_num(1.0 / 60.0));
            let seq = u64::from(round - 1);
            assert!(settle_steam_round_frame(&mut world, &mut meta, seq));
            assert_eq!(meta.round_placements.len(), round as usize);
            assert_eq!(meta.profiles[0].score, round);
            let settled = pack_snapshot(&world_to_bytes(&world), &meta);
            (world, meta) = snapshot_from_bytes(&settled).unwrap();
            assert!(!settle_steam_round_frame(&mut world, &mut meta, seq));
            assert_eq!(pack_snapshot(&world_to_bytes(&world), &meta), settled);
        }
        assert_eq!(meta.phase, MatchPhase::Finished);
        assert!(!meta.tick_learning(100.0));
    }

    #[test]
    #[cfg(feature = "steam")]
    fn steam_ffa_next_round_clears_live_combat_effects() {
        use super::{
            authority_inputs, prepare_battle_world, settle_steam_round_frame, Fix64, MatchConfig,
            MatchPhase, MatchState, PlayerInput, Vec2, World,
        };
        use game_core::{netcode::encode_player_input, skill::SkillId};

        let dt = Fix64::from_num(1.0 / 60.0);
        let fireball = SkillId::S000;
        let twins = SkillId::S017;
        let mut world = World::new(3, 1005);
        world.configure_shrink(1000.0, 90.0);
        world.obstacles.clear();
        world.ice.clear();
        let victim = Vec2::new(Fix64::from_num(180), Fix64::ZERO);
        world.players[0].pos = victim;
        world.players[1].pos = Vec2::ZERO;
        world.players[2].pos = Vec2::new(Fix64::ZERO, Fix64::from_num(300));
        world.players[1].forms[twins.as_u32() as usize] = true;
        let mut meta = MatchState::new(MatchConfig::default(), &[0, 1, 2], game_core::MAX_SKILL_SLOTS);
        meta.enter_first_round();

        let step = |world: &mut World, inputs: [PlayerInput; 3]| {
            let frame = inputs
                .iter()
                .enumerate()
                .map(|(slot, input)| (slot as u8, encode_player_input(input)))
                .collect();
            world.step(authority_inputs(3, frame), dt);
        };
        let cast = |world: &mut World, slot: usize, skill, target| {
            let mut inputs = std::array::from_fn(|_| PlayerInput::default());
            inputs[slot].cast = Some((skill, Some(target)));
            step(world, inputs);
        };
        let idle = |world: &mut World| step(world, std::array::from_fn(|_| PlayerInput::default()));

        cast(&mut world, 1, twins, victim);
        for _ in 0..60 {
            if world.players[0].tree_silenced(fireball.tree()) {
                break;
            }
            idle(&mut world);
        }
        assert!(world.players[0].tree_silenced(fireball.tree()), "twins must hit the surviving player");
        cast(&mut world, 0, fireball, Vec2::ZERO);
        assert!(!world.players[0].caster.is_busy(), "silence must block the fireball in round one");

        let aim = world.players[0].pos;
        cast(&mut world, 2, fireball, aim);
        for _ in 0..60 {
            if world.players[0].kb_vel != Vec2::ZERO {
                break;
            }
            idle(&mut world);
        }
        assert_ne!(world.players[0].kb_vel, Vec2::ZERO, "the fireball must knock back the survivor");

        // End the round through environmental damage while both effects are active.
        for player in &mut world.players[1..] {
            player.pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
            player.hp = Fix64::from_num(0.1);
        }
        idle(&mut world);
        assert!(world.players[0].alive && world.players[0].tree_silenced(fireball.tree()));
        assert_ne!(world.players[0].kb_vel, Vec2::ZERO);
        assert!(settle_steam_round_frame(&mut world, &mut meta, 200));
        assert_eq!(meta.phase, MatchPhase::Learning);

        assert!(meta.tick_learning(meta.learn_remaining));
        prepare_battle_world(&mut world, &meta);
        assert_eq!(meta.round, 2);
        let spawn = world.players[0].pos;
        idle(&mut world);
        assert_eq!(world.players[0].pos, spawn, "the first idle frame must keep the spawn position");
        assert_eq!(world.players[0].kb_vel, Vec2::ZERO);
        assert!(!world.players[0].tree_silenced(fireball.tree()));
        cast(&mut world, 0, fireball, Vec2::ZERO);
        assert!(world.players[0].caster.is_busy(), "the new round must allow a fresh fireball");
    }

    #[test]
    fn ffa_settlement_clears_lava_victim_streak_without_creating_a_kill() {
        use super::{settle_round, Fix64, MatchConfig, MatchState, PlayerInput, Vec2, World};

        let mut world = World::new(3, 21);
        let mut meta = MatchState::new(MatchConfig::default(), &[0, 1, 2], game_core::MAX_SKILL_SLOTS);
        meta.enter_first_round();
        meta.register_kill(0);
        meta.register_kill(2);
        let before = meta.profiles.iter().map(|p| p.total_kills).collect::<Vec<_>>();
        for slot in [1, 2] {
            world.players[slot].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
            world.players[slot].hp = Fix64::from_num(0.1);
        }
        world.step(vec![PlayerInput::default(); 3], Fix64::from_num(1.0 / 60.0));
        assert!(world.round_over());
        assert_eq!(world.round_winners(), vec![0]);
        assert_eq!(world.players[2].last_hit_by, None);
        settle_round(&mut world, &mut meta);
        assert_eq!(meta.profiles[2].current_streak, 0);
        assert_eq!(meta.profiles[0].current_streak, 1);
        assert_eq!(meta.profiles.iter().map(|p| p.total_kills).collect::<Vec<_>>(), before);
    }

    #[cfg(feature = "steam")]
    #[test]
    fn steam_ffa_terminal_frame_is_committed_once_across_three_peers() {
        check_steam_round_terminal_frame(1, false, false);
    }

    #[cfg(feature = "steam")]
    #[test]
    fn steam_last_survivor_terminal_frame_is_committed_once_across_three_peers() {
        check_steam_round_terminal_frame(5, false, false);
        check_steam_round_terminal_frame(5, true, false);
    }

    #[cfg(feature = "steam")]
    #[test]
    fn steam_finished_host_serves_terminal_frame_and_rejoin_snapshot() {
        check_steam_round_terminal_frame(1, true, false);
    }

    #[cfg(feature = "steam")]
    #[test]
    fn steam_ffa_successor_can_recover_when_neither_client_received_terminal_frame() {
        check_steam_round_terminal_frame(1, true, true);
    }

    #[cfg(feature = "steam")]
    fn check_steam_round_terminal_frame(mode: u8, final_round: bool, migrate_after_lost_frame: bool) {
        use super::{
            steam::Checkpoint, service_finished_steam_recovery, settle_steam_round_frame, Fix64, MatchConfig,
            MatchPhase, MatchState, PlayerInput, Vec2, World,
        };
        use game_core::netcode::{decode_player_input, encode_player_input};
        use game_core::progress::PlayerConfig;
        use game_core::world_ser::{pack_snapshot, world_to_bytes};
        use net::{ClientLockstep, HostLockstep, Packet, Peer, Transport};
        use crate::steam::test_wire::{Mailbox, MemoryTransport};

        let mail = Mailbox::default();
        let peer = |id| Peer::Steam { id, conn: None };
        let transport = |id| MemoryTransport { peer: peer(id), mail: mail.clone() };
        let mut host = HostLockstep::new(transport(100), 3, true);
        host.set_client_identities(&[Some(200), Some(300)]);
        let mut clients = [
            ClientLockstep::new(transport(200), 1, peer(100)),
            ClientLockstep::new(transport(300), 2, peer(100)),
        ];
        let mut worlds = std::array::from_fn::<_, 3, _>(|_| {
            let mut world = World::new(3, 21);
            world.configure_mode(mode);
            world.obstacles.clear();
            world.ice.clear();
            world.players[0].pos = Vec2::ZERO;
            world.players[1].pos = Vec2::new(Fix64::from_num(120), Fix64::ZERO);
            world.players[2].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
            world.players[2].hp = Fix64::from_num(0.1);
            world
        });
        let mut metas = std::array::from_fn::<_, 3, _>(|_| {
            let config = if final_round {
                MatchConfig { total_rounds: 1, game_mode: mode, ..MatchConfig::default() }
            } else {
                MatchConfig { game_mode: mode, ..MatchConfig::default() }
            };
            let mut meta = MatchState::new(config, &[0, 1, 2], 8);
            meta.enter_first_round();
            meta
        });
        let mut buf = [0; 8192];
        let input = encode_player_input(&PlayerInput::default());
        let step = |world: &mut World, entries: net::FrameData| {
            let mut inputs = vec![PlayerInput::default(); 3];
            for (slot, bytes) in entries {
                inputs[slot as usize] = decode_player_input(&bytes).unwrap();
            }
            world.step(inputs, Fix64::from_num(1.0 / 60.0));
        };

        for cli in &mut clients {
            cli.send_room_state(true, false, &input).unwrap();
        }
        host.poll(&mut buf);
        host.set_local_input(Some(input.clone()));
        let (seq, frame) = host.try_emit().unwrap();
        assert_eq!(seq, 0);
        step(&mut worlds[0], frame);
        step(&mut worlds[1], clients[0].step_frame(&mut buf).unwrap().unwrap());
        step(&mut worlds[2], clients[1].step_frame(&mut buf).unwrap().unwrap());
        for (world, meta) in worlds.iter_mut().zip(metas.iter_mut()) {
            assert!(!settle_steam_round_frame(world, meta, 0));
            assert_eq!(world.alive_count(), 2);
            world.players[0].pos = Vec2::new(Fix64::from_num(-1800), Fix64::ZERO);
            world.players[0].hp = Fix64::from_num(0.25);
            world.players[1].pos = Vec2::new(Fix64::from_num(1800), Fix64::ZERO);
            world.players[1].hp = Fix64::from_num(0.1);
        }

        // Host has two ticks of budget. Without the break, the winner dies on the second.
        let mut terminal_checkpoint = None;
        for _ in 0..2 {
            host.set_local_input(Some(input.clone()));
            let (seq, frame) = host.try_emit().unwrap();
            step(&mut worlds[0], frame);
            let checkpoint = Checkpoint::sample(&mut host, &worlds[0], seq, seq + 1);
            if settle_steam_round_frame(&mut worlds[0], &mut metas[0], seq) {
                terminal_checkpoint = Some(checkpoint);
                break;
            }
        }
        assert_eq!(host.next_seq(), 2);
        assert_eq!(worlds[0].round_winners(), vec![0]);

        // Neither a delayed delivery nor a duplicate can move or settle a frame twice.
        let terminal = {
            let mut mail = mail.borrow_mut();
            let inbox = mail.get_mut(&peer(300)).unwrap();
            let position = inbox.iter().position(|(_, bytes)| {
                matches!(Packet::decode(bytes), Some(Packet::Frame { seq: 1, .. }))
            }).expect("host's terminal frame");
            inbox.remove(position).unwrap()
        };
        assert!(clients[1].step_frame(&mut buf).unwrap().is_none());
        assert_eq!(metas[2].phase, MatchPhase::Fighting);
        terminal_checkpoint.unwrap().publish(&mut host, &worlds[0], &metas[0], true);

        if final_round {
            assert_eq!(metas[0].phase, MatchPhase::Finished);
            let terminal_world = world_to_bytes(&worlds[0]);
            let snapshot = pack_snapshot(&terminal_world, &metas[0]);
            if migrate_after_lost_frame {
                {
                    let mut mail = mail.borrow_mut();
                    // Neither peer gets frame 1. Only the eventual successor
                    // receives the finished snapshot before the old host leaves.
                    mail.get_mut(&peer(200)).unwrap().retain(|(_, bytes)| {
                        !matches!(Packet::decode(bytes), Some(Packet::Frame { seq: 1, .. }))
                    });
                    mail.get_mut(&peer(300)).unwrap().clear();
                }
                drop(host);
                let [mut successor, mut returning] = clients;
                assert!(successor.step_frame(&mut buf).unwrap().is_none());
                assert!(returning.step_frame(&mut buf).unwrap().is_none());
                assert_eq!(successor.expect_seq(), 1);
                assert_eq!(returning.expect_seq(), 1);
                let recovered = successor.take_takeover_world()
                    .expect("a successor needs a finished snapshot when no client received the terminal frame");
                assert_eq!((recovered.seq, recovered.index, recovered.meta.phase), (2, 1, MatchPhase::Finished));
                assert_eq!(recovered.meta.round_placements, [vec![0, 1, 2]]);
                let recovered_bytes = pack_snapshot(&world_to_bytes(&recovered.world), &recovered.meta);
                let mut successor = HostLockstep::takeover(
                    successor, 1, 3, vec![0, 2], vec![None, Some(peer(300))],
                    vec![true, false], vec![Some(100), Some(300)], Some((recovered_bytes, recovered.seq)),
                );
                successor.set_local_identity(200);
                returning.retarget_host(peer(200));
                returning.send_reconnect_req(300).unwrap();
                service_finished_steam_recovery(MatchPhase::Finished, Some(&mut successor));
                let result = returning.recv_rejoined_world(&mut buf, true).unwrap().unwrap();
                assert_eq!((result.seq, result.index), (2, 2));
                assert_eq!(pack_snapshot(&world_to_bytes(&result.world), &result.meta), snapshot);
                assert_eq!(successor.next_seq(), 2);
                return;
            }
            // B misses the terminal frame and asks the host for a resend.
            mail.borrow_mut().get_mut(&peer(200)).unwrap().clear();
            transport(200)
                .send_to(&Packet::ReqFrame { seq: 1 }.encode(), &peer(100))
                .unwrap();
            // C is already in the normal rejoin flow and needs the settled result.
            assert!(clients[1]
                .rejoin_world_step(&mut buf, 300, 0, 15)
                .unwrap()
                .is_none());

            service_finished_steam_recovery(MatchPhase::Fighting, Some(&mut host));
            assert!(clients[0].step_frame(&mut buf).unwrap().is_none());
            assert!(clients[1].recv_rejoined_world(&mut buf, true).unwrap().is_none());

            service_finished_steam_recovery(metas[0].phase, Some(&mut host));
            let frame = clients[0]
                .step_frame(&mut buf)
                .unwrap()
                .expect("finished host must serve its terminal frame");
            step(&mut worlds[1], frame);
            assert!(settle_steam_round_frame(&mut worlds[1], &mut metas[1], 1));
            let recovery = clients[1]
                .recv_rejoined_world(&mut buf, true)
                .unwrap()
                .expect("finished host must serve its settled snapshot");
            assert_eq!((recovery.seq, recovery.index), (2, 2));
            worlds[2] = recovery.world;
            metas[2] = recovery.meta;

            service_finished_steam_recovery(metas[0].phase, Some(&mut host));
            assert_eq!(host.next_seq(), 2);
            let (cached, seq) = host.current_snapshot().unwrap();
            assert_eq!((cached, *seq), (&snapshot, 2));
            for cli in &mut clients {
                assert_eq!(cli.expect_seq(), 2);
                assert!(cli.step_frame(&mut buf).unwrap().is_none());
            }
            for (world, meta) in worlds.iter_mut().zip(metas.iter_mut()) {
                assert_eq!(meta.phase, MatchPhase::Finished);
                assert_eq!(meta.round_placements, [vec![0, 1, 2]]);
                assert_eq!(meta.profiles[0].score, 1);
                assert!(!settle_steam_round_frame(world, meta, 1));
                assert_eq!(pack_snapshot(&world_to_bytes(world), meta), snapshot);
            }
            return;
        }

        mail.borrow_mut().get_mut(&peer(300)).unwrap().extend([terminal.clone(), terminal.clone()]);
        for (i, budget) in [1, 4].into_iter().enumerate() {
            for _ in 0..budget {
                let seq = clients[i].expect_seq();
                let Some(frame) = clients[i].step_frame(&mut buf).unwrap() else { break };
                step(&mut worlds[i+1], frame);
                if settle_steam_round_frame(&mut worlds[i+1], &mut metas[i+1], seq) {
                    assert_eq!(seq, 1);
                    break;
                }
            }
            assert_eq!(clients[i].expect_seq(), 2);
            assert!(clients[i].step_frame(&mut buf).unwrap().is_none());
        }
        let projection = |meta: &MatchState| {
            meta.profiles.iter().map(|p| (p.score, p.gold, p.total_kills)).collect::<Vec<_>>()
        };
        let expected = projection(&metas[0]);
        let terminal_world = world_to_bytes(&worlds[0]);
        assert_eq!(expected[0].0, 1);
        for (world, meta) in worlds.iter_mut().zip(metas.iter_mut()) {
            assert_eq!(meta.phase, MatchPhase::Learning);
            assert_eq!(meta.round_placements, [vec![0, 1, 2]]);
            assert_eq!(world_to_bytes(world), terminal_world);
            assert!(!settle_steam_round_frame(world, meta, 1));
            assert_eq!(projection(meta), expected);
        }

        // Model a request already in flight from before the final frame arrived.
        // Host handles it through the same receive path used during config sync.
        transport(200).send_to(&Packet::ReqFrame { seq: 1 }.encode(), &peer(100)).unwrap();
        host.poll_cfg(&mut buf);
        assert!(mail.borrow()[&peer(200)].iter().any(|(from, bytes)| {
            *from == peer(100) && *bytes == terminal.1
        }), "Host should really retransmit its cached terminal frame");
        assert!(clients[0].pump_learning(&mut buf).unwrap());
        assert_eq!(clients[0].expect_seq(), 2);
        assert_eq!(clients[0].pending_len(), 0);

        for meta in &mut metas {
            assert!(meta.tick_learning(meta.learn_remaining + 1.0));
            assert_eq!((meta.phase, meta.round), (MatchPhase::Fighting, 2));
        }

        let round = metas[0].round;
        host.set_config_round(round);
        host.set_local_cfg(PlayerConfig::from_profile(&metas[0].profiles[0]).encode());
        for (i, cli) in clients.iter_mut().enumerate() {
            cli.set_config_round(round);
            let slot = i + 1;
            cli.send_cfg(&PlayerConfig::from_profile(&metas[slot].profiles[slot]).encode())
                .unwrap();
        }
        host.poll_cfg(&mut buf);
        let all = host.collect_cfgs().unwrap();
        assert_eq!(all.len(), 3);
        host.broadcast_cfgs(&all);
        host.reset_cfgs();
        host.reset_round_inputs();
        for cli in &mut clients {
            assert_eq!(cli.recv_cfg_all(&mut buf).unwrap(), Some((all.clone(), vec![0, 1, 2])));
            assert_eq!(cli.expect_seq(), 2);
        }
        for (world, meta) in worlds.iter_mut().zip(metas.iter_mut()) {
            for (slot, bytes) in &all {
                PlayerConfig::decode(bytes).unwrap().apply_to(&mut meta.profiles[usize::from(*slot)]);
            }
            for (profile, player) in meta.profiles.iter().zip(&mut world.players) {
                player.apply_profile_sync(profile);
            }
            world.round_number = round;
            world.reset_round();
        }

        // A second copy arrives after C consumes the new round's config.
        mail.borrow_mut().get_mut(&peer(300)).unwrap().push_back(terminal);
        for cli in &mut clients {
            assert!(
                cli.step_frame(&mut buf).unwrap().is_none(),
                "AUDIT_OLD_TERMINAL_FRAME_NEXT_ROUND: old terminal frame advanced the next round"
            );
            assert_eq!(cli.expect_seq(), 2);
            assert_eq!(cli.frame_requests_sent(), 0);
            cli.send_room_state(true, false, &input).unwrap();
        }
        let new_input = encode_player_input(&PlayerInput {
            set_target: Some(Vec2::new(Fix64::from_num(-800), Fix64::ZERO)),
            ..PlayerInput::default()
        });
        host.set_local_input(Some(new_input.clone()));
        host.poll(&mut buf);
        let (seq, frame) = host.try_emit().unwrap();
        assert_eq!(seq, 2);
        assert_eq!(frame[0], (0, new_input));
        step(&mut worlds[0], frame.clone());
        for (i, cli) in clients.iter_mut().enumerate() {
            assert_eq!(cli.expect_seq(), seq);
            let replay = cli.step_frame(&mut buf).unwrap().unwrap();
            assert_eq!(replay, frame);
            step(&mut worlds[i+1], replay);
            assert_eq!(world_to_bytes(&worlds[i+1]), world_to_bytes(&worlds[0]));
            assert_eq!(cli.expect_seq(), seq + 1);
            assert!(cli.step_frame(&mut buf).unwrap().is_none());
        }
    }

    /// 学习期技能键是全局快捷选树；J 已释放，K/L 仍为固定页签。
    #[test]
    fn learning_skill_keys_are_global_and_j_is_free() {
        use game_core::skill::CastKey;
        let keys = super::local_settings::DEFAULT_SKILL_KEYS;
        assert_eq!(super::learn_tree_for_letter('c', &keys), Some(CastKey::C));
        assert_eq!(super::learn_tree_for_letter('r', &keys), Some(CastKey::R));
        assert_eq!(super::learn_tree_for_letter('g', &keys), Some(CastKey::G));
        assert_eq!(super::learn_tree_for_letter('j', &keys), None, "J 未绑定技能时应无动作");
        assert_eq!(super::learn_tree_for_letter('k', &keys), None, "K 是固定页签");
        assert_eq!(super::learn_tree_for_letter('l', &keys), None, "L 是固定页签");
        assert!(!super::LEARN_RESERVED.contains(&'j'), "J 不再保留");
        assert!(super::LEARN_RESERVED.contains(&'k'));
        let mut custom = keys;
        custom[0] = 'j';
        assert_eq!(super::learn_tree_for_letter('j', &custom), Some(CastKey::C), "自定义 J 应能选 C 树");
    }

    /// 退格卖出的**目标解析**（纯函数）：三种情形都要对 ——
    /// ① 未选中或未持有 → 不卖；② 选中"已持有家族的购买行" → 卖**当前持有**那件；
    /// ③ 选中"满级行" → 卖它自己。
    #[test]
    fn shop_sell_target_resolution() {
        use game_core::item::ItemId;
        let row = |label: &str, buy: Option<ItemId>, sell: Option<ItemId>| super::ShopRow {
            label: label.to_string(),
            buy,
            sell,
            desc: "",
        };

        // ① 空行 + 未选中 → None
        let empty: Vec<super::ShopRow> = Vec::new();
        assert_eq!(super::Game::shop_sell_target(&empty, None), None);

        // ② 持有 Boots1、可升 Boots2：选中购买行(Boots2) 应解析出**卖 Boots1**
        let rows = vec![
            row("Boots1 → Boots2", Some(ItemId::Boots2), Some(ItemId::Boots1)),
            row("Cloak1", Some(ItemId::Cloak1), None),
        ];
        assert_eq!(
            super::Game::shop_sell_target(&rows, Some(ItemId::Boots2)),
            Some(ItemId::Boots1),
            "选中购买行应卖当前持有那件"
        );
        // 未选中时不能卖出其他物品。
        assert_eq!(
            super::Game::shop_sell_target(&rows, None),
            None
        );
        // 当前分类即使有别件装备，也不能用它替代未持有的选中行。
        assert_eq!(
            super::Game::shop_sell_target(&rows, Some(ItemId::Cloak1)),
            None
        );

        // ③ 满级行：无购买目标，持有物本身可卖
        let maxed = vec![row("Boots3（已满级）", None, Some(ItemId::Boots3))];
        assert_eq!(
            super::Game::shop_sell_target(&maxed, Some(ItemId::Boots3)),
            Some(ItemId::Boots3),
            "满级行的持有物即卖它自己"
        );
        assert_eq!(
            super::Game::shop_sell_target(&maxed, None),
            None
        );
    }

    /// 商店"一行两动作"（用户建议）：同一家族只有一行，行内同时给出可购目标与持有物；
    /// **行标签不再带 `[买]`/`[卖]` 前缀**（动作移到详情区按钮）。
    #[test]
    fn shop_rows_have_single_row_per_family_with_buy_and_sell() {
        use game_core::item::ItemId;
        use game_core::meta::PlayerProfile;

        // 空手：任意家族都不应有卖出项，但都应有可购目标。
        let mut p = PlayerProfile::new(0, 8);
        p.gold = 100;
        let rows = Game::shop_rows(&p, 0);
        assert!(!rows.is_empty(), "商店应有可购买项");
        assert!(
            rows.iter().all(|r| r.sell.is_none()),
            "未持有任何物品时不应有卖出项"
        );
        assert!(rows.iter().all(|r| r.buy.is_some()), "应都有可购买目标");
        assert!(
            rows.iter().all(|r| !r.label.contains("[买]") && !r.label.contains("[卖]")),
            "行标签不应再带 [买]/[卖] 前缀：{:?}",
            rows.iter().map(|r| &r.label).collect::<Vec<_>>()
        );

        // 买一件一级靴 → 该家族那一行应带卖出项（当前持有），且**不额外多出一行**。
        assert!(p.buy_item(ItemId::Boots1), "应能购买一级靴");
        let before = Game::shop_rows(&p, 0).len();
        let rows = Game::shop_rows(&p, 0);
        let boot_row = rows
            .iter()
            .find(|r| r.sell == Some(ItemId::Boots1))
            .expect("靴家族应有一行");
        assert_eq!(boot_row.buy, Some(ItemId::Boots2), "持有 Boots1 时下一档应为 Boots2");
        assert_eq!(
            rows.len(),
            before,
            "同一家族不应因购买而多出一行（一行两动作）"
        );
    }

    /// 回归：升级后“选中值”会从买入目标变成已持有那件，列表高亮必须仍命中同一行。
    #[test]
    fn shop_row_selection_matches_buy_or_sell() {
        use game_core::item::ItemId;
        // 买入 Boots1 后重算的行：买入目标 Boots2、持有 Boots1。
        let row = super::ShopRow {
            label: "Boots1 → Boots2".to_string(),
            buy: Some(ItemId::Boots2),
            sell: Some(ItemId::Boots1),
            desc: "",
        };
        assert!(Game::shop_row_selected(&row, Some(ItemId::Boots2)), "命中买入目标应高亮");
        assert!(
            Game::shop_row_selected(&row, Some(ItemId::Boots1)),
            "升级后选中值变为已持有那件，同一行仍应高亮（回归）"
        );
        assert!(!Game::shop_row_selected(&row, Some(ItemId::Cloak1)), "不相干的 id 不应高亮");
        assert!(!Game::shop_row_selected(&row, None), "未选中不应高亮");
    }

    /// 商店「购买」按钮的禁用原因：金币不足 / 背包已满 / 已满级。
    #[test]
    fn shop_buy_block_reports_reasons() {
        use game_core::item::ItemId;
        use game_core::meta::PlayerProfile;
        let mut p = PlayerProfile::new(0, 8);
        p.gold = 100;
        let rows = Game::shop_rows(&p, 0);
        assert_eq!(Game::shop_buy_block(&p, &rows[0]), None, "金币足/背包空应可买");
        // 满级行不可买
        let maxed = super::ShopRow {
            label: String::new(),
            buy: None,
            sell: Some(ItemId::Boots3),
            desc: "",
        };
        assert_eq!(Game::shop_buy_block(&p, &maxed), Some("已满级"));
        // 金币不足
        p.gold = 0;
        assert_eq!(Game::shop_buy_block(&p, &rows[0]), Some("金币不足"));
    }

    /// 回归：Steam 建房的默认开局设置必须严格等于 `MatchConfig::default()`（单一真值源）。
    /// 否则房间界面显示的默认值会与 098c/模拟不一致（曾出现初始金 0≠20、每轮金 20≠10）。
    #[cfg(feature = "steam")]
    #[test]
    fn steam_defaults_match_matchconfig_default() {
        let d = game_core::meta::MatchConfig::default();
        assert_eq!(super::STEAM_DEFAULT_ROUNDS, d.total_rounds, "总轮数");
        assert_eq!(super::STEAM_DEFAULT_LEARN_SECS as f64, d.between_rounds_time_secs, "局间时长 uo");
        assert_eq!(super::STEAM_DEFAULT_STARTING_GOLD, d.starting_gold, "初始金币 Qo");
        assert_eq!(super::STEAM_DEFAULT_GOLD_PER_ROUND, d.gold_per_round, "每轮金币 qo");
    }

    /// 回归（S1）：开局用的 `MatchConfig` 必须**完整保留房间设置**（不再被 `match_config()` 子集丢字段），
    /// 且保留“国王模式强制两队”的派生。
    #[cfg(feature = "steam")]
    #[test]
    fn authored_match_cfg_keeps_room_settings_and_king_teams() {
        let mut cfg = game_core::meta::MatchConfig::default();
        cfg.gold_per_kill = 7;
        cfg.score_per_assist = 3;
        cfg.first_round_time_secs = 55.0;
        cfg.damage_mult = 1.25;
        cfg.pillar_mode = 2;
        let out = super::authored_match_cfg(&cfg, 1);
        assert_eq!(out.gold_per_kill, 7, "击杀金应保留");
        assert_eq!(out.score_per_assist, 3, "助攻得分应保留");
        assert_eq!(out.first_round_time_secs, 55.0, "首轮时长应保留");
        assert_eq!(out.damage_mult, 1.25, "伤害倍率应保留");
        assert_eq!(out.pillar_mode, 2, "柱子模式应保留");
        assert_eq!(out.team_count, 1, "非国王模式：沿用房间设置");
        let mut king = cfg.clone();
        king.game_mode = 4;
        assert_eq!(super::authored_match_cfg(&king, 1).team_count, 2, "国王模式应强制两队");
    }

    #[cfg(feature = "steam")]
    #[test]
    fn king_lobby_mode_change_uses_the_final_participant_teams() {
        use game_core::meta::{MatchConfig, MatchState};
        use game_core::progress::PlayerConfig;
        use net_steam::lobby::{LobbyPlayerTable, SteamID};

        // A joins first. B joins later but sorts ahead of A in the actual lobby mapping.
        let (host, a, b) = (SteamID(100), SteamID(30), SteamID(20));
        let earlier = LobbyPlayerTable::new(host, vec![host, a]);
        let current = LobbyPlayerTable::new(host, vec![host, a, b]);
        assert_eq!(earlier.slot_of(a), Some(1));
        assert_eq!(current.slot_of(a), Some(2));
        assert_eq!(current.slot_of(b), Some(1));

        let ffa = MatchConfig::default();
        let mut b_meta = MatchState::new(ffa.clone(), &[0, 1, 2], 8);
        let mut selected = ffa;
        selected.game_mode = 4;
        b_meta.config = selected.clone(); // lobby setting update does not rebuild profiles
        let king_cfg = super::authored_match_cfg(&selected, 1);
        // With roster and existing world both at 3, entered_config does not rebuild B's profiles.
        let (roster_len, b_world_len) = (current.total_players(), 3);
        assert!(roster_len <= b_world_len);
        let b_slot = current.slot_of(b).unwrap() as usize;
        let mut all = b_meta.profiles.iter().map(|profile| {
            (profile.player_id as u8, PlayerConfig::from_profile(profile).encode())
        }).collect::<Vec<_>>();

        let final_meta = MatchState::new(king_cfg, &[0, 1, 2], 8);
        assert_eq!(final_meta.profiles.iter().map(|p| p.team).collect::<Vec<_>>(), vec![0, 0, 1]);
        assert!(!super::shop_configs_match(&final_meta, &all));
        super::assign_steam_shop_teams(&final_meta, &mut all);
        assert_eq!(PlayerConfig::decode(&all[b_slot].1).unwrap().team, 0);
        assert!(super::shop_configs_match(&final_meta, &all));
        assert_eq!(final_meta.profiles[b_slot].team, 0,
            "AUDIT_KING_LOBBY_STALE_TEAM: B's pre-king team must not replace the final assignment");
    }

    /// 累加器封顶：卡顿后不能一帧内快进超过 MAX_CATCHUP_STEPS 步。
    #[test]
    fn accumulate_tick_caps_catchup() {
        let cap = super::MAX_CATCHUP_STEPS as f64 * super::TICK;
        let a = super::accumulate_tick(0.0, super::TICK);
        assert!((a - super::TICK).abs() < 1e-12, "正常一帧应约一个 TICK，实际 {a}");
        assert!((super::accumulate_tick(0.0, 10.0) - cap).abs() < 1e-12, "巨大卡顿应封顶");
        assert!((super::accumulate_tick(0.0, 100.0) - cap).abs() < 1e-12, "单帧 dt 上限也应封顶");
        let near = cap - 1e-6;
        assert!((super::accumulate_tick(near, 1.0) - cap).abs() < 1e-12);
    }

    /// 回归：击退/冲刺期间不得清除右键移动目标；只有到位才清。
    #[test]
    fn ludicrous_kill_uses_live_round_damage() {
        use game_core::fix::Fix64;
        let mut w = game_core::world::World::new(2, 1);
        assert!(super::is_ludicrous_kill(&w, 1), "fresh round: zero damage");
        w.damage_matrix[1][0] += Fix64::ONE;
        assert!(!super::is_ludicrous_kill(&w, 1), "victim dealt damage -> not ludicrous");
        w.reset_round();
        assert!(super::is_ludicrous_kill(&w, 1), "new round resets the damage row");
    }

    #[test]
    fn player_target_clear_requires_arrival_and_no_displacement() {
        use game_core::fix::{Fix64, Vec2};
        let v = |x: f64| Vec2::new(Fix64::from_num(x), Fix64::ZERO);
        let near = v(5.0);
        let target = v(0.0);
        let f = super::Game::should_clear_player_target;
        // 未被世界接受过 → 不清（避免刚下目标、world 尚未应用时丢指令）
        assert!(!f(false, false, false, target, near, target));
        // 到达附近且未处于位移/冲刺 → 清
        assert!(f(true, false, false, near, target, target));
        // 远离目标 → 不清
        assert!(!f(true, false, false, v(50.0), v(60.0), target));
        // **击退中**（control）即便在目标附近也不清（核心回归）
        assert!(!f(true, true, false, near, target, target));
        // **冲刺中**同样不清
        assert!(!f(true, false, true, near, target, target));
        // 精确到达 → 清
        assert!(f(true, false, false, target, target, target));
        // Ice: one tick can pass from -20 to +20; the swept segment crosses the target.
        assert!(f(true, false, false, v(-20.0), v(20.0), target));
        // Cast/knockback interruption: segment is far from the target, must not clear.
        assert!(!f(true, false, false, v(100.0), v(110.0), target));
    }

    /// 飘字的血量变化归类：伤害为负、治疗为正、微小变化忽略。
    /// 持续伤害累积飘字：小额伤害攒够阈值才出一次，且不丢总量。
    #[test]
    fn accumulate_damage_float_emits_after_threshold() {
        let mut acc = 0.0f32;
        // 单帧 0.005 的 DoT：累积到 -1.0 才出字（浮点误差，多跑一帧）。
        let mut emitted = Vec::new();
        for _ in 0..201 {
            if let Some(t) = super::accumulate_damage_float(&mut acc, -0.005, 1.0) {
                emitted.push(t);
            }
        }
        assert_eq!(emitted, vec!["-1".to_string()], "累积满 1.0 应飘一次");
        // 单帧大伤害立即出字，不受累积影响。
        assert_eq!(super::accumulate_damage_float(&mut acc, -13.4, 1.0).unwrap(), "-13");
        // 回血（delta>=0）不累积、不出字。
        assert_eq!(super::accumulate_damage_float(&mut acc, 0.5, 1.0), None);
        assert_eq!(acc, 0.0, "大伤害后已清零");
    }

    #[test]
    fn health_delta_text_classifies_damage_and_heal() {
        assert_eq!(super::health_delta_text(100.0, 87.4), Some("-13".to_string()));
        assert_eq!(super::health_delta_text(50.0, 62.0), Some("+12".to_string()));
        assert_eq!(super::health_delta_text(50.0, 50.4), None, "微小变化忽略");
        assert_eq!(super::health_delta_text(50.0, 49.2), None);
    }

    /// P4-1 就绪脉冲只在「同绑定 + 由未就绪→就绪」时触发。
    #[test]
    fn ready_pulse_edge_only_on_ready_transition() {
        use super::ready_pulse_edge;
        // 由未就绪→就绪：闪。
        assert!(ready_pulse_edge(Some(7), false, Some(7), true));
        // 已就绪（无变化）：不闪。
        assert!(!ready_pulse_edge(Some(7), true, Some(7), true));
        // 空槽 / 换绑：不闪。
        assert!(!ready_pulse_edge(None, false, None, false));
        assert!(!ready_pulse_edge(Some(7), false, Some(9), true));
        // 仍冷却：不闪。
        assert!(!ready_pulse_edge(Some(7), true, Some(7), false));
    }

    /// P4-3：无状态时无图标；关键状态（招架就绪 / 燃烧）出现对应图标。
    #[test]
    fn next_cam_follow_toggle_and_manual_release() {
        use super::next_cam_follow;
        // 按跟随键 → 翻转
        assert!(next_cam_follow(false, true, false));
        assert!(!next_cam_follow(true, true, false));
        // 无输入 → 保持
        assert!(!next_cam_follow(false, false, false));
        assert!(next_cam_follow(true, false, false));
        // 手动操作优先：同一帧「平移 + 按键」也解除（不会被重新打开）
        assert!(!next_cam_follow(true, true, true));
        assert!(!next_cam_follow(false, false, true));
    }

    #[test]
    fn edge_scroll_dir_edges_and_center() {
        use super::edge_scroll_dir;
        // 中心不滚
        assert_eq!(edge_scroll_dir(640.0, 360.0, 1280.0, 720.0, 8.0), (0.0, 0.0));
        // 四边
        assert_eq!(edge_scroll_dir(3.0, 360.0, 1280.0, 720.0, 8.0), (-1.0, 0.0));
        assert_eq!(edge_scroll_dir(1277.0, 360.0, 1280.0, 720.0, 8.0), (1.0, 0.0));
        assert_eq!(edge_scroll_dir(640.0, 3.0, 1280.0, 720.0, 8.0), (0.0, -1.0));
        assert_eq!(edge_scroll_dir(640.0, 717.0, 1280.0, 720.0, 8.0), (0.0, 1.0));
        // 角落 → 斜向；letterbox 越界（负/超）也计入
        assert_eq!(edge_scroll_dir(1.0, 719.0, 1280.0, 720.0, 8.0), (-1.0, 1.0));
        assert_eq!(edge_scroll_dir(-40.0, 400.0, 1280.0, 720.0, 8.0), (-1.0, 0.0));
        assert_eq!(edge_scroll_dir(1320.0, 400.0, 1280.0, 720.0, 8.0), (1.0, 0.0));
        // 边距 0 → 仅严格越界才算
        assert_eq!(edge_scroll_dir(0.0, 0.0, 1280.0, 720.0, 0.0), (0.0, 0.0));
    }

    #[test]
    fn keybind_rows_cover_all_actions_with_groups() {
        use super::{keybind_row_action, keybind_rows, KeybindRow};
        let rows = keybind_rows();
        let actions: Vec<_> = rows
            .iter()
            .filter_map(|r| match r {
                KeybindRow::Action(a) => Some(*a),
                KeybindRow::Header(_) => None,
            })
            .collect();
        assert_eq!(actions, local_settings::BIND_ACTIONS.to_vec(), "每个可绑动作都应出现且顺序一致");
        assert_eq!(actions.len(), 20, "（8 技能 + 停止 + 3 镜头 + 暂停 + 买 + 卖 + 形态 + 商店 3 类 + 静音）");
        let headers = rows.iter().filter(|r| matches!(r, KeybindRow::Header(_))).count();
        assert_eq!(headers, 6, "应有 6 个分组标题");
        // 选择下标 ↔ 显示行号一致，导航不会错位。
        let mut seen = 0usize;
        for row in &rows {
            match row {
                KeybindRow::Header(_) => assert_eq!(keybind_row_action(*row), None),
                KeybindRow::Action(_) => {
                    assert_eq!(
                        keybind_row_action(*row),
                        Some(seen),
                        "第 {seen} 个动作应映到 BIND_ACTIONS[{seen}]"
                    );
                    seen += 1;
                }
            }
        }
        assert_eq!(seen, local_settings::BIND_ACTIONS.len());
    }

    #[test]
    fn named_bind_roundtrips_and_labels() {
        use super::named_key;
        use local_settings::{BindKey, NamedBind};
        for n in NamedBind::ALL {
            assert_eq!(NamedBind::parse(n.code()), Some(n), "命名键代号应可往返");
            assert!(!n.label().is_empty());
            // 映射到 winit 不应 panic（捕获与判定共用）
            let _ = named_key(n);
        }
        assert_eq!(BindKey::parse("SPACE"), Some(BindKey::Named(NamedBind::Space)));
        assert_eq!(BindKey::parse("Q"), Some(BindKey::Char('q')));
        assert_eq!(BindKey::parse("@"), None);
        assert_eq!(BindKey::parse(""), None);
    }

    #[test]
    fn apply_training_settings_respects_toggles() {
        use super::{apply_training_settings, solo_world_and_meta};
        let (mut w, _) = solo_world_and_meta(3);
        let mut s = local_settings::LocalSettings::default();
        s.training_lava = false;
        s.training_shrink = false;
        s.training_obstacles = false;
        apply_training_settings(&mut w, &s);
        assert_eq!(w.lava_damage_mult, game_core::fix::Fix64::ZERO);
        assert!(w.shrink_remaining_secs() > 1.0e6);
        assert!(w.obstacles.is_empty());
    }

    #[test]
    fn training_round_over_rule() {
        use super::training_round_over;
        // 正常回合结束 → 结束（任何模式）
        assert!(training_round_over(true, true, true));
        assert!(training_round_over(true, false, true));
        // Solo：玩家阵亡 → 本轮结束（即使世界层还没判结束）
        assert!(training_round_over(false, true, false), "玩家挂了就该进下一轮配置");
        // Solo：玩家还活着且世界也没结束 → 继续打
        assert!(!training_round_over(false, true, true));
        // 非 Solo（联机）不能因本机玩家死就结束本轮
        assert!(!training_round_over(false, false, false));
    }

    #[test]
    fn solo_world_has_configured_bots_and_no_sandbox() {
        use super::solo_world_and_meta;
        // 默认 3 靶子；**不用 sandbox**（出界/缩圈/回合结算走真实机制）
        let (w, m) = solo_world_and_meta(3);
        assert_eq!(w.players.len(), 4, "1 玩家 + 3 靶子");
        assert!(!w.sandbox, "训练场不再豁免出界/缩圈，否则熔岩靴/出界机制没法测");
        assert_eq!(m.config.starting_gold, 9999);
        assert!(
            m.config.total_rounds > 100,
            "训练场不应几轮就终局（actual {}）",
            m.config.total_rounds
        );
        // 数量夹紧（含非法输入）
        assert_eq!(solo_world_and_meta(0).0.players.len(), 2);
        assert_eq!(solo_world_and_meta(99).0.players.len(), 6);
    }

    #[test]
    fn training_without_shrink_supports_every_dummy_count() {
        let settings = local_settings::LocalSettings {
            training_shrink: false,
            ..Default::default()
        };
        for bots in local_settings::TRAINING_BOTS_MIN..=local_settings::TRAINING_BOTS_MAX {
            let (mut world, _) = solo_world_and_meta_with_settings(bots, &settings);
            let radius = world.arena_radius;
            assert!(world.shrink_remaining_secs() > 3600.0);
            world.reset_round();
            assert!(world.shrink_remaining_secs() > 3600.0);
            let inputs = vec![PlayerInput::default(); world.players.len()];
            world.step(inputs, Fix64::from_num(TICK));
            assert_eq!(world.arena_radius, radius);
        }
    }

    #[test]
    fn sparring_uses_both_fallback_skills_and_checks_range_and_stealth() {
        use game_core::player::BuffKind;
        let mut world = World::new(2, 21);
        let (human, bots) = world.players.split_at_mut(1);
        let target = &mut human[0];
        let bot = &mut bots[0];
        bot.pos = Vec2::ZERO;
        target.pos = Vec2::new(Fix64::from_num(400), Fix64::ZERO);
        let mut rng = Rng::new(21);

        assert_eq!(super::training_bot_cast(bot, target, &mut rng), Some((SkillId::S000, Some(target.pos))));
        bot.caster.begin_cooldown(SkillId::S000, 1, false);
        let choices: Vec<_> = (0..16).map(|_| super::training_bot_cast(bot, target, &mut rng).unwrap().0).collect();
        assert!(choices.iter().all(|s| matches!(s, SkillId::S002 | SkillId::S008)));
        assert!(choices.contains(&SkillId::S002) && choices.contains(&SkillId::S008));
        target.pos.x = Fix64::from_num(900);
        assert_eq!(super::training_bot_cast(bot, target, &mut rng).unwrap().0, SkillId::S008);
        target.pos.x = Fix64::from_num(1300);
        assert!(super::training_bot_cast(bot, target, &mut rng).is_none());
        target.pos.x = Fix64::from_num(400);
        target.add_buff(BuffKind::Stealth, 1.0);
        assert!(super::training_bot_cast(bot, target, &mut rng).is_none());
    }

    #[test]
    fn sparring_casts_go_through_world_effects_and_normal_cooldowns() {
        let mut world = World::new(2, 21);
        world.obstacles.clear();
        world.ice.clear();
        world.players[0].pos = Vec2::new(Fix64::from_num(400), Fix64::ZERO);
        world.players[1].pos = Vec2::ZERO;
        let dt = Fix64::from_num(super::TICK);
        let mut rng = Rng::new(21);
        let mut inputs = vec![PlayerInput::default(); 2];
        inputs[1].cast = super::training_bot_cast(&world.players[1], &world.players[0], &mut rng);
        assert_eq!(inputs[1].cast.unwrap().0, SkillId::S000);
        world.step(inputs, dt);
        let mut saw_fireball = false;
        for _ in 0..90 {
            saw_fireball |= world.projectiles.iter().any(|p| p.owner == 1);
            world.step(vec![PlayerInput::default(); 2], dt);
            if !world.players[1].caster.is_busy()
                && world.players[1].caster.cooldown_remaining(SkillId::S000) > Fix64::ZERO
            {
                break;
            }
        }
        assert!(saw_fireball || world.projectiles.iter().any(|p| p.owner == 1));
        assert!(world.players[1].caster.cooldown_remaining(SkillId::S000) > Fix64::ZERO);
        world.players[1].caster.begin_cooldown(SkillId::S008, 1, false);
        let mut inputs = vec![PlayerInput::default(); 2];
        inputs[1].cast = super::training_bot_cast(&world.players[1], &world.players[0], &mut rng);
        assert_eq!(inputs[1].cast.unwrap().0, SkillId::S002);
        world.step(inputs, dt);
        for _ in 0..90 {
            world.step(vec![PlayerInput::default(); 2], dt);
            if world.players[1].caster.cooldown_remaining(SkillId::S002) > Fix64::ZERO {
                break;
            }
        }
        assert!(world.players[1].caster.cooldown_remaining(SkillId::S002) > Fix64::ZERO);
    }

    #[test]
    fn bot_targets_stay_inside_arena_and_return_when_out() {
        use super::bot_pick_target;
        use game_core::fix::Fix64;
        use game_core::rng::Rng;
        let arena = Fix64::from_num(100.0);
        let mut rng = Rng::new(7);
        for _ in 0..200 {
            let wander = bot_pick_target(arena, false, &mut rng);
            assert!(
                wander.length() <= arena * Fix64::from_num(0.81),
                "漫游目标必须落在场地内（否则靶子会自己走出去）"
            );
            let back = bot_pick_target(arena, true, &mut rng);
            assert!(
                back.length() <= arena * Fix64::from_num(0.26),
                "出界时应把目标点指回内圈（这样被打出界会自己走回来）"
            );
            assert!(back.length() > Fix64::ZERO, "目标点不应是原点（避免不动）");
        }
        // 确定性：同种子 → 同序列
        let mut a = Rng::new(99);
        let mut b = Rng::new(99);
        assert_eq!(bot_pick_target(arena, false, &mut a), bot_pick_target(arena, false, &mut b));
    }

    #[test]
    fn training_round_then_next_round_revives_dummies() {
        use super::{solo_world_and_meta, training_round_over};
        let (mut w, mut m) = solo_world_and_meta(3);
        // 首局配置 → 开打
        m.begin_first_round_config();
        m.finish_first_round_config();
        assert_eq!(m.round, 1);
        // 玩家阵亡 + 一个靶子被打死
        w.players[0].alive = false;
        w.players[1].alive = false;
        // FFA 下世界层还不会结束（其余靶子不同队、彼此不打）→ 正是训练场规则要补的空白
        assert!(!w.round_over(), "FFA 下还有 2 个靶子活着时世界不会判结束");
        assert!(training_round_over(w.round_over(), true, w.players[0].alive), "玩家挂了就结束本轮");
        // 进下一轮：meta 推进 + world.reset_round 全员复活
        let placement = w.placement();
        m.finish_round(placement);
        m.start_next_round();
        w.reset_round();
        assert_eq!(m.round, 2, "已进入下一轮");
        assert!(w.players.iter().all(|p| p.alive), "下一轮所有靶子复活");
        assert_eq!(w.players.len(), 4, "靶子数量不变");
    }

    #[test]
    fn active_status_icons_reflects_player_state() {
        use game_core::fix::{Fix64, Vec2};
        let mut p = game_core::player::Player::new(0, Vec2::ZERO, Fix64::from_num(12.0));
        assert!(super::active_status_icons(&p).is_empty(), "默认无状态图标");
        p.parry_ready = true;
        p.burning = true;
        let icons = super::active_status_icons(&p);
        assert!(icons.iter().any(|i| i.label == "格"), "招架就绪应有格");
        assert!(icons.iter().any(|i| i.label == "燃"), "燃烧应有燃");
        p.phoenix_remaining = Fix64::ONE;
        assert!(
            super::active_status_icons(&p).iter().any(|i| i.label == "凤"),
            "凤凰状态应有凤"
        );
    }

    /// 技能槽显示状态：文字 / 形态角标 / 图标键三者同源（与 `icon_pack::slot_state` 一致）。
    /// 设置滚动：当前行必须被夹进可见窗口（含上下边界 clamp）。
    #[test]
    fn settings_external_actions_require_activation() {
        for row in [SetRow::PublishPack, SetRow::PublishIconPack, SetRow::OpenAudioDir,
            SetRow::OpenIconDir, SetRow::GenerateExample, SetRow::Keybinds] {
            assert!(row.is_action());
        }
        for row in [SetRow::Master, SetRow::Lang, SetRow::Resolution, SetRow::RejoinWindow] {
            assert!(!row.is_action());
        }
    }

    #[test]
    fn scroll_to_show_keeps_row_visible() {
        // 已在窗口内 → 不动
        assert_eq!(super::scroll_to_show(5, 0, 12, 21), 0);
        // 越过下边界 → 下滚恰好露出该行
        assert_eq!(super::scroll_to_show(12, 0, 12, 21), 1);
        assert_eq!(super::scroll_to_show(20, 0, 12, 21), 9, "末尾行 → 滚到底");
        // 越过上边界 → 上滚到该行
        assert_eq!(super::scroll_to_show(3, 8, 12, 21), 3);
        // 行数不足一屏 → 偏移恒 0
        assert_eq!(super::scroll_to_show(5, 0, 12, 8), 0);
    }

    #[test]
    fn slot_display_shares_label_badge_icon() {
        use super::icon_pack::{IconKey, SkillVariant};
        use game_core::skill::SkillId;
        // 普通技能：中性名、无角标、base 图标
        let d = super::slot_display(Some(SkillId::S000), false, None);
        assert_eq!(d.label, "火球");
        assert_eq!(d.form_suffix, "");
        assert_eq!(d.icon, Some(IconKey::skill(SkillId::S000.as_u32(), SkillVariant::Base)));
        // B 形态（S009 双形态）：角标 = 区域、alt 图标
        let d = super::slot_display(Some(SkillId::S009), true, None);
        assert_eq!(d.label, "分裂弹");
        assert_eq!(d.form_suffix, "区域");
        assert_eq!(d.icon, Some(IconKey::skill(SkillId::S009.as_u32(), SkillVariant::Alt)));
        // 链激活：S031 释放/诱导，无角标
        let d = super::slot_display(Some(SkillId::S019), false, Some(false));
        assert_eq!(d.label, "锁链附加·释放");
        assert_eq!(d.form_suffix, "");
        assert_eq!(d.icon, Some(IconKey::skill(SkillId::S031.as_u32(), SkillVariant::Release)));
        let d = super::slot_display(Some(SkillId::S019), true, Some(true));
        assert_eq!(d.label, "锁链附加·诱导");
        assert_eq!(d.icon, Some(IconKey::skill(SkillId::S031.as_u32(), SkillVariant::Induce)));
        // 空槽
        let d = super::slot_display(None, false, None);
        assert_eq!(d.label, "—");
        assert_eq!(d.icon, None);
    }

    /// 连杀音效按 098c 断点（3..10 与 >10）映射。
    #[test]
    fn spree_cue_matches_098c_breakpoints() {        use super::spree_cue;
        assert_eq!(spree_cue(0), None);
        assert_eq!(spree_cue(2), None, "1–2 杀无播报音");
        assert_eq!(spree_cue(3), Some(audio::AudioCue::AnnSpree3));
        assert_eq!(spree_cue(9), Some(audio::AudioCue::AnnSpree9));
        assert_eq!(spree_cue(10), Some(audio::AudioCue::AnnSpree10));
        assert_eq!(spree_cue(11), Some(audio::AudioCue::AnnSpreeHoly));
        assert_eq!(spree_cue(99), Some(audio::AudioCue::AnnSpreeHoly));
    }

    /// 多重击杀映射（098c `dn[VI+$C]`，2..6）。
    #[test]
    fn shrink_warn_bits_fires_each_threshold_once() {
        use super::shrink_warn_bits;
        assert_eq!(shrink_warn_bits(6.0, 0), 0);
        assert_eq!(shrink_warn_bits(4.9, 0), 0b001);
        assert_eq!(shrink_warn_bits(4.9, 0b001), 0);
        assert_eq!(shrink_warn_bits(0.5, 0b001), 0b110, "skipped 3s and 1s are both marked");
        assert_eq!(shrink_warn_bits(0.0, 0b001), 0, "active shrink must not replay cues");
    }

    #[test]
    fn multikill_cue_matches_098c_thresholds() {
        use super::multikill_cue;
        assert_eq!(multikill_cue(1), None);
        assert_eq!(multikill_cue(2), Some((audio::AudioCue::AnnDoubleKill, "Double Kill")));
        assert_eq!(multikill_cue(3), Some((audio::AudioCue::AnnMultiKill, "Multi Kill")));
        assert_eq!(multikill_cue(4), Some((audio::AudioCue::AnnMegaKill, "Mega Kill")));
        assert_eq!(multikill_cue(5), Some((audio::AudioCue::AnnUltraKill, "Ultra Kill")));
        assert_eq!(multikill_cue(6), Some((audio::AudioCue::AnnMonsterKill, "Monster Kill")));
        assert_eq!(multikill_cue(9), Some((audio::AudioCue::AnnMonsterKill, "Monster Kill")));
    }

    /// 成长页「购买」按钮的禁用原因：金币不足 / 已满级。
    #[test]
    fn mastery_block_reports_reasons() {
        use game_core::meta::PlayerProfile;
        let mut p = PlayerProfile::new(0, 8);
        p.gold = 100;
        assert_eq!(Game::mastery_block(&p, 0), None, "金币足应可买");
        p.gold = 0;
        assert_eq!(Game::mastery_block(&p, 0), Some("金币不足"));
        p.gold = 1000;
        p.mastery.backpack = game_core::meta::Mastery::CAPS[3];
        assert_eq!(Game::mastery_block(&p, 3), Some("已满级"));
    }

    use super::*;

    /// IME 提交文本的并入：支持中文、剔除控制字符、按**字符数**限长。
    #[cfg(feature = "steam")]
    #[test]
    fn ime_text_appends_chinese_and_clamps() {
        use super::append_text_limited;
        let mut buf = String::new();
        append_text_limited(&mut buf, "你好世界", 40);
        assert_eq!(buf, "你好世界");
        // 追加不覆盖
        append_text_limited(&mut buf, "abc", 40);
        assert_eq!(buf, "你好世界abc");
        // 控制字符剔除
        let mut b2 = String::new();
        append_text_limited(&mut b2, "a\nb\tc", 40);
        assert_eq!(b2, "abc");
        // 字符数限长（3）：已有 "ab" 再提交 "中文" 只进 1 个中文字符
        let mut b3 = String::from("ab");
        append_text_limited(&mut b3, "中文", 3);
        assert_eq!(b3, "ab中", "应按字符数限长而非字节数");
    }

    // C8：IME 去重判定（与 `ime_commit_suppresses_ascii` 对应）。
    // 设备验证（真机 IME 日志）已确认 c6db353 实现在 winit 0.30 下正确；
    // 以下为无头逻辑验证，覆盖两种事件时序。
    #[cfg(feature = "steam")]
    #[test]
    fn c8_same_frame_double_emission_is_suppressed() {
        // 物理键在帧 N 同时触发 IME 提交与 just(c)：
        //  - on_text_input 在 update 前执行，设 last_ime_commit_frame = N+1
        //  - update 开头 frame 变为 N+1
        // 期望：该帧 just(c) 被抑制（不重复插入）。
        let frame_before = 10u64;
        let last = frame_before.wrapping_add(1);
        let frame = frame_before.wrapping_add(1);
        assert!(
            ime_commit_suppresses_ascii(frame, last),
            "同帧 IME 提交 + just(c) 应被抑制，避免重复插入"
        );
    }

    #[cfg(feature = "steam")]
    #[test]
    fn c8_no_ime_commit_allows_ascii_insert() {
        // 普通键盘输入（未走 IME）：last_ime_commit_frame 保持初始 u64::MAX。
        let frame = 5u64;
        let last = u64::MAX;
        assert!(
            !ime_commit_suppresses_ascii(frame, last),
            "无 IME 提交时应正常允许 ASCII 白名单插入"
        );
    }

    #[cfg(feature = "steam")]
    #[test]
    fn c8_cross_frame_double_emission_residual_risk() {
        // 残留风险：若 winit 对同一物理键跨帧（≥2 帧后）双发 just(c)，当前方案不抑制。
        // 真实 IME 下几乎不可能（just_pressed 每帧清空，重复键同帧到达即被上例覆盖），
        // 但记录此边界以便后续若发现交叉输入法行为可快速定位。
        let ime_frame = 10u64;
        let last = ime_frame.wrapping_add(1); // 帧 N 提交
        let frame = ime_frame.wrapping_add(2); // 帧 N+1 的 update 后 frame = N+2
        assert!(
            !ime_commit_suppresses_ascii(frame, last),
            "跨帧(≥2帧)双发不被当前方案抑制——残留风险边界"
        );
    }

    #[test]
    fn solo_parse_does_not_hang_and_selects_solo() {
        // 回归：`--solo` 曾因漏 `i += 1` 在命令行解析里死循环，导致单机无法启动。
        let s = |x: &[&str]| x.iter().map(|v| v.to_string()).collect::<Vec<_>>();
        assert_eq!(parse_app_from_args(&s(&["exe", "--solo"])), AppState::Solo);
        // 无参数 → 主菜单
        assert_eq!(parse_app_from_args(&s(&["exe"])), AppState::MainMenu);
        // host + players
        assert_eq!(
            parse_app_from_args(&s(&["exe", "--host", "9001", "--players", "6"])),
            AppState::LanHost { port: 9001, total: 6 }
        );
        // join
        assert_eq!(
            parse_app_from_args(&s(&["exe", "--join", "127.0.0.1:5199"])),
            AppState::LanJoin { addr: "127.0.0.1:5199".parse().unwrap() }
        );
    }

    #[cfg(feature = "steam")]
    #[test]
    fn late_join_then_first_shop_takeover_keeps_assigned_profiles() {
        use net_steam::lobby::{LobbyPlayerTable, SteamID};
        let (mut ids, mut online) = (Vec::new(), Vec::new());
        for clients in [vec![SteamID(30)], vec![SteamID(30), SteamID(20)]] {
            let table = LobbyPlayerTable::new(SteamID(10), clients);
            let roster = table.identities_in_order().into_iter()
                .map(|(slot, id)| (slot, String::new(), id.0)).collect::<Vec<_>>();
            refresh_provisional_slots(&roster, &mut ids, &mut online);
        }
        let mut meta = MatchState::new(Default::default(), &[0, 1, 2], 8);
        meta.begin_first_round_config();
        meta.profiles[2].gold = 17;
        assert_eq!(super::steam::elect_new_host(30, 10, &online), 30);
        assert!(super::steam::takeover_slot(&[10, 30], 3, 30, 2).is_none());
        assert!(super::steam::takeover_slot(&[10, 30, 20], 3, 30, 2).is_none());
        let slot = usize::from(super::steam::takeover_slot(&ids, 3, 30, 2).unwrap());
        assert_eq!(meta.profiles[slot].gold, 17);
        assert_eq!(ids, [10, 20, 30]);
    }

    /// 好友接受邀请、而本游戏没在运行时，Steam 会用我们的 connect 串冷启动游戏
    /// （`+connect_lobby <id>`）——解析后应直接进那个大厅（`SteamJoin { lobby_id: Some(id) }`）。
    #[cfg(feature = "steam")]
    #[test]
    fn steam_connect_lobby_arg_selects_join_with_lobby_id() {
        let s = |x: &[&str]| x.iter().map(|v| v.to_string()).collect::<Vec<_>>();
        assert_eq!(
            parse_app_from_args(&s(&["exe", "+connect_lobby", "109775241105637376"])),
            AppState::SteamJoin { lobby_id: Some(109775241105637376) }
        );
        // id 非法 → 不误进房间（留在主菜单）。
        for bad in ["not-a-number", "0", "+42", "42 43"] {
            assert_eq!(parse_app_from_args(&s(&["exe", "+connect_lobby", bad])), AppState::MainMenu);
        }
        // 缺参数 → 主菜单（不能死循环 / 不能误解析后面的参数）。
        assert_eq!(parse_app_from_args(&s(&["exe", "+connect_lobby"])), AppState::MainMenu);
    }

    /// 工坊物品状态文本（纯函数）。
    #[test]
    fn workshop_state_text_covers_states() {
        i18n::set_lang(i18n::Lang::ZhHans);
        assert_eq!(super::workshop_state_text(false, false, true, 50, 200), "下载中 25%");
        assert_eq!(super::workshop_state_text(false, false, true, 0, 0), "下载中 0%");
        assert_eq!(super::workshop_state_text(false, true, false, 0, 0), "需更新（回车下载）");
        assert_eq!(super::workshop_state_text(true, false, false, 0, 0), "已就绪");
        assert_eq!(super::workshop_state_text(false, false, false, 0, 0), "已订阅（等待下载）");
    }

    /// `--lang` 命令行语言覆盖：`auto/zh/en`（及 `chinese`/`english`），大小写不敏感；
    /// 缺参/非法值 → `None`（不覆盖）。
    #[test]
    fn parse_lang_arg_accepts_codes_and_rejects_junk() {
        let s = |x: &[&str]| x.iter().map(|v| v.to_string()).collect::<Vec<_>>();
        assert_eq!(super::parse_lang_arg(&s(&["exe"])), None, "无参数不覆盖");
        assert_eq!(super::parse_lang_arg(&s(&["exe", "--lang"])), None, "缺值不覆盖");
        assert_eq!(super::parse_lang_arg(&s(&["exe", "--lang", "junk"])), None, "非法值不覆盖");
        assert_eq!(
            super::parse_lang_arg(&s(&["exe", "--lang", "en"])),
            Some(i18n::LangPref::Fixed(i18n::Lang::En))
        );
        assert_eq!(
            super::parse_lang_arg(&s(&["exe", "--lang", "ENGLISH"])),
            Some(i18n::LangPref::Fixed(i18n::Lang::En)),
            "应大小写不敏感"
        );
        assert_eq!(
            super::parse_lang_arg(&s(&["exe", "--lang", "schinese"])),
            Some(i18n::LangPref::Fixed(i18n::Lang::ZhHans))
        );
        assert_eq!(
            super::parse_lang_arg(&s(&["exe", "--lang", "auto"])),
            Some(i18n::LangPref::Auto)
        );
    }

    /// 主菜单卡片几何：绘制与点击命中共用 `main_menu_card_rect`，
    /// 回归之前「布局改了但命中盒没同步」导致点啥都对不上的问题。
    #[test]
    fn main_menu_cards_hit_region_matches_drawn_region() {
        // 四张卡片互不重叠，且每张卡的中心点命中它自己。
        let rects: Vec<_> = (0..4).map(|i| super::main_menu_card_rect(super::ui::UI_W, i)).collect();
        for (i, r) in rects.iter().enumerate() {
            let center = ggez::mint::Point2 { x: r.x + r.w / 2.0, y: r.y + r.h / 2.0 };
            assert!(r.contains(center), "卡片 {i} 的中心应命中自身");
            for (j, other) in rects.iter().enumerate() {
                if i != j {
                    assert!(!other.contains(center), "卡片 {i} 的中心不应落入卡片 {j}");
                }
            }
        }
        // 最后一张卡片必须落在底部提示条（UI_H - 34）之上，避免压字。
        let last = rects[3];
        assert!(last.y + last.h < super::ui::UI_H - 34.0, "卡片不得与底部提示重叠");
    }

    /// 动态宽高比：4:3 / 16:9 / 21:9 都居中且卡片/菜单不越界。
    #[test]
    fn dynamic_aspect_layouts_stay_centered() {
        for sw in [960.0_f32, 1280.0, 1680.0] {
            let rects: Vec<_> = (0..4).map(|i| super::main_menu_card_rect(sw, i)).collect();
            for r in &rects {
                assert!(r.x >= 0.0 && r.x + r.w <= sw + 0.5, "card out of viewport at {sw}: {r:?}");
                let cx = r.x + r.w / 2.0;
                assert!((cx - sw / 2.0).abs() < 0.5, "card should be centered at {sw}");
            }
            let rows = super::escape_menu_rows(sw, super::ui::UI_H, true);
            for r in &rows {
                assert!(r.x >= 0.0 && r.x + r.w <= sw + 0.5, "row out of viewport at {sw}: {r:?}");
            }
        }
        // 4:3 / 16:9 / 21:9 填满设计视口；超宽屏在两侧留 letterbox。
        let r43 = super::ui::design_rect(960.0, 720.0);
        assert!((r43.w - 960.0).abs() < 0.5 && r43.x.abs() < 0.5);
        let r169 = super::ui::design_rect(1280.0, 720.0);
        assert!((r169.w - 1280.0).abs() < 0.5 && r169.x.abs() < 0.5);
        let r219 = super::ui::design_rect(1680.0, 720.0);
        assert!((r219.w - 1680.0).abs() < 0.5 && r219.x.abs() < 0.5);
        let r32 = super::ui::design_rect(3440.0, 1080.0);
        assert!(r32.x < -0.5, "32:9 should letterbox horizontally: {r32:?}");
    }

    /// R8：追赶预算判定（仅 Steam）。
    #[cfg(feature = "steam")]
    #[test]
    fn catchup_budget_only_when_backlog_and_capped() {
        // accumulator 够 → 继续（正常节奏）。
        assert!(super::should_step_more(0.05, 0, 0));
        // accumulator 不够 + 无 backlog → 停。
        assert!(!super::should_step_more(0.001, 0, 0));
        // 恰好等于阈值（非 >）→ 不追。
        assert!(!super::should_step_more(0.001, super::CATCHUP_BACKLOG_THRESHOLD, 0));
        // backlog 超过阈值且未达上限 → 追。
        assert!(super::should_step_more(0.001, super::CATCHUP_BACKLOG_THRESHOLD + 1, 0));
        // 达到上限 → 停（即便 backlog 很大）。
        assert!(!super::should_step_more(0.001, 999, super::CATCHUP_MAX_PER_UPDATE));
    }

    /// E1：`is_in_match` 只对真正的对局模式为真（主菜单为假）。
    #[test]
    fn is_in_match_excludes_main_menu() {
        assert!(!super::is_in_match(AppState::MainMenu));
        assert!(super::is_in_match(AppState::Solo));
        assert!(super::is_in_match(AppState::LanHost { port: 1, total: 2 }));
        assert!(super::is_in_match(AppState::LanJoin { addr: "127.0.0.1:1".parse().unwrap() }));
        #[cfg(feature = "steam")]
        {
            assert!(super::is_in_match(AppState::SteamHost { players: 2 }));
            assert!(super::is_in_match(AppState::SteamJoin { lobby_id: None }));
        }
    }

    /// E1：退出菜单选择循环（上下环绕）。
    #[test]
    fn escape_selection_wraps() {
        let n = super::escape_menu_items(true).len();
        assert_eq!(n, 4, "联机菜单：继续/暂停/返回/退出");
        assert_eq!(super::escape_menu_items(false).len(), 3, "单机/LAN 无暂停项");
        assert_eq!(super::next_escape_selection(0, -1, n), 3, "从首项上移应回绕到最后");
        assert_eq!(super::next_escape_selection(3, 1, n), 0, "从末项下移应回绕到首");
        assert_eq!(super::next_escape_selection(1, 1, n), 2);
        assert_eq!(super::next_escape_selection(0, 1, 0), 0, "空列表不 panic");
    }

    #[cfg(feature = "steam")]
    #[test]
    fn visible_escape_menu_keeps_cancel_and_confirm_during_migration() {
        use super::{MatchInput, MatchMenuKeys};
        let enter = MatchMenuKeys { enter: true, ..Default::default() };
        let cancel = MatchMenuKeys { escape: true, ..Default::default() };
        for keys in [&enter, &cancel] {
            assert!(keys.migration_input(true, true).is_none(), "route to the visible menu");
            assert!(keys.migration_input(false, false).is_none());
        }
        assert!(matches!(enter.migration_input(true, false), Some(MatchInput::Overlay)));
        assert!(matches!(cancel.migration_input(true, false), Some(MatchInput::LeftMatch)));
    }

    /// R7a：暂停确认框按键解析：Esc/再次按暂停键=取消（优先），回车=确认，其余忽略。
    #[test]
    fn pause_confirm_key_resolution() {
        use super::{resolve_pause_confirm_key, PauseConfirmKey};
        assert_eq!(resolve_pause_confirm_key(true, false, false), PauseConfirmKey::Cancel);
        assert_eq!(resolve_pause_confirm_key(false, true, false), PauseConfirmKey::Cancel);
        // Esc/暂停键优先于回车（同一帧同时按也只取消）。
        assert_eq!(resolve_pause_confirm_key(true, false, true), PauseConfirmKey::Cancel);
        assert_eq!(resolve_pause_confirm_key(false, false, true), PauseConfirmKey::Confirm);
        assert_eq!(resolve_pause_confirm_key(false, false, false), PauseConfirmKey::Ignore);
    }

    /// E1：退出菜单各行的几何（绘制与鼠标命中共用）应落在设计分辨率内、从上到下且不重叠。
    #[test]
    fn escape_menu_rows_are_inside_screen_and_disjoint() {
        let rows = super::escape_menu_rows(super::ui::UI_W, super::ui::UI_H, true);
        assert_eq!(rows.len(), super::escape_menu_items(true).len());
        for r in &rows {
            assert!(r.x >= 0.0 && r.y >= 0.0, "行不得跑到屏幕外(负坐标): {r:?}");
            assert!(r.x + r.w <= super::ui::UI_W + 0.5, "行不得超出设计宽度: {r:?}");
        }
        for w in rows.windows(2) {
            assert!(w[0].y + w[0].h <= w[1].y + 0.5, "行应从上到下且不重叠");
        }
    }
}
