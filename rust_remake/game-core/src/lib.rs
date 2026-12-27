//! 帧同步圆球竞技场 — 逻辑核心 crate（确定性、可回放、无引擎依赖）。
//!
//! 该 crate 只包含游戏规则与确定性模拟：定点数、玩家、场地、碰撞、技能。
//! 渲染与输入在 `client` crate 中处理；联网在阶段 3 接入。

pub mod balance;
pub mod fix;
pub mod meta;
pub mod netcode;
pub mod player;
pub mod progress;
pub mod rng;
pub mod shop;
pub mod item;
pub mod skill;
pub mod world;
pub mod world_ser;

/// 技能总数上限（用于 `skill_levels` / `cooldowns` 数组宽、档案长度）。
/// 需 >= 所有 `SkillId::as_u32` 的最大值 + 1。
/// 098b 名册扩充：Unity 版 36 个 + 098b 41 技能 + 物品技能余量（M1 起为 64）。
pub const MAX_SKILL_SLOTS: usize = 73;

/// 逻辑核心导出预置。阶段 1 已加入 Player / World / Rng。
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// **联机兼容版本**：任何会改变「线上协议」或「确定性模拟结果」的改动都必须 +1。
/// 大厅建房时写入该值，加入者比对；不一致即拒绝加入，避免改前/改后构建联机导致
/// desync / 握手失败 / 行为分叉（这类问题极难从现象定位）。
///
/// 何时需要 +1（举例）：
/// - 改动 `net::proto` 的任何包格式 / tag；
/// - 改动 `game_core::netcode` 的输入编码；
/// - 改动 `game_core::world_ser` 的快照格式或**任何会影响模拟的字段**；
/// - 改动技能/物品数值、世界模拟逻辑（会改变同一输入下的世界演化）。
///
/// v7（2026-09-12）：删除属性购买系统（`Player` 的 speed_mult/armor/spell/kb 因子从快照移除）。
/// v8（2026-09-12）：陨石改为 `ProjectileKind::DelayedBlast`（落点定时爆炸，无飞行弹体）。
/// v9（2026-09-12）：S013A 换位/S013B 搬运改为弹体（`SwapTarget`/`CarrySelf`）；凤凰弹规格对齐 098c。
/// v14（2026-09-13）：`Player.burning`（S012 A 燃烧冲刺，098c `Hr`）入快照（`world_ser` 每玩家 +1 字节）。
/// v15（2026-09-13）：`Player.parry_ready`/`parry_cd`（S010 B 招架，098c `gr`/`NA`）入快照。
/// v16（2026-09-13）：`Player.charging`（S010 A 冲锋 `fr`，与 B 形态风步区分）入快照。
/// v17（2026-09-13）：删除疾风步 B 的「接触吸血」（`BuffKind::Windwalk`/`windwalk_cd`）—— 对齐 098c（其无此机制）。
/// v18（2026-09-13）：`W098b.pillar_rest`（弹体撞柱反弹系数 `xv`）入快照。
/// v19（2026-09-13）：天罚（S001）/虔诚（S021）伤害距离衰减改为 `×(1-d/1000)`（对齐 098c `mI(...,1-cO/$3E8)`）。
/// v20（2026-09-14）：疾风步期间施放技能会提前结束风步（`Player::end_windwalk`，对齐 098c）。
/// v21（2026-09-19）：`Tether.beam_dps`（红链沿线切割伤害，098c `YI`）入快照（序列化布局变更）。
/// v26（2026-09-24）：`W098b.class`（S005 反射类别，098c `Ev` 等价物）入快照；弹体反射数学修正为 `v'=v−2(v·n)n` 并改归属。
/// v27（2026-09-24）：击退系数对齐 098c——S002/S004 `.95`、S008A `.75`、S008B `.6`、S003 AoE `1.3`；
/// S001/S021 击退改距离衰减 `1-d/1000`（S020 固定）；`explode_at` 新增击退衰减模式（纯数值，无字段变更）。
/// v28（2026-09-24）：`W098b.direct_dmg`（S009 父弹直伤固定 `3`，`FB` 12220）入快照。
/// v29（2026-09-24）：S003 追踪弹继承施法者前向速度（`Pb` 11285：`900*.03+Qb`，纯数值/生成逻辑，无字段变更）。
/// v30（2026-09-24）：`W098b.chase`（S016 弹跳弹每帧制导目标 `Fv`）入快照；重定向改用提前量解算（`Fc`）。
/// v31（2026-09-24）：S016B 充能改为「命中生成魂→回飞→距 64 内清 CD」（`dc`/`cc`）；`W098bOnHit::SoulReturn` 入快照。
/// v32（2026-09-24）：经济默认值对齐 098c 模式初始化——奖励金默认全 0（lo/Lo/Mo/po）、胜利点数 mo=1；
/// 精通/技能每级增量改为 w3q `gglm`(=1)（旧误用 `glvl`=10）。
/// v33（2026-09-24）：移除不可获得物品 Aegis2(I00I)（098c `bD` 从不创建）→ `ITEMS` 索引映射变更。
/// v34（2026-09-24）：实现通用 `jn`（状态时长倍率，怀表 I00M/I00N 1.15/1.25）：
/// 自身增益 ×jn[自己]、敌方减益 ×jn[攻]/jn[受]（`add_debuff`）。
/// v35（2026-09-24）：硬体 `Hr`——S012 燃烧冲刺撞柱不再反弹（`WA`：`Hr` → `cO=0`）。
/// v36（2026-09-24）：道具细项——熔岩靴被动 `To`（.96/.94/.92）；死亡面具去除无依据的平回；
/// 鲜血之剑回血仅天罚（`on_damage_heal` 不再进通用伤害路径）。
/// v37（2026-09-24）：S006 时光回溯存 mana 张力快照并在回溯时按 `keep=.8-.1L` 削减（`RR`）；
/// `Player.rewind` 元组加 mana/mana_keep（快照布局变更）。
/// v38（2026-09-24）：S006 完整复刻 `RR`：`Player.rewind` 改结构体，快照**动量** `cur_vel`/`control`
/// 与**硬体** `burning`，回溯时一并恢复 + 清减益 + 断链。
/// v39（2026-09-25）：S019 锁链完整复刻——`Obstacle.id`（稳定柱子锚点）；`Tether` 改锚点结构
/// （`TetherAnchor`/`TetherPull`/`remaining: Option<Fix64>`/`red` 形态位）；新增 `BuffKind::ChainSpeed`（红链队友/柱 +100 移速）。
/// v40–v44（2026-09/10）：R7 暂停（`PauseReq`/`PauseState`）、S008B `pillar_dmg`、S009 `col_mask`/`s009_role`、
/// S018B `W098bOnHit::StarField`。
/// v45（2026-10-09）：火法杖 `I00D` 7251 窗口——新增 `BuffKind::FireStaffWindow`（序列化 tag 18）：
/// 施放 nova（S001/S020/S021，098c `LC`）开 `4*jn` 秒窗口，期内发射的火球改走 `Eb`
/// → 点燃总量 ×2.4、时长 `5*jn`。
/// v46（2026-10-09）：新增 `BuffKind::FlatSpeed`（序列化 tag 19）——S020 自身 +50 / S021 队友 +60
/// 改为 **平加移速**（098c `gR(unit,hR+X)`，此前用倍率 `Speed`，会随鞋子被放大）。
/// v47（2026-10-10）：`SweepState` 新增 `range`（每发射程）——S015A 流射对齐 098c `Xc`：
/// 速度 700→**1200**、射程 360→**1000·(1+.1ei)**（旧值为占位，与 098b/098c 均不符）。
/// v48（2026-10-10）：S017B 双生弹结构重做——新增 `W098bOnHit::TwinSilence`（序列化 tag 14）；
/// 两枚孪生弹（只碰弹体）到期在两弹间**连线沉默**（098c `CC`/`cC`/`BC`），无直接伤害。
/// v49（2026-10-10）：新增 `Player.kb_vel`（+ `Rewind.kb_vel`）——击退/冲量分量与自走**并存相加**
/// （098c `Q` = 走位 `Y` + 冲量 `(Q−Y)`），逐帧单独衰减。序列化新增，故必须 +1。
/// v50（2026-10-10）：S005 反射类别对齐 098c `Ev`（`Ev==9` 从未设置 ⇒ S009 可反射、仅 S018 不反射）；
/// S008A 陨石（`Ev==8`）不再被暗物质拉拽（纯逻辑，无字段变更，但改变世界演化）。
/// v51（2026-10-10）：S003 追踪弹命中分支对齐 098c `lb`——异队→**直伤 `.95`（无 AoE/无移速）**；
/// 自撞→AoE（`Hr`→kb1+飞+停冲刺 / 否则 kb1.3+50）；队友→**无效且不销毁（穿过）**（纯逻辑）。
/// v52（2026-10-10）：S017B 沉默改为 **098c `AC` 逐技能槽**——新增 `Player.silenced_trees`（快照）；
/// 时长 `(5+ 攻方S017等级 − 受害该树等级)*jn比`（R 槽 ×0.5）、`diff<-2` 免；F 树不参与。
/// v53（2026-10-10）：熔岩靴 `kC` 对齐——nova 在岩浆上触发 `kC` **三个 nova 都有**（含 S020）；
/// 且 `mC`(S001)/`QC`(S021) 为 `kC 异或 FX`（激活即**免自伤**），而 `qC`(S020) 仍**无条件** `FX(20)`。
/// v54（2026-10-10）：F 槽（S001/S020/S021）**不可商店购买/升级/突破**——它们是 Warlock 原生/角色技能
/// （`uabi="S128,S000,S001"`；S020=化身/S021=国王），`kf` 无对应研究；天罚强化只经鲜血之剑（`Zr`）。
/// v55（2026-10-11）：S014 回血球（`ZB`）**修复不回飞**——此前只判“距 64 到达”而漏了移动，
/// 球停在原地；现补上“朝施法者直飞”（`K+=speed·dir`）。S016 A（弹跳弹）**去逐帧制导**——
/// 098c `Gc` 不设 `jv`（纯弹道 + `Fc` 提前量重定向），此前误用 S003 的 `mb`（`fi`≠`Fi`）加了制导。
/// v56（2026-10-11）：二轮深挖（§21/§22）的**行为对齐**（纯逻辑、无字段变更，但**改变世界演化**）：
/// S000/S002 `xi` AoE **排除直击者**（098c `Iv` 位集）；S009 A 父弹 `gB`（命中/撞柱/撞弹体 → 碎片+`xi` AoE）；
/// S013A 到点**传送施法者**（+`life=min(点击,900(1+.1ei))/1700`）；S010/S012 招架 **+100 移速** + 刷新乘 `jn`；
/// S004/S003 补 `xi` AoE；**守护之盾 `HC` 改为任一 F nova 施放即消耗充能**（`mC`/`qC`/`QC` 三处同构，不要求命中）。
/// v57（2026-10-13）：**快照补全模拟状态**——`World` 房间配置标量（回血/缩圈延迟与总时长/参考半径/
/// 伤害·击退·熔岩倍率/柱子·冰面模式）+ `Player` 11 个状态字段（`boomerang_side`/`windwalk_state`/`on_ice`/
/// `respawn_at`/`doom`/`doom_remaining`/`dur_mult`/`dmg_taken_mult`/`lava_taken_mult`/`role_kb_mult`/`role_regen_mult`）
/// 以前未序列化 → 重连/归队/迁移后重建为默认值 ⇒ 与 host 永久分叉（DESYNC）。**快照格式变更**。
/// v58（2026-10-13）：`Packet::Snapshot` 增 `your_index: u8`——主机在重连应答里告知归队端**当前世界索引**
/// （迁移/接管后可能变），客户端据此校正 `steam_my_index` 与上行输入 index；修“归队后控制错角色 + host 等不到输入而卡死”。
/// v59（2026-10-17）：**点目标施法范围核准**——S008 陨石 `max_distance=1200`（098c `aran`）并在权威模拟中 clamp；
/// S009/S014 按 `700*(1+.1*时间精通)` 截断；超出范围的点击落在边界（不再落到任意位置）。
/// v60（2026-10-17）：**位移技能与击退对齐**——S012A 冲撞按 098c `AB` 把 `kb_vel`（U/w）替换为沿冲刺方向的 52/s；
/// S013 换位/搬运不再清空 `kb_vel`（098c `KB`/`LB` 保留 U/w）。
/// v61（2026-10-17）：**S013 Stop 语义**——098c `IssueImmediateOrder` 只清移动指令，自定义 `Q/S/U/w`（冲刺/击退）继续；
/// 因此 S013 换位/搬运也不再清 `control`（保留进行中的冲刺/硬推）。
/// v62（2026-10-17）：**S012A 冲撞时长按点击距离**——`ev=Rr/Gr*.03+3*.03`（Rr 截到最大距离），不再固定跑满 max_distance。
/// v63（2026-10-17）：**S012A 的 U/w 是衰减补偿**——098c 每 tick `Q*=.96` 后 `+U(w)=52/s`，净速度仍 1300/s；
/// 我们的 constant-control 不衰减，故冲撞只清旧击退、不再额外加 52（否则 1352/s、冲过头）。
/// v64（2026-10-17）：**S012A 去掉 098c 的 +3 tick 尾部**（按用户拍板选 B）——时长 = min(点击距离, 最大距离)/1300，
/// 冲撞在点击点附近停下；这是有意偏离 098c 手调余量。
/// v65（2026-10-17）：**S012A 正常结束保留 20% 余速**（098c `CR`：Q=.2Q, U=w=0），地面/冰面都保留；
/// 冰面上按 0.98/tick 缓慢衰减 → 明显滑行；撞人/撞墙仍急停。
/// v66（2026-10-17）：**时间精通范围统一**——S012/S013 的 `(1+.1*时间精通)` 现在同时进入指示线与 `cast_range_limit`；
/// S016 指示线也乘该系数（原本只在模拟里乘，高精通时实际可用距离被截短）。
/// v67（2026-10-17）：**S012B 凤凰重写**——输入增 `phoenix_order` 边沿；固定 `3.1*jn` 时长；
/// 每次新点地**追加** `18*0.5^(v/20)`；B 无施法距离/clamp、结束保留速度、移除直接接触伤害。
/// v68（2026-10-17）：**Phoenix 效果优先**——删除专用 Q/S 摩擦分支；Phoenix 只负责转向窗口+bO 冲量，
/// 速度/位置复用现有普通地面/冰面移动模型（地形自然区分）。
/// v69（2026-10-17）：**冷却按技能等级/形态**——`Caster::begin_cooldown` 改取 `stats_at(level).cooldown`（原固定 growth.cooldown_base），
/// 修“购买菜单冷却变短但对局不变”。
// Steam FFA commits the round at the terminal simulation frame starting in v70.
// v71 aligns FFA settlement. v72 scopes Steam game traffic to its Lobby and
// tags configuration uploads and broadcasts with their target round.
// v73 records explosion damage in the authoritative damage ledger.
// v74 records lightning splash damage and commits lethal hits before regeneration.
// v75 preserves sweep projectile ownership and applies team filtering to straight bullets.
// v76 keeps bounce hits from removing another projectile's damage.
// v77 preserves skill-specific projectile state after shield reflection.
// v78 keeps lightning's direction anchored to the caster center.
// v79 stops lightning at a neutral pillar and applies mastery splash at impact.
// v80 reflects lightning at the shield surface and transfers the reflected ray's owner.
// v81 preserves twin projectile pairing and resolves physical interceptions.
// v82: Steam shop cutoff commits and verifies loadouts before battle.
// v83 settles deathmatch scores at the same simulation frame on every peer.
// v84 preserves ordered deathmatch events in snapshots and clears placement on respawn.
// v85 prevents confirmed deaths and respawns from carrying over movement and in-progress casts.
// v86 applies armed TimeShift on lethal damage and scales its delay with duration modifiers.
// v87 keeps both Windwalk forms and the charge contact window aligned with scaled buffs.
// v88 persists separate Windwalk buffs and renews both at the capped parry deadline.
// v89 preserves Windwalk B when starting Phoenix, consumes the combo on launch, and skips a zero-distance impulse.
// v90 uses combined velocity and fixed-point arithmetic for Phoenix steering and projectile stats.
// v91 persists Phoenix hit marks and applies their cast tension and knockback.
// v92 credits lightning-detonated fireballs to their owner and restores the radial knockback.
// v93 preserves twin endpoints when they intercept lightning.
// v94 resolves a flying fireball's earliest contact with a player, shield or pillar.
// v95 sweeps eligible fireball pairs and consumes intercepted projectiles only once.
// v96 grows magma boulders on missile contact and resolves boulder clashes once.
// v97 sweeps fireballs relative to continuous player motion within the projectile lifetime.
// v98 orders straight fireball interceptions against their first world contacts.
// v99 revalidates straight fireball contacts after earlier impacts break a pillar.
// v100 sweeps the remaining live segment of a straight fireball after shield reflection.
// v101 uses the reflected fireball owner's mastery and skill level for lightning interactions.
// v102 queues a fireball's mastery blast on missile interception.
// v103 applies CarrySelf to enemy fireballs before the default missile impact.
// v104 adds CarrySelf contacts with twin endpoints and magma boulders.
// v105 reflects CarrySelf at shield surfaces while retaining its original caster.
// v106 uses the defender's body radius for reflected projectiles and lightning.
// v107 propagates the match-assigned teams into World before round setup.
// v108 waits for Last Survivor revivals and settles on the terminal Steam frame.
// v109 distinguishes the uplink and World slots in directed recovery snapshots.
// v110 clears old life/round state, fixes shrink timing and corrects queued and chain casts.
// v111 preserves the source of a pending contact hit in World snapshots.
// v112 preserves TimeShift's cancellation of a held movement order across snapshots.
// v113 resolves lethal contact damage through TimeShift before later combat phases.
// v114 lets stop and direct move orders interrupt a cast before its release.
// v115 allows a different valid direct cast to replace an unreleased cast.
// v116 clears queued orders only when a direct cast is accepted.
// v117 refunds 14 gold for Blood Sword II to prevent resale profit.
// v118 ends a tied match on its last scheduled round.
#[cfg(not(feature = "unified-ffa"))]
pub const PROTOCOL_VERSION: u32 = 118;
// v119 uses frame zero and one shop/battle timeline for Steam FFA.
// Never join either legacy v118 or the private v10119 playtest.
#[cfg(feature = "unified-ffa")]
pub const PROTOCOL_VERSION: u32 = 119;
